use crate::{Provider, Reply, access::*, test_support::live::*, whatsapp::*};
use serde_json::{Value, json};
#[tokio::test]
#[ignore = "requires tests/native/run.py"]
async fn sim_whatsapp() {
    let mut w = WhatsApp::new(
        "local-test",
        "local-synthetic-secret",
        "wamock-verify-token",
        "7777777",
        "8888888",
    )
    .unwrap();
    w.origin = "http://127.0.0.1:4004/v26.0".into();
    let inbound = |mut v: Value| async move {
        v["from"] = json!("5215555000001");
        post("http://127.0.0.1:4004/__mock/inbound".into(), "test", v).await;
        let x = delivery("wa").await;
        (
            field(&x, "sig").to_owned(),
            field(&x, "body").as_bytes().to_vec(),
        )
    };
    let (h, b) = inbound(json!({"text":"qa ping"})).await;
    let m = w.events(&h, &b).unwrap().pop().unwrap();
    let r = rules(Provider::WhatsApp, m.conversation_id(), m.sender_id(), "");
    let p = AccessPolicy::new(&r);
    w.reply(&m, "pong").await.unwrap();
    let stored = request(
        reqwest::Method::GET,
        "http://127.0.0.1:4004/__mock/messages".into(),
        "test",
        Value::Null,
    )
    .await;
    let reply = stored["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(reply["payload"]["text"]["body"], "pong");
    assert_eq!(reply["payload"]["context"]["message_id"], m.event_id());
    let menu = w
        .reply_with_quick_buttons(
            &m,
            "choose",
            &[WhatsAppQuickReplyButton {
                id: "blue",
                title: "Blue",
            }],
            &p,
        )
        .await
        .unwrap();
    let (h, b) = inbound(
        json!({"button_reply":{"id":"blue","title":"Blue"},"context_id":menu.message_id()}),
    )
    .await;
    assert_eq!(
        w.quick_reply_selections(&h, &b, &menu, &p).unwrap()[0].button_id,
        "blue"
    );
    let list = w
        .reply_with_list(
            &m,
            "pick",
            "Open",
            &[WhatsAppListRow {
                id: "red",
                title: "Red",
                description: None,
            }],
            &p,
        )
        .await
        .unwrap();
    let (h, b) =
        inbound(json!({"list_reply":{"id":"red","title":"Red"},"context_id":list.message_id()}))
            .await;
    assert_eq!(
        w.list_selections(&h, &b, &list, &p).unwrap()[0].row_id,
        "red"
    );
    let a = w
        .reply_with_approval_reactions(&m, "test only", &p)
        .await
        .unwrap();
    let (h, b) = inbound(json!({"reaction":{"message_id":a.prompt_event_id(),"emoji":"✅"}})).await;
    let decisions = w.approval_reactions(&h, &b, &a, &p).unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(
        decisions[0].authorized_decision(&AccessPolicy::default()),
        None
    );
    assert_eq!(
        decisions[0].authorized_decision(&p),
        Some(WhatsAppApprovalDecision::Approve)
    );
}
