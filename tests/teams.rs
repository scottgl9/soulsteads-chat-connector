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
        json!({"id":"thread","tenantId":"tenant","conversationType":"channel"});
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
    assert_eq!(sent[0]["conversation"]["id"], "thread");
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
