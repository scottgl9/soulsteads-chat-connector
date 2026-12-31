#![cfg(feature = "teams")]

use serde_json::{Value, json};
use soulsteads_chat_connector::{
    Error, Message, Provider, Receipt, Reply, access::*, commands::*, teams::*,
};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Host(Arc<Mutex<Vec<Value>>>);
impl TeamsTransport for Host {
    async fn reply_to_activity(
        &self,
        conversation: &str,
        activity_id: &str,
        body: Value,
    ) -> Result<Receipt, Error> {
        assert_eq!(body["conversation"]["id"], conversation);
        assert_eq!(body["replyToId"], activity_id);
        assert!(body.get("serviceUrl").is_none());
        let mut sent = self.0.lock().unwrap();
        sent.push(body);
        Ok(Receipt {
            message_id: format!("card-{}", sent.len()),
        })
    }
}
const COMMANDS: [CommandSpec; 1] = [CommandSpec {
    name: "ping",
    description: "Test connection",
}];
const RULES: [AccessRule; 2] = [
    AccessRule {
        provider: Provider::Teams,
        conversation: "chat",
        sender: SenderScope::Exact("human"),
        context: ContextScope::Main,
        interaction: Interaction::Command,
    },
    AccessRule {
        interaction: Interaction::Approval,
        provider: Provider::Teams,
        conversation: "chat",
        sender: SenderScope::Exact("human"),
        context: ContextScope::Main,
    },
];
fn activity() -> Value {
    json!({"id":"event","type":"message","channelId":"msteams","conversation":{"tenantId":"tenant","conversationType":"personal","id":"chat"},"recipient":{"id":"bot"},"from":{"id":"human"},"text":"/ping now"})
}
fn bot(host: &Host) -> Teams<Host> {
    Teams::connect("tenant", "bot", host.clone()).unwrap()
}
fn message(b: &Teams<Host>, a: &Value) -> Message {
    let TeamsEvent::Message(m) = b.verified_activity(a).unwrap().unwrap() else {
        panic!()
    };
    m
}

#[tokio::test]
async fn menus_commands_and_replies_are_scoped_to_the_authenticated_turn() {
    let h = Host::default();
    let b = bot(&h);
    let catalog = CommandCatalog::new(&COMMANDS).unwrap();
    assert_eq!(
        command_list(&catalog, "personal").unwrap(),
        json!({"scopes":["personal"],"commands":[{"title":"/ping","description":"Test connection"}]})
    );
    assert_eq!(command_list(&catalog, "unknown"), Err(Error::Configuration));
    let m = message(&b, &activity());
    assert_eq!(
        catalog
            .admit_text(&m, &AccessPolicy::new(&RULES), None)
            .unwrap()
            .arguments,
        "now"
    );
    assert!(
        catalog
            .admit_text(&m, &AccessPolicy::default(), None)
            .is_none()
    );
    assert_eq!(bot(&h).reply(&m, "no").await, Err(Error::WrongDestination));
    let mut channel = activity();
    channel["conversation"] =
        json!({"id":"channel;messageid=thread","tenantId":"tenant","conversationType":"channel"});
    channel["replyToId"] = json!("thread");
    channel["channelData"] = json!({"channel":{"id":"channel"}});
    channel["text"] = json!("<at>Bot</at> /ping now");
    channel["entities"] =
        json!([{"type":"mention","mentioned":{"id":"other"},"text":"<at>Bot</at>"}]);
    assert!(message(&b, &channel).text().starts_with("<at>"));
    channel["entities"][0]["mentioned"]["id"] = json!("bot");
    let in_thread = message(&b, &channel);
    assert_eq!(in_thread.text(), "/ping now");
    assert_eq!(in_thread.conversation_id(), "channel");
    assert_eq!(in_thread.thread_id(), Some("thread"));
    b.reply(&in_thread, "ok").await.unwrap();
    let sent = h.0.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["conversation"]["id"], "channel;messageid=thread");
    assert_eq!(sent[0]["replyToId"], "event");
}

