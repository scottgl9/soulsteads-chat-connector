use crate::{Provider, Reply, access::*, matrix::*, test_support::live::*};
use serde_json::{Value, json};
#[tokio::test]
#[ignore = "requires tests/native/run.py"]
async fn matrix_live() {
    let d = read("matrix");
    let room = field(&d, "room");
    let base = "http://127.0.0.1:18008";
    let bot = Matrix::connect(base, field(&d, "robot"), [room.to_owned()])
        .await
        .unwrap();
    let api = |path: &str| format!("{base}/_matrix/client/v3/rooms/{room}/{path}");
    let send = |typ: &str, v: Value, user| {
        request(
            reqwest::Method::PUT,
            api(&format!("send/{typ}/{}", uuid::Uuid::new_v4())),
            field(&d, user),
            v,
        )
    };
    let mut cursor = bot.sync(None).await.unwrap().next_batch;
    let mut root = String::new();
    for thread in [false, true] {
        let mut v = json!({"msgtype":"m.text","body":"ping"});
        if thread {
            v["m.relates_to"] = json!({"rel_type":"m.thread","event_id":root,"is_falling_back":true,"m.in_reply_to":{"event_id":root}});
        }
        let event = send("m.room.message", v, "person").await;
        let stored = request(
            reqwest::Method::GET,
            api(&format!("event/{}", field(&event, "event_id"))),
            field(&d, "robot"),
            Value::Null,
        )
        .await;
        assert_eq!(stored["content"]["body"], "ping");
        let mut batch = bot.sync(Some(&cursor)).await.unwrap();
        assert!(batch.limited_rooms.is_empty());
        for _ in 0..3 {
            if batch
                .messages
                .iter()
                .any(|m| m.event_id() == event["event_id"])
            {
                break;
            }
            batch = bot.sync(Some(&batch.next_batch)).await.unwrap();
            assert!(batch.limited_rooms.is_empty());
        }
        let msg = batch
            .messages
            .iter()
            .find(|m| m.event_id() == event["event_id"])
            .unwrap();
        let r = rules(Provider::Matrix, room, "@person:qa.test", &root);
        let p = AccessPolicy::new(&r);
        assert!(p.allows(msg, Interaction::Command));
        let reply = bot.reply(msg, "pong").await.unwrap();
        let menu = bot
            .reply_with_choices(
                msg,
                "choose",
                &[
                    MatrixChoice {
                        key: MatrixChoiceKey::One,
                        label: "Blue",
                    },
                    MatrixChoice {
                        key: MatrixChoiceKey::Two,
                        label: "Red",
                    },
                ],
            )
            .await
            .unwrap();
        let approve = bot
            .reply_with_approval_reactions(msg, "test only", &p)
            .await
            .unwrap();
        for id in [
            &reply.message_id[..],
            menu.prompt_event_id(),
            approve.prompt_event_id(),
        ] {
            let stored = request(
                reqwest::Method::GET,
                api(&format!("event/{id}")),
                field(&d, "person"),
                Value::Null,
            )
            .await;
            let rel = &stored["content"]["m.relates_to"];
            assert_eq!(rel["m.in_reply_to"]["event_id"], event["event_id"]);
            if thread {
                assert_eq!(rel["event_id"], root);
                assert_eq!(rel["rel_type"], "m.thread");
            }
        }
        assert!(menu.failed_seeds().is_empty() && approve.failed_seeds().is_empty());
        for (u, t, k) in [
            ("other", approve.prompt_event_id(), "✅"),
            ("person", menu.prompt_event_id(), "2️⃣"),
            (
                "person",
                approve.prompt_event_id(),
                if thread { "❌" } else { "✅" },
            ),
        ] {
            send(
                "m.reaction",
                json!({"m.relates_to":{"rel_type":"m.annotation","event_id":t,"key":k}}),
                u,
            )
            .await;
        }
        let b = bot
            .sync_with_interactions(Some(&batch.next_batch), &[&menu], &[&approve], &p)
            .await
            .unwrap();
        assert_eq!(b.events.len(), 2);
        assert!(matches!(&b.events[0],MatrixInteraction::Choice(c) if c.key==MatrixChoiceKey::Two));
        assert!(
            matches!(&b.events[1],MatrixInteraction::Approval(a) if a.authorized_decision(&p)==Some(if thread{MatrixApprovalDecision::Deny}else{MatrixApprovalDecision::Approve})&&a.authorized_decision(&AccessPolicy::default()).is_none())
        );
        cursor = b.next_batch;
        root = msg.event_id().into();
    }
}
