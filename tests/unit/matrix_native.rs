use super::*;
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode, Uri},
    response::IntoResponse,
};
use std::os::unix::fs::PermissionsExt;

const TOKEN: &str = "synthetic-token-fixture";

struct Fixture {
    base: String,
    calls: tokio::sync::mpsc::UnboundedReceiver<(String, HeaderMap)>,
    server: tokio::task::JoinHandle<()>,
}
impl Fixture {
    async fn start(status: StatusCode, identity: serde_json::Value) -> Self {
        Self::start_with_writable_parent(status, identity, None).await
    }

    async fn start_with_writable_parent(
        status: StatusCode,
        identity: serde_json::Value,
        writable_parent: Option<std::path::PathBuf>,
    ) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, calls) = tokio::sync::mpsc::unbounded_channel();
        let router = Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
            let tx = tx.clone();
            let identity = identity.clone();
            let writable_parent = writable_parent.clone();
            async move {
                let path = uri.path().to_owned();
                tx.send((path.clone(), headers)).unwrap();
                if path.ends_with("/versions") {
                    Json(serde_json::json!({"versions":["v1.12"],"unstable_features":{}}))
                        .into_response()
                } else if path.ends_with("/whoami") {
                    if let Some(parent) = writable_parent {
                        fs::set_permissions(parent, fs::Permissions::from_mode(0o777)).unwrap();
                    }
                    (status, [("location", "/outside")], Json(identity)).into_response()
                } else {
                    StatusCode::BAD_REQUEST.into_response()
                }
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            base,
            calls,
            server,
        }
    }

    fn input<'a>(&'a self, state: &'a Path) -> RestoreSession<'a> {
        RestoreSession {
            homeserver: &self.base,
            access_token: TOKEN,
            expected_user_id: "@bot:local",
            expected_device_id: "FIXTURE",
            private_state: state,
            require_encryption: false,
        }
    }

    fn verify_identity_sequence(&mut self, count: usize) {
        for _ in 0..count {
            let (versions, headers) = self.calls.try_recv().unwrap();
            assert_eq!(versions, "/_matrix/client/versions");
            assert!(!headers.contains_key("authorization"));
            let (whoami, headers) = self.calls.try_recv().unwrap();
            assert!(whoami.ends_with("/account/whoami"));
            assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
        }
        assert!(
            self.calls.try_recv().is_err(),
            "no sync/login/keys/room/redirect calls"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn identity() -> serde_json::Value {
    serde_json::json!({"user_id":"@bot:local","device_id":"FIXTURE"})
}

#[tokio::test]
async fn native_session_restores_and_reopens_actual_sdk_sqlite_store_without_room_operations() {
    let mut fixture = Fixture::start(StatusCode::OK, identity()).await;
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let path = dir.path().canonicalize().unwrap();
    for _ in 0..2 {
        let session = NativeMatrixSession::restore(fixture.input(&path))
            .await
            .unwrap();
        assert_eq!(session.user_id(), "@bot:local");
        assert_eq!(session.device_id(), "FIXTURE");
        assert!(path.join("matrix-sdk-state.sqlite3").is_file());
        assert!(!path.join("matrix-sdk-crypto.sqlite3").exists());
        assert!(!path.join("access_token").exists());
        drop(session);
    }
    fixture.verify_identity_sequence(2);
    for entry in fs::read_dir(&path).unwrap() {
        let entry = entry.unwrap();
        let raw = match fs::read(entry.path()) {
            Ok(raw) => raw,
            Err(err)
                if err.kind() == std::io::ErrorKind::NotFound
                    && entry.file_name().to_str().is_some_and(sqlite_sidecar) =>
            {
                continue;
            }
            Err(err) => panic!("cannot inspect SDK state: {err}"),
        };
        assert!(
            !raw.windows(TOKEN.len())
                .any(|window| window == TOKEN.as_bytes())
        );
    }
    assert_eq!(fs::metadata(path.join(MARKER)).unwrap().mode() & 0o077, 0);
    // A different admitted identity cannot reuse this private store.
    let mut other = fixture.input(&path);
    other.expected_device_id = "OTHER";
    assert!(matches!(
        NativeMatrixSession::restore(other).await,
        Err(Error::Configuration)
    ));
    assert!(fixture.calls.try_recv().is_err());
}

#[tokio::test]
async fn identity_failures_and_redirect_leave_state_untouched_and_never_fallback() {
    for (status, response, expected) in [
        (
            StatusCode::OK,
            serde_json::json!({"user_id":"@other:local","device_id":"FIXTURE"}),
            Error::Authentication,
        ),
        (
            StatusCode::OK,
            serde_json::json!({"user_id":"@bot:local","device_id":"OTHER"}),
            Error::Authentication,
        ),
        (
            StatusCode::OK,
            serde_json::json!({"user_id":"@bot:local"}),
            Error::Authentication,
        ),
        (
            StatusCode::OK,
            serde_json::json!({"user_id":TOKEN,"device_id":"FIXTURE"}),
            Error::Payload,
        ),
        (
            StatusCode::OK,
            serde_json::json!({"user_id":"@bot:local","device_id":"FIXTURE","padding":"x".repeat(MAX_IDENTITY_RESPONSE)}),
            Error::Payload,
        ),
        (
            StatusCode::UNAUTHORIZED,
            serde_json::json!({"error":TOKEN}),
            Error::Authentication,
        ),
        (
            StatusCode::TEMPORARY_REDIRECT,
            serde_json::json!({"error":TOKEN}),
            Error::Rejected(307),
        ),
    ] {
        let mut fixture = Fixture::start(status, response).await;
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().canonicalize().unwrap();
        let result = NativeMatrixSession::restore(fixture.input(&path)).await;
        let err = result.err().expect("untrusted session refused");
        assert_eq!(err, expected);
        assert!(!format!("{err} / {err:?}").contains(TOKEN));
        assert_eq!(fs::read_dir(path).unwrap().count(), 0);
        fixture.verify_identity_sequence(1);
    }
}

#[tokio::test]
async fn state_path_and_encryption_admission_precede_any_network() {
    let mut fixture = Fixture::start(StatusCode::OK, identity()).await;
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let path = dir.path().canonicalize().unwrap();
    let mut input = fixture.input(&path);
    input.require_encryption = true;
    assert!(matches!(
        NativeMatrixSession::restore(input).await,
        Err(Error::Unsupported)
    ));
    assert!(!path.join(MARKER).exists());
    let absent = path.join("absent");
    assert!(matches!(
        NativeMatrixSession::restore(fixture.input(&absent)).await,
        Err(Error::Configuration)
    ));
    assert!(!absent.exists());
    let public = path.join("public");
    fs::create_dir(&public).unwrap();
    fs::set_permissions(&public, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        NativeMatrixSession::restore(fixture.input(&public)).await,
        Err(Error::Configuration)
    ));
    let alias = path.join("alias");
    std::os::unix::fs::symlink(&public, &alias).unwrap();
    assert!(matches!(
        NativeMatrixSession::restore(fixture.input(&alias)).await,
        Err(Error::Configuration)
    ));
    let legacy = path.join("legacy");
    fs::create_dir(&legacy).unwrap();
    fs::set_permissions(&legacy, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(legacy.join("matrix-sdk-state.sqlite3"), b"legacy fixture").unwrap();
    assert!(matches!(
        NativeMatrixSession::restore(fixture.input(&legacy)).await,
        Err(Error::Configuration)
    ));
    assert!(!legacy.join(MARKER).exists());
    assert!(fixture.calls.try_recv().is_err());
}

#[tokio::test]
async fn native_state_refuses_writable_ancestor_before_network_or_sqlite() {
    let mut fixture = Fixture::start(StatusCode::OK, identity()).await;
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let root = dir.path().canonicalize().unwrap();
    let ancestor = root.join("ancestor");
    let parent = ancestor.join("parent");
    let state = parent.join("state");
    fs::create_dir(&ancestor).unwrap();
    fs::create_dir(&parent).unwrap();
    fs::create_dir(&state).unwrap();
    for path in [&ancestor, &parent, &state] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    // Reject both a direct writable parent and a writable grandparent.
    for (path, mode) in [(&parent, 0o770), (&ancestor, 0o777)] {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        assert!(matches!(
            NativeMatrixSession::restore(fixture.input(&state)).await,
            Err(Error::Configuration)
        ));
        assert!(fixture.calls.try_recv().is_err());
        assert_eq!(fs::read_dir(&state).unwrap().count(), 0);
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    if rustix::process::geteuid().as_raw() != 0 {
        // A sticky ancestor owned by an ordinary user is not the root-owned
        // shared-temp exception.
        fs::set_permissions(&ancestor, fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(matches!(
            NativeMatrixSession::restore(fixture.input(&state)).await,
            Err(Error::Configuration)
        ));
        assert!(fixture.calls.try_recv().is_err());
        assert_eq!(fs::read_dir(&state).unwrap().count(), 0);
        fs::set_permissions(&ancestor, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let session = NativeMatrixSession::restore(fixture.input(&state))
        .await
        .unwrap();
    assert_eq!(session.user_id(), "@bot:local");
    assert!(state.join(MARKER).is_file());
    assert!(state.join("matrix-sdk-state.sqlite3").is_file());
    fixture.verify_identity_sequence(1);
}

#[tokio::test]
async fn state_ancestor_is_rechecked_after_authenticated_identity() {
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let parent = dir.path().canonicalize().unwrap();
    let state = parent.join("state");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let mut fixture =
        Fixture::start_with_writable_parent(StatusCode::OK, identity(), Some(parent.clone())).await;
    let result = NativeMatrixSession::restore(fixture.input(&state)).await;
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(result, Err(Error::Configuration)));
    assert_eq!(fs::read_dir(&state).unwrap().count(), 0);
    fixture.verify_identity_sequence(1);
}
