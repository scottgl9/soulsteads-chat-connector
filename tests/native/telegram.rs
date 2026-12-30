use crate::{Provider, Reply, access::*, commands::*, telegram::*, test_support::live::*};
use serde_json::json;
#[tokio::test]
#[ignore = "requires tests/native/run.py"]
async fn sim_telegram() {
    let mut t = Telegram::new("123456:TEST").unwrap();
    t.origin = "http://127.0.0.1:14042".into();
    let call = |v| post("http://127.0.0.1:14043/tg".into(), "test", v);
    let chat = -1001000000001i64;
    t.register_commands(
        &CommandCatalog::new(&COMMANDS).unwrap(),
        TelegramCommandScope::Chat(chat),
    )
    .await
    .unwrap();
    let start = call(json!({"start":true})).await;
    let b = t.poll_interactive(None, 1, true).await.unwrap();
    let TelegramInteractiveEvent::Message(m) = b.events.last().unwrap() else {
        panic!()
    };
    assert_eq!(m.text(), "/qaping high");
    let r = rules(Provider::Telegram, m.conversation_id(), m.sender_id(), "");
    let p = AccessPolicy::new(&r);
    let reply = t.reply(m, "pong").await.unwrap();
    let saved = call(json!({"check":reply.message_id.parse::<i64>().unwrap()})).await;
    let read = post(
        "http://127.0.0.1:14042/bot123456:TEST/getMyCommands".into(),
        "test",
        json!({"scope":{"type":"chat","chat_id":chat}}),
    )
    .await;
    assert_eq!(read["result"][0]["command"], "qaping");
    let menu = t
        .post_choice_menu(
            m,
            "choose",
            &[TelegramChoice {
                id: "blue",
                label: "Blue",
            }],
            &p,
        )
        .await
        .unwrap();
    let approval = t.post_reaction_approval(m, "test only", &p).await.unwrap();
    call(json!({"button":menu.source().1,"react":approval.source().1})).await;
    let events = t
        .poll_interactive(b.next_offset, 1, true)
        .await
        .unwrap()
        .events;
    let (mut choices, mut approvals) = (0, 0);
    for e in events {
        match e {
            TelegramInteractiveEvent::Choice(c) => {
                assert_eq!(menu.admit(&c, &p).unwrap(), "blue");
                assert!(menu.admit(&c, &AccessPolicy::default()).is_err());
                t.acknowledge_choice(&c).await.unwrap();
                choices += 1;
            }
            TelegramInteractiveEvent::Reaction(a) => {
                assert_eq!(
                    approval.admit(&a, &p).unwrap(),
                    TelegramApprovalDecision::Approve
                );
                assert!(approval.admit(&a, &AccessPolicy::default()).is_err());
                approvals += 1;
            }
            _ => {}
        }
    }
    assert_eq!((choices, approvals), (1, 1));
    assert_eq!(call(json!({"ack":true})).await["answered"], true);
    assert_eq!(
        saved["message"]["reply_to_message"]["message_id"],
        start["id"]
    );
}
