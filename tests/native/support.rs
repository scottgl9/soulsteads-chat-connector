use crate::{Provider, access::*};
use serde_json::Value;

#[cfg(any(
    feature = "whatsapp",
    feature = "slack",
    feature = "matrix",
    feature = "mattermost"
))]
pub(crate) fn field<'a>(d: &'a Value, k: &str) -> &'a str {
    d[k].as_str().unwrap()
}
#[cfg(any(
    feature = "whatsapp",
    feature = "slack",
    feature = "matrix",
    feature = "mattermost"
))]
pub(crate) fn read(name: &str) -> Value {
    let dir = std::env::var_os("NATIVE_RUN_DIR").expect("use tests/native/run.py");
    serde_json::from_slice(&std::fs::read(std::path::PathBuf::from(dir).join(name)).unwrap())
        .unwrap()
}
#[cfg(any(feature = "whatsapp", feature = "slack"))]
pub(crate) async fn delivery(name: &str) -> Value {
    let path = std::path::PathBuf::from(std::env::var_os("NATIVE_RUN_DIR").unwrap()).join(name);
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        while !path.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let data = read(name);
        std::fs::remove_file(path).unwrap();
        data
    })
    .await
    .expect("simulator callback deadline")
}

#[cfg(any(feature = "slack", feature = "discord", feature = "telegram"))]
pub(crate) const COMMANDS: [crate::commands::CommandSpec; 1] = [crate::commands::CommandSpec {
    name: "qaping",
    description: "QA ping",
}];

pub(crate) fn rules<'a>(
    provider: Provider,
    conversation: &'a str,
    actor: &'a str,
    root: &'a str,
) -> [AccessRule<'a>; 2] {
    [Interaction::Command, Interaction::Approval].map(|interaction| AccessRule {
        provider,
        conversation,
        context: if root.is_empty() {
            ContextScope::Main
        } else {
            ContextScope::Thread(root)
        },
        sender: SenderScope::Exact(actor),
        interaction,
    })
}
pub(crate) async fn request(
    method: reqwest::Method,
    url: String,
    token: &str,
    body: Value,
) -> Value {
    let c = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap();
    assert!(url.starts_with("http://127.0.0.1:"));
    let q = c.request(method, url);
    let q = if body.is_null() { q } else { q.json(&body) };
    let r = q.bearer_auth(token).send().await.unwrap();
    let status = r.status();
    let v = r.json::<Value>().await.unwrap_or_default();
    assert!(status.is_success(), "{status} {} {}", v["id"], v["errcode"]);
    v
}

#[cfg(any(
    feature = "whatsapp",
    feature = "slack",
    feature = "discord",
    feature = "telegram",
    feature = "mattermost"
))]
pub(crate) async fn post(url: String, token: &str, body: Value) -> Value {
    request(reqwest::Method::POST, url, token, body).await
}
