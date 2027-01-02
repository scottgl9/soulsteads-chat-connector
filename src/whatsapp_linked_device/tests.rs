use super::*;
use futures_util::StreamExt;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

fn directory() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().canonicalize().unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    (root, directory)
}

#[test]
fn pairing_qr_is_rendered_without_literal_payload() {
    let qr = render_qr("offline-synthetic-pairing", Duration::from_secs(30)).unwrap();
    assert!(qr.svg().contains("<svg"));
    assert!(!qr.svg().contains("offline-synthetic-pairing"));
    assert_eq!(qr.valid_for(), Duration::from_secs(30));
}

#[tokio::test]
async fn pairing_callback_only_runs_while_host_session_is_active() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let gate = CallbackGate::new();
    let attempts = Arc::new(AtomicUsize::new(0));
    let ended = Arc::new(AtomicUsize::new(0));
    struct Ended(Arc<AtomicUsize>);
    impl Drop for Ended {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let started = Arc::new(tokio::sync::Notify::new());
    let callback = Arc::new({
        let attempts = attempts.clone();
        let ended = ended.clone();
        let started = started.clone();
        move |_qr| {
            let attempts = attempts.clone();
            let ended = ended.clone();
            let started = started.clone();
            async move {
                let _ended = Ended(ended);
                attempts.fetch_add(1, Ordering::SeqCst);
                started.notify_one();
                std::future::pending::<()>().await;
            }
        }
    });
    gate.deliver(
        "fixture-before-run".into(),
        Duration::from_secs(30),
        callback.clone(),
    )
    .await;
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
    let active = ActiveCallbacks::new(gate.clone());
    let pending = tokio::spawn({
        let gate = gate.clone();
        let callback = callback.clone();
        async move {
            gate.deliver("fixture-active".into(), Duration::from_secs(30), callback)
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), active.stop())
        .await
        .unwrap();
    pending.await.unwrap();
    assert_eq!(ended.load(Ordering::SeqCst), 1);
    gate.deliver(
        "fixture-after-stop".into(),
        Duration::from_secs(30),
        callback,
    )
    .await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn shutdown_drains_concurrent_text_and_reaction_callbacks_and_rejects_late_work() {
    use whatsapp_rust::wacore::types::message::{MessageInfo, MessageSource};
    let (_root, directory) = directory();
    let device = LinkedDevice::prepare(&directory, |_| async {})
        .await
        .unwrap();
    let info = MessageInfo {
        source: MessageSource {
            chat: "12025550101:2@s.whatsapp.net".parse().unwrap(),
            sender: "12025550101:3@s.whatsapp.net".parse().unwrap(),
            is_from_me: true,
            ..Default::default()
        },
        id: "callback-id".into(),
        ..Default::default()
    };
    let context =
        |message: &wa::Message| MessageContext::from_parts(message, &info, device.bot.client());
    let text = context(&wa::Message::text("waiting"));
    let reaction = context(&wa::Message {
        reaction_message: wa::message::ReactionMessage {
            key: wa::MessageKey {
                from_me: Some(true),
                id: Some("approval-id".into()),
                ..Default::default()
            }
            .into(),
            text: Some("✅".into()),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    });
    let gate = device.callbacks.clone();
    let active = ActiveCallbacks::new(gate.clone());
    // The senders stay alive until their host futures are dropped.
    let (entered, mut started) = tokio::sync::mpsc::unbounded_channel();
    let hold = move || {
        let entered = entered.clone();
        async move {
            let (live, done) = tokio::sync::oneshot::channel::<()>();
            entered.send(done).unwrap();
            std::future::pending::<()>().await;
            drop(live);
        }
    };
    let text_task = tokio::spawn({
        let gate = gate.clone();
        let hold = hold.clone();
        async move {
            gate.while_active(dispatch_message(text, move |_, _| hold()))
                .await;
        }
    });
    let reaction_task = tokio::spawn({
        let gate = gate.clone();
        let callback: ReactionCallback = Arc::new(move |_, _| Box::pin(hold()));
        async move {
            gate.while_active(dispatch_reaction(
                reaction,
                &ReactionTracker::default(),
                &callback,
            ))
            .await;
        }
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut first = started.recv().await.unwrap();
        let mut second = started.recv().await.unwrap();
        active.stop().await;
        use tokio::sync::oneshot::error::TryRecvError::Closed;
        assert_eq!(first.try_recv(), Err(Closed));
        assert_eq!(second.try_recv(), Err(Closed));
        text_task.await.unwrap();
        reaction_task.await.unwrap();
        gate.while_active(async {
            panic!("late delivery reached host");
        })
        .await;
    })
    .await
    .unwrap();
}

#[test]
fn storage_rejects_missing_shared_and_linked_paths() {
    let (_root, directory) = directory();
    assert_eq!(
        private_database(Path::new(""), StateDirectory::Existing).unwrap_err(),
        Error::InvalidState
    );
    assert_eq!(
        private_database(&directory.join("absent"), StateDirectory::Existing).unwrap_err(),
        Error::InvalidState
    );
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        private_database(&directory, StateDirectory::Existing).unwrap_err(),
        Error::InvalidState
    );
    assert!(!directory.join("whatsapp.db").exists());
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let alias = directory.join("alias");
    symlink(&directory, &alias).unwrap();
    assert_eq!(
        private_database(&alias, StateDirectory::Existing).unwrap_err(),
        Error::InvalidState
    );
    let sentinel = directory.join("sentinel");
    fs::write(&sentinel, b"untouched").unwrap();
    fs::set_permissions(&sentinel, fs::Permissions::from_mode(0o600)).unwrap();
    let journal = directory.join("whatsapp.db-wal");
    symlink(&sentinel, &journal).unwrap();
    assert_eq!(
        private_database(&directory, StateDirectory::Existing).unwrap_err(),
        Error::InvalidState
    );
    fs::remove_file(&journal).unwrap();
    fs::hard_link(&sentinel, &journal).unwrap();
    assert_eq!(
        private_database(&directory, StateDirectory::Existing).unwrap_err(),
        Error::InvalidState
    );
    assert_eq!(fs::read(&sentinel).unwrap(), b"untouched");
    assert!(!directory.join("whatsapp.db").exists());
}

#[test]
fn ancestor_policy_accepts_only_trusted_owners_and_safe_modes() {
    // Synthetic UID/mode cases: no chown, sudo or foreign directory access.
    let owner = 12001;
    assert!(trusted_ancestor(0, 0o755, owner));
    assert!(trusted_ancestor(owner, 0o700, owner));
    assert!(trusted_ancestor(0, 0o1777, owner));
    assert!(!trusted_ancestor(0, 0o777, owner));
    assert!(!trusted_ancestor(owner, 0o770, owner));
    assert!(!trusted_ancestor(owner, 0o1777, owner));
    assert!(!trusted_ancestor(owner + 1, 0o755, owner));
    assert!(!trusted_ancestor(owner + 1, 0o1777, owner));
}

#[tokio::test]
async fn storage_refuses_replaceable_ancestor_before_sdk_preparation() {
    let (_root, directory) = directory();
    let parent = directory.join("owner-controlled-fixture-parent");
    fs::create_dir(&parent).unwrap();
    let auth = parent.join("private-auth");
    fs::create_dir(&auth).unwrap();
    fs::set_permissions(&auth, fs::Permissions::from_mode(0o700)).unwrap();
    let sentinel = auth.join("fixture-sentinel");
    fs::write(&sentinel, b"unchanged").unwrap();

    for unsafe_mode in [0o777, 0o770] {
        fs::set_permissions(&parent, fs::Permissions::from_mode(unsafe_mode)).unwrap();
        let denied = LinkedDevice::prepare(&auth, |_| async {
            panic!("untrusted parent must not admit QR callback")
        })
        .await;
        assert!(matches!(denied, Err(Error::InvalidState)));
        assert!(!auth.join("whatsapp.db").exists());
        assert_eq!(fs::read(&sentinel).unwrap(), b"unchanged");
    }
    if rustix::process::geteuid().as_raw() != 0 {
        // Sticky protection is not an exception for an ordinary user's
        // writable ancestor, because that owner is not a trusted root.
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(matches!(
            LinkedDevice::prepare(&auth, |_| async {
                panic!("user-owned sticky parent must not admit pairing")
            })
            .await,
            Err(Error::InvalidState)
        ));
        assert!(!auth.join("whatsapp.db").exists());
    }

    // Positive control: the exact same private directory becomes
    // admissible once its physical ancestor is owner-only.
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
    let device = LinkedDevice::prepare(&auth, |_| async { panic!("preparation must not pair") })
        .await
        .unwrap();
    drop(device);
    assert!(fs::metadata(auth.join("whatsapp.db")).unwrap().len() > 0);
    assert_eq!(fs::read(&sentinel).unwrap(), b"unchanged");
}

#[tokio::test]
async fn prepare_reopens_native_sqlite_without_network_or_qr_callback() {
    let (_root, directory) = directory();
    for _ in 0..2 {
        let device = LinkedDevice::prepare(&directory, |_| async {
            panic!("preparation never issues a pairing QR")
        })
        .await
        .unwrap();
        drop(device);
        let db = directory.join("whatsapp.db");
        assert!(fs::metadata(&db).unwrap().len() > 0);
        assert_eq!(fs::metadata(&db).unwrap().permissions().mode() & 0o077, 0);
    }
}

#[tokio::test]
async fn linked_session_loads_an_existing_sdk_store_at_the_same_path() {
    use std::os::unix::fs::MetadataExt;
    use whatsapp_rust::wacore::store::Device;

    let (_root, directory) = directory();
    let database = directory.join("whatsapp.db");
    // Seed the same native backend and default slot as the old host code,
    // without starting the SDK or pairing any device.
    let legacy = SqliteStore::new(database.to_str().unwrap()).await.unwrap();
    let mut profile = Device::new();
    profile.pn = Some("12025550101:2@s.whatsapp.net".parse().unwrap());
    legacy
        .save_device_data_for_device(1, &profile)
        .await
        .unwrap();
    drop(legacy);
    fs::set_permissions(&database, fs::Permissions::from_mode(0o600)).unwrap();
    let original = fs::metadata(&database).unwrap();
    let session = LinkedDevice::prepare_with_messages(
        &directory,
        |_| async { panic!("opening persisted state must not pair") },
        |_, _| async { panic!("opening persisted state must not deliver messages") },
    )
    .await
    .unwrap();
    assert_eq!(session.bot.client().pn(), profile.pn);
    assert_eq!(fs::metadata(&database).unwrap().ino(), original.ino());
}

#[cfg(feature = "chat-selection")]
#[tokio::test]
async fn group_selection_refuses_unavailable_devices_and_binds_pages_to_one_device() {
    use crate::chat_selection::{
        SelectionError,
        discovery::{ChatKind, DiscoveredChat, DiscoveryError, whatsapp_after, whatsapp_page},
    };
    let id = "120363000000012345@g.us".to_string();
    assert_eq!(
        selectable_group(id.clone(), false, false, false),
        Ok(id.clone())
    );
    assert_eq!(
        selectable_group(id.clone(), true, false, false),
        Err(SelectionError::AmbiguousInvitation)
    );
    assert_eq!(
        selectable_group(id.clone(), false, true, false),
        Err(SelectionError::LookupFailed)
    );
    assert_eq!(
        selectable_group(id, false, false, true),
        Err(SelectionError::LookupFailed)
    );

    let (_first_root, first_path) = directory();
    let (_second_root, second_path) = directory();
    let first = LinkedDevice::prepare(&first_path, |_| async {})
        .await
        .unwrap();
    let second = LinkedDevice::prepare(&second_path, |_| async {})
        .await
        .unwrap();
    let first = first.group_selector();
    let second = second.group_selector();
    let inventory = || {
        (1..=25)
            .rev()
            .map(|index| DiscoveredChat {
                id: format!("12036300000{index:02}@g.us"),
                label: Some(format!("Group {index}")),
                kind: ChatKind::Group,
            })
            .collect()
    };
    let first_page = whatsapp_page(inventory(), None, &first.0);
    assert_eq!(first_page.rooms.len(), 24);
    assert!(first_page.partial);
    let cursor = first_page.next_cursor.as_ref();
    let after = whatsapp_after(cursor, &first.0).unwrap();
    let last = whatsapp_page(inventory(), after, &first.0);
    assert_eq!(last.rooms[0].label.as_deref(), Some("Group 25"));
    assert!(last.next_cursor.is_none() && last.partial);
    assert_eq!(
        second.discover_chats(cursor).await.err(),
        Some(DiscoveryError::InvalidCursor)
    );
    assert_eq!(
        first.discover_chats(cursor).await.err(),
        Some(DiscoveryError::LinkedDeviceRequired)
    );
}

#[tokio::test]
async fn loopback_fixtures_cannot_open_existing_linked_state() {
    let (_root, directory) = directory();
    drop(
        LinkedDevice::prepare(&directory, |_| async {})
            .await
            .unwrap(),
    );
    let existing = fs::read(directory.join("whatsapp.db")).unwrap();
    assert!(
        matches!(
            LinkedDevice::prepare_loopback(
                &directory,
                |_| async {},
                |_, _| async {},
                "127.0.0.1:1".parse().unwrap(),
            )
            .await,
            Err(Error::InvalidState)
        ),
        "fixture accepted a non-fresh store"
    );
    assert_eq!(fs::read(directory.join("whatsapp.db")).unwrap(), existing);
}

#[tokio::test]
async fn linked_message_callback_preserves_sdk_text_and_routing() {
    use whatsapp_rust::{
        wacore::types::message::{MessageInfo, MessageSource},
        waproto::whatsapp as wa,
    };

    let (_root, directory) = directory();
    let device = LinkedDevice::prepare(&directory, |_| async {})
        .await
        .unwrap();
    let info = MessageInfo {
        source: MessageSource {
            chat: "12025550101:2@s.whatsapp.net".parse().unwrap(),
            sender: "12025550101:3@s.whatsapp.net".parse().unwrap(),
            recipient_alt: Some("987654321:6@lid".parse().unwrap()),
            is_from_me: true,
            ..Default::default()
        },
        id: "inbound-fixture-id".into(),
        ..Default::default()
    };
    let extended = |conversation| wa::Message {
        conversation,
        extended_text_message: wa::message::ExtendedTextMessage {
            text: Some("extended text".into()),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    for message in [
        wa::Message::default(),
        extended(Some(String::new())),
        extended(None),
    ] {
        let sent = sent.clone();
        dispatch_message(
            whatsapp_rust::bot::MessageContext::from_parts(&message, &info, device.bot.client()),
            move |text, reply| async move {
                sent.send((text, reply)).unwrap();
            },
        )
        .await;
    }
    let (empty, reply) = received.try_recv().unwrap();
    assert_eq!(empty.text, "");
    assert_eq!(empty.chat, "12025550101:2@s.whatsapp.net");
    assert_eq!(empty.canonical_chat, "12025550101@s.whatsapp.net");
    assert_eq!(empty.alternate_chat.as_deref(), Some("987654321@lid"));
    assert_eq!(empty.chat_user, "12025550101");
    assert_eq!(empty.sender_user, "12025550101");
    assert_eq!(empty.id, "inbound-fixture-id");
    assert!(empty.from_me);
    assert!(!empty.group);
    assert_eq!(empty.quote, None);
    assert_eq!(received.try_recv().unwrap().0.text, "extended text");
    assert!(
        received.try_recv().is_err(),
        "non-text must not invoke the host"
    );

    // Use the SDK without starting a client. Keep its errors redacted.
    assert_eq!(reply.text("never sent").await, Err(ReplyError::Send));
    assert_eq!(
        reply.edit("outbound-fixture-id", "never edited").await,
        Err(ReplyError::Edit)
    );
    assert_eq!(
        reply
            .upload("fixture.txt", "text/plain", b"never uploaded".to_vec())
            .await,
        Err(ReplyError::Upload)
    );
}

#[tokio::test]
async fn linked_text_exposes_only_live_same_chat_quote_targets() {
    use whatsapp_rust::wacore::types::message::{MessageInfo, MessageSource};

    let (_root, directory) = directory();
    let device = LinkedDevice::prepare(&directory, |_| async {})
        .await
        .unwrap();
    let mut info = MessageInfo {
        source: MessageSource {
            chat: "12025550101:2@s.whatsapp.net".parse().unwrap(),
            sender: "12025550101:3@s.whatsapp.net".parse().unwrap(),
            ..Default::default()
        },
        id: "inbound-selection-id".into(),
        ..Default::default()
    };
    let reply = Reply(MessageContext::from_parts(
        &wa::Message::text("ping"),
        &info,
        device.bot.client(),
    ));
    assert_eq!(reply.sender_address(), "12025550101@s.whatsapp.net");
    assert_eq!(
        reply.0.build_quote_context().stanza_id.as_deref(),
        Some(info.id.as_str())
    );
    let key = reply.0.message_key();
    assert_eq!(key.id.as_deref(), Some(info.id.as_str()));
    assert_eq!(key.remote_jid.unwrap(), info.source.chat.to_string());
    assert_eq!(key.from_me, Some(false));
    assert_eq!(reply.react("two words").await, Err(ReplyError::Send));
    let make_quote = |remote: Option<&str>, stanza_id: &str| {
        wa::Message::text_with_context(
            "!pick AB12 2",
            wa::ContextInfo {
                stanza_id: Some(stanza_id.into()),
                remote_jid: remote.map(str::to_owned),
                quoted_message: wa::Message::text("original menu").into(),
                ..Default::default()
            },
        )
    };
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    for (remote, stanza, offline, expected) in [
        (
            None,
            "menu-id",
            false,
            QuoteTarget::SameChat("menu-id".into()),
        ),
        (
            Some("12025550101:5@s.whatsapp.net"),
            "menu-id",
            false,
            QuoteTarget::SameChat("menu-id".into()),
        ),
        (
            Some("12025550199@s.whatsapp.net"),
            "menu-id",
            false,
            QuoteTarget::Unusable,
        ),
        (Some("invalid"), "menu-id", false, QuoteTarget::Unusable),
        (None, "menu id", false, QuoteTarget::Unusable),
        (None, "menu-id", true, QuoteTarget::Unusable),
    ] {
        info.is_offline = offline;
        let message = make_quote(remote, stanza);
        let sent = sent.clone();
        dispatch_message(
            MessageContext::from_parts(&message, &info, device.bot.client()),
            move |message, _| async move {
                sent.send(message).unwrap();
            },
        )
        .await;
        let message = received.try_recv().unwrap();
        assert_eq!(message.quote, Some(expected));
        assert_eq!(message.id, "inbound-selection-id");
        assert_eq!(message.sender_user, "12025550101");
        assert_eq!(message.text, "!pick AB12 2");
    }
}

#[test]
fn linked_menu_uses_registered_command_names() {
    use crate::commands::{CommandCatalog, CommandSpec};
    let commands = [
        CommandSpec {
            name: "help",
            description: "Guide",
        },
        CommandSpec {
            name: "run",
            description: "Start",
        },
    ];
    assert_eq!(
        command_list(&CommandCatalog::new(&commands).unwrap()).unwrap(),
        "/help — Guide\n/run — Start"
    );
    assert_eq!(
        command_list(&CommandCatalog::new(&[]).unwrap()),
        Err(ReplyError::Send)
    );
}

#[tokio::test]
async fn linked_reactions_are_live_same_self_chat_and_deduplicated() {
    use whatsapp_rust::wacore::types::message::{MessageInfo, MessageSource};
    let (_root, directory) = directory();
    let device = LinkedDevice::prepare(&directory, |_| async {})
        .await
        .unwrap();
    let mut info = MessageInfo {
        source: MessageSource {
            chat: "12025550101:2@s.whatsapp.net".parse().unwrap(),
            sender: "12025550101:3@s.whatsapp.net".parse().unwrap(),
            is_from_me: true,
            ..Default::default()
        },
        id: "reaction-id".into(),
        ..Default::default()
    };
    let make = |remote: Option<&str>, from_me: bool, text: &str| wa::Message {
        reaction_message: wa::message::ReactionMessage {
            key: wa::MessageKey {
                remote_jid: remote.map(str::to_owned),
                from_me: Some(from_me),
                id: Some("menu-id".into()),
                ..Default::default()
            }
            .into(),
            text: Some(text.into()),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let tracker = ReactionTracker::default();
    let context = |message: &wa::Message, info: &MessageInfo| {
        MessageContext::from_parts(message, info, device.bot.client())
    };
    let valid = make(None, true, "✅");
    info.is_offline = true;
    assert!(reaction(&context(&valid, &info), &tracker).is_none());
    info.is_offline = false;
    info.unavailable_request_id = Some("recovered".into());
    assert!(reaction(&context(&valid, &info), &tracker).is_none());
    info.unavailable_request_id = None;
    assert!(
        reaction(
            &context(&make(Some("12025550199@s.whatsapp.net"), true, "✅"), &info),
            &tracker
        )
        .is_none()
    );
    assert!(reaction(&context(&make(None, false, "✅"), &info), &tracker).is_none());
    assert!(reaction(&context(&make(None, true, ""), &info), &tracker).is_none());
    let mut mixed = valid.clone();
    mixed.conversation = Some("not a reaction-only message".into());
    assert!(reaction(&context(&mixed, &info), &tracker).is_none());
    info.source.is_group = true;
    assert!(reaction(&context(&valid, &info), &tracker).is_none());
    info.source.is_group = false;
    info.source.is_from_me = false;
    assert!(reaction(&context(&valid, &info), &tracker).is_none());
    let native = ReactionTracker {
        include_incoming: true,
        ..Default::default()
    };
    let incoming = make(Some("12025550101@s.whatsapp.net"), false, "👍");
    assert!(reaction(&context(&incoming, &info), &tracker).is_none());
    assert!(
        reaction(
            &context(
                &make(Some("12025550199@s.whatsapp.net"), false, "👍"),
                &info
            ),
            &native
        )
        .is_none()
    );
    assert!(reaction(&context(&valid, &info), &native).is_none());
    let incoming = context(&incoming, &info);
    assert_eq!(reaction(&incoming, &native).unwrap().target, "menu-id");
    assert!(reaction(&incoming, &native).is_none());
    info.source.is_from_me = true;
    let event = reaction(&context(&valid, &info), &tracker).unwrap();
    assert_eq!(event.target, "menu-id");
    assert_eq!(event.id, "reaction-id");
    assert_eq!(event.sender_user, "12025550101");
    assert_eq!(event.text, "✅");
    assert!(
        reaction(&context(&valid, &info), &tracker).is_none(),
        "replayed event must not be delivered"
    );
    info.id = "fresh-reaction".into();
    assert!(reaction(&context(&valid, &info), &tracker).is_some());
    let tracker = ReactionTracker::default();
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let callback: ReactionCallback = Arc::new(move |event, _| {
        let sender = sender.clone();
        Box::pin(async move {
            sender.send(event).unwrap();
        })
    });
    dispatch_reaction(context(&valid, &info), &tracker, &callback).await;
    dispatch_reaction(context(&valid, &info), &tracker, &callback).await;
    info.id = "offline-reaction".into();
    info.is_offline = true;
    dispatch_reaction(context(&valid, &info), &tracker, &callback).await;
    assert_eq!(receiver.try_recv().unwrap().target, "menu-id");
    assert!(
        receiver.try_recv().is_err(),
        "duplicates and offline deliveries must not reach the host"
    );
}

#[tokio::test]
async fn native_group_reactions_require_own_target_participant_and_chat() {
    use whatsapp_rust::wacore::{
        store::Device,
        types::message::{MessageInfo, MessageSource},
    };

    let (_root, directory) = directory();
    let database = directory.join("whatsapp.db");
    let store = SqliteStore::new(database.to_str().unwrap()).await.unwrap();
    // Use the existing offline SDK fixture pattern, not a paired device.
    let mut profile = Device::new();
    profile.pn = Some("12025550101:2@s.whatsapp.net".parse().unwrap());
    store
        .save_device_data_for_device(1, &profile)
        .await
        .unwrap();
    drop(store);
    fs::set_permissions(&database, fs::Permissions::from_mode(0o600)).unwrap();
    let device = LinkedDevice::prepare(&directory, |_| async {
        panic!("preparation must not pair")
    })
    .await
    .unwrap();
    assert_eq!(device.bot.client().pn(), profile.pn);
    assert!(device.bot.client().lid().is_none());

    let chat = "120363000000012345@g.us";
    let own = "12025550101@s.whatsapp.net";
    let actor = "12025550102@s.whatsapp.net";
    let mut info = MessageInfo {
        source: MessageSource {
            chat: chat.parse().unwrap(),
            sender: "12025550102:3@s.whatsapp.net".parse().unwrap(),
            is_group: true,
            is_from_me: false,
            ..Default::default()
        },
        id: "group-reaction-id".into(),
        ..Default::default()
    };
    let make = |remote: Option<&str>,
                participant: Option<&str>,
                target: Option<&str>,
                from_me: bool| wa::Message {
        reaction_message: wa::message::ReactionMessage {
            key: wa::MessageKey {
                remote_jid: remote.map(str::to_owned),
                participant: participant.map(str::to_owned),
                from_me: Some(from_me),
                id: target.map(str::to_owned),
                ..Default::default()
            }
            .into(),
            text: Some("✅".into()),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let context = |message: &wa::Message, info: &MessageInfo| {
        MessageContext::from_parts(message, info, device.bot.client())
    };
    let native = ReactionTracker {
        include_incoming: true,
        ..Default::default()
    };
    let valid = make(Some(chat), Some(own), Some("synthetic-target"), false);
    // Merely preparing the legacy callback does not admit group reactions.
    assert!(reaction(&context(&valid, &info), &ReactionTracker::default()).is_none());

    for invalid in [
        make(Some(chat), None, Some("synthetic-target"), false),
        make(Some(chat), Some(actor), Some("synthetic-target"), false),
        make(
            Some(chat),
            Some("12025550101@lid"),
            Some("synthetic-target"),
            false,
        ),
        make(
            Some("120363000000012346@g.us"),
            Some(own),
            Some("synthetic-target"),
            false,
        ),
        make(Some(chat), Some(own), None, false),
        make(Some(chat), Some(own), Some("invalid target"), false),
        make(Some(chat), Some(own), Some("synthetic-target"), true),
    ] {
        assert!(reaction(&context(&invalid, &info), &native).is_none());
    }
    let mut mixed = valid.clone();
    mixed.conversation = Some("not a reaction-only event".into());
    assert!(reaction(&context(&mixed, &info), &native).is_none());
    info.is_offline = true;
    assert!(reaction(&context(&valid, &info), &native).is_none());
    info.is_offline = false;

    // An admitted reaction remains an observation; the host must still
    // match the target ID and the full actor address to its pending prompt.
    let event = reaction(&context(&valid, &info), &native).unwrap();
    assert_eq!(event.canonical_chat, chat);
    assert_eq!(event.target, "synthetic-target");
    assert_eq!(event.text, "✅");
    assert_eq!(Reply(context(&valid, &info)).sender_address(), actor);
    assert!(reaction(&context(&valid, &info), &native).is_none());
}

#[tokio::test]
async fn synthetic_sdk_loopback_first_noise_packet_then_stop() {
    let (_root, directory) = directory();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (send, received) = tokio::sync::oneshot::channel();
    let peer = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let frame = socket.next().await.unwrap().unwrap();
        assert!(frame.is_binary() && frame.into_data().len() > 32);
        send.send(()).unwrap();
        while socket.next().await.is_some() {}
    });
    let device = LinkedDevice::prepare_loopback(
        &directory,
        |_| async { panic!("fixture never pairs a real device") },
        |_, _| async { panic!("fixture never receives messages") },
        address,
    )
    .await
    .unwrap();
    let (stop, receiver) = watch::channel(false);
    let health = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = health.clone();
    let task =
        tokio::spawn(device.run(receiver, move |state| observed.lock().unwrap().push(state)));
    tokio::time::timeout(Duration::from_secs(10), received)
        .await
        .unwrap()
        .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(15), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        *health.lock().unwrap(),
        [Health::AwaitingConnection, Health::Stopped]
    );
    // The incomplete server handshake is still held by the fixture;
    // shutdown must close it rather than leave a detached connection.
    tokio::time::timeout(Duration::from_secs(5), peer)
        .await
        .expect("SDK socket was still open after shutdown")
        .unwrap();
    // A stopped session must permit the host to reopen its same state
    // without connecting or issuing a pairing callback.
    let reopened = LinkedDevice::prepare(&directory, |_| async {
        panic!("reopening a stopped fixture must not pair")
    })
    .await
    .unwrap();
    drop(reopened);
}

#[tokio::test]
async fn initial_shutdown_never_connects() {
    let (_root, directory) = directory();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let device = LinkedDevice::prepare_loopback(
        &directory,
        |_| async { panic!("fixture never pairs a real device") },
        |_, _| async { panic!("fixture never receives messages") },
        address,
    )
    .await
    .unwrap();
    let (_stop, receiver) = watch::channel(true);
    let mut observed = Vec::new();
    device.run(receiver, |state| observed.push(state)).await;
    assert_eq!(observed, [Health::Stopped]);
    assert!(
        tokio::time::timeout(Duration::from_millis(150), listener.accept())
            .await
            .is_err()
    );
}