#[test]
fn ignore_other_tenants_bots_targeted_messages_and_unhandled_callbacks() {
    let b = bot(&Host::default());
    for path in ["/channelId", "/conversation/tenantId", "/recipient/id"] {
        let mut a = activity();
        *a.pointer_mut(path).unwrap() = json!("wrong");
        assert!(matches!(
            b.verified_activity(&a),
            Err(Error::WrongDestination)
        ));
    }
    let mut a = activity();
    a["channelData"] = json!({"tenant":{"id":"conflicting"}});
    assert!(matches!(
        b.verified_activity(&a),
        Err(Error::WrongDestination)
    ));
    for (key, v) in [
        ("deliveryMode", json!("targeted")),
        ("channelData", json!({"isTargeted":true})),
        ("from", json!({"id":"bot"})),
        ("value", json!({"unrelated":"click"})),
        ("attachments", json!([{"contentType":"image/png"}])),
    ] {
        let mut a = activity();
        a[key] = v;
        assert!(b.verified_activity(&a).unwrap().is_none());
    }
}

#[tokio::test]
async fn bind_card_submits_to_the_exact_actor_session_nonce_post_and_grant() {
    let h = Host::default();
    let b = bot(&h);
    let m = message(&b, &activity());
    let p = AccessPolicy::new(&RULES);
    assert!(
        b.approval(&m, "Proceed?", &AccessPolicy::new(&RULES[..1]))
            .await
            .is_err()
    );
    let menu = b.choices(&m, "Pick", &["One", "Two"], &p).await.unwrap();
    let approval = b.approval(&m, "Proceed?", &p).await.unwrap();
    for (i, prompt, expected) in [
        (0, &menu, TeamsDecision::Choice(1)),
        (1, &approval, TeamsDecision::Deny),
    ] {
        let mut a = activity();
        a["id"] = json!("submit");
        a["text"] = Value::Null;
        a["replyToId"] = json!(prompt.message_id());
        a["value"] =
            h.0.lock().unwrap()[i]["attachments"][0]["content"]["actions"][1]["data"].clone();
        let e = b.verified_activity(&a).unwrap().unwrap();
        assert_eq!(prompt.admit(&e, &p), Some(expected));
        assert_eq!(prompt.admit(&e, &AccessPolicy::default()), None);
        assert_eq!(
            prompt.admit(&bot(&h).verified_activity(&a).unwrap().unwrap(), &p),
            None
        );
        for path in [
            "/from/id",
            "/conversation/id",
            "/replyToId",
            "/value/soulsteads",
        ] {
            let mut wrong = a.clone();
            *wrong.pointer_mut(path).unwrap() = json!("other");
            assert_eq!(
                prompt.admit(&b.verified_activity(&wrong).unwrap().unwrap(), &p),
                None
            );
        }
        a["replyToId"] = Value::Null;
        assert!(b.verified_activity(&a).is_err());
    }
}

#[tokio::test]
async fn only_a_single_added_like_on_a_live_approval_counts() {
    let h = Host::default();
    let b = bot(&h);
    let m = message(&b, &activity());
    let p = AccessPolicy::new(&RULES);
    let prompt = b.approval(&m, "Proceed?", &p).await.unwrap();
    let mut a = activity();
    a["type"] = json!("messageReaction");
    a["text"] = Value::Null;
    a["replyToId"] = json!(prompt.message_id());
    a["reactionsAdded"] = json!([{"type":"like"}]);
    let decide = |a: &Value| prompt.admit(&b.verified_activity(a).unwrap().unwrap(), &p);
    assert_eq!(decide(&a), Some(TeamsDecision::Approve));
    a["reactionsAdded"][0]["type"] = json!("heart");
    assert_eq!(decide(&a), None);
    a["reactionsRemoved"] = json!([{"type":"like"}]);
    assert!(b.verified_activity(&a).unwrap().is_none());
    a["reactionsAdded"] = json!([]);
    assert_eq!(decide(&a), None);
}

#[cfg(feature = "chat-selection")]
#[test]
fn select_exact_teams_conversations_without_treating_links_as_ids() {
    use soulsteads_chat_connector::chat_selection::{ChatReference, valid_chat_id};
    for id in ["a:abc_123", "19:team@thread.tacv2", "19:group@thread.v2"] {
        assert!(valid_chat_id(Provider::Teams, id));
        assert_eq!(
            ChatReference::parse(Provider::Teams, id, None)
                .unwrap()
                .exact_id(),
            Some(id)
        );
    }
    for id in [
        "a:",
        "19:team@thread.tacv2;messageid=123",
        "https://teams.microsoft.com/l/channel/abc",
        "19:team@other",
    ] {
        assert!(ChatReference::parse(Provider::Teams, id, None).is_err());
    }
}

