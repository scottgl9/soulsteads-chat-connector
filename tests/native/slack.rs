use crate::{Provider, Reply, access::*, commands::*, slack::*, test_support::live::*};
use serde_json::{Value, json};
#[tokio::test]
#[ignore = "requires tests/native/run.py"]
async fn sim_slack() {
    let mut bot = Slack::new(
        "xoxb-mock-bot-token",
        "mock-signing-secret",
        "T0MOCK0000",
        "A0MOCK0000",
    )
    .unwrap();
    bot.origin = "http://127.0.0.1:14041".into();
    let trigger = |endpoint: &str, mut v: Value| {
        v["channel"] = json!("general");
        v["user"] = json!("alice");
        post(format!("http://127.0.0.1:14041/mock/{endpoint}"), "test", v)
    };
    trigger("messages", json!({"text":"qa ping"})).await;
    let x = delivery("slack-message").await;
    let incoming: Value = serde_json::from_str(field(&x, "body")).unwrap();
    let Ingress::Message(m) = bot
        .event(
            field(&x, "time"),
            field(&x, "sig"),
            field(&x, "body").as_bytes(),
        )
        .unwrap()
    else {
        panic!()
    };
    let r = rules(Provider::Slack, m.conversation_id(), m.sender_id(), "");
    let p = AccessPolicy::new(&r);
    let reply = bot.reply(&m, "pong").await.unwrap();
    trigger(
        "commands",
        json!({"command":"/qaping","text":"high effort"}),
    )
    .await;
    let x = delivery("slack-slash").await;
    let cmd = bot.slash_command(
        &CommandCatalog::new(&COMMANDS).unwrap(),
        field(&x, "time"),
        field(&x, "sig"),
        field(&x, "content"),
        field(&x, "body").as_bytes(),
        &p,
    );
    let choices = [MenuChoice {
        id: "blue",
        label: "Blue",
    }];
    let dropdown = bot
        .post_menu(&m, "pick", "qa2", MenuStyle::Dropdown, &choices, &p)
        .await
        .unwrap();
    let stored = post(
        "http://127.0.0.1:14045/select".into(),
        "test",
        json!({"ts":dropdown.message_id(),"reply":reply.message_id}),
    )
    .await;
    assert_eq!(stored["root"], incoming["event"]["ts"]);
    let x = delivery("slack-action").await;
    let select = |policy: &AccessPolicy| {
        bot.menu_action(
            &dropdown,
            field(&x, "time"),
            field(&x, "sig"),
            field(&x, "body").as_bytes(),
            policy,
        )
    };
    assert_eq!(select(&p).unwrap(), "blue");
    assert!(select(&AccessPolicy::default()).is_err());
    let menu = bot
        .post_menu(&m, "choose", "qa", MenuStyle::Buttons, &choices, &p)
        .await
        .unwrap();
    trigger(
        "actions",
        json!({"ts":menu.message_id(),"action_id":"qa:blue","block_id":"qa","value":"blue"}),
    )
    .await;
    let x = delivery("slack-action").await;
    let selection = bot.menu_action(
        &menu,
        field(&x, "time"),
        field(&x, "sig"),
        field(&x, "body").as_bytes(),
        &p,
    );
    let a = bot
        .post_approval_reactions(&m, "test only", &p)
        .await
        .unwrap();
    trigger(
        "reactions",
        json!({"ts":a.message_timestamp(),"name":"white_check_mark","action":"add"}),
    )
    .await;
    let x = delivery("slack-reaction_added").await;
    let decision = bot
        .approval_reaction(
            &a,
            field(&x, "time"),
            field(&x, "sig"),
            field(&x, "body").as_bytes(),
            &p,
        )
        .unwrap()
        .and_then(|v| v.authorized_decision(&p));
    assert!(a.failed_seeds().is_empty());
    assert_eq!(decision, Some(ApprovalDecision::Approve));
    assert_eq!(selection.unwrap(), "blue");
    assert_eq!(cmd.unwrap().arguments, "high effort");
}