#[tokio::test]
async fn channel_grants_distinguish_roots_replies_and_card_targets() {
    let host = Host::default();
    let b = bot(&host);
    let mut a = activity();
    a["id"] = json!("root");
    a["conversation"] =
        json!({"id":"channel;messageid=root","tenantId":"tenant","conversationType":"channel"});
    a["channelData"] = json!({"channel":{"id":"channel"}});
    let rules = |context| {
        RULES.map(|rule| AccessRule {
            conversation: "channel",
            context,
            ..rule
        })
    };
    let main_rules = rules(ContextScope::Main);
    let thread_rules = rules(ContextScope::Thread("root"));
    let other_rules = rules(ContextScope::Thread("other"));
    let main = AccessPolicy::new(&main_rules);
    let thread = AccessPolicy::new(&thread_rules);
    let other = AccessPolicy::new(&other_rules);
    let root = message(&b, &a);
    assert_eq!(root.thread_id(), None);
    assert!(main.allows(&root, Interaction::Command));
    assert!(!thread.allows(&root, Interaction::Command));
    assert!(b.approval(&root, "Proceed?", &thread).await.is_err());
    let pending = b.approval(&root, "Proceed?", &main).await.unwrap();

    a["id"] = json!("reply");
    a["replyToId"] = json!("root");
    let reply = message(&b, &a);
    assert_eq!(reply.thread_id(), Some("root"));
    assert!(!main.allows(&reply, Interaction::Command));
    assert!(thread.allows(&reply, Interaction::Command));
    assert!(!other.allows(&reply, Interaction::Command));
    assert!(b.approval(&reply, "Proceed?", &main).await.is_err());
    let second = b.approval(&reply, "Proceed?", &thread).await.unwrap();
    let sent = host.0.lock().unwrap();
    for (i, target) in ["root", "reply"].into_iter().enumerate() {
        assert_eq!(sent[i]["conversation"]["id"], "channel;messageid=root");
        assert_eq!(sent[i]["replyToId"], target);
    }
    a["id"] = json!("action");
    a["text"] = Value::Null;
    for (i, prompt, allowed, denied) in
        [(0, &pending, &main, &thread), (1, &second, &thread, &main)]
    {
        a["replyToId"] = json!(prompt.message_id());
        a["value"] = sent[i]["attachments"][0]["content"]["actions"][0]["data"].clone();
        let e = b.verified_activity(&a).unwrap().unwrap();
        assert_eq!(prompt.admit(&e, allowed), Some(TeamsDecision::Approve));
        assert_eq!(prompt.admit(&e, denied), None);
        let mut wrong = a.clone();
        wrong["conversation"]["id"] = json!("channel;messageid=other");
        assert_eq!(
            prompt.admit(&b.verified_activity(&wrong).unwrap().unwrap(), allowed),
            None
        );
    }
}

#[test]
fn refuse_unproven_channel_context() {
    let b = bot(&Host::default());
    for (physical, parent) in [
        ("channel", None),
        ("channel", Some("root")),
        ("channel", Some("other")),
        ("elsewhere;messageid=root", Some("root")),
        ("channel;messageid=", None),
        ("channel;messageid=root;messageid=other", Some("root")),
        ("channel;messageid=root", None),
        ("channel;messageid=root", Some("other")),
        ("channel;messageid=event", Some("event")),
    ] {
        let mut a = activity();
        a["conversation"] = json!({"id":physical,"tenantId":"tenant","conversationType":"channel"});
        a["channelData"] = json!({"channel":{"id":"channel"}});
        if let Some(id) = parent {
            a["replyToId"] = json!(id);
        }
        assert!(matches!(
            b.verified_activity(&a),
            Err(Error::WrongDestination)
        ));
    }
}

#[test]
fn only_a_confirmed_channel_post_can_use_a_distinct_activity_id() {
    let b = bot(&Host::default());
    let mut a = activity();
    a["conversation"] =
        json!({"id":"c;messageid=root","tenantId":"tenant","conversationType":"channel"});
    a["channelData"] = json!({"channel":{"id":"c"}});
    assert!(b.verified_activity(&a).is_err());
    let Some(TeamsEvent::Message(m)) = b.verified_channel_post(&a).unwrap() else {
        panic!()
    };
    assert_eq!(m.event_id(), "event");
    assert_eq!(m.thread_id(), None);
    a["replyToId"] = json!("root");
    assert!(b.verified_channel_post(&a).is_err());
    assert_eq!(message(&b, &a).thread_id(), Some("root"));
}
