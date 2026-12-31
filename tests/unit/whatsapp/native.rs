use super::*;
use crate::{
    access::{AccessPolicy, AccessRule, ContextScope, Interaction, SenderScope},
    commands::{CommandCatalog, CommandSpec},
};

fn delivery(events: Vec<Value>) -> Vec<u8> {
    serde_json::to_vec(&json!({"object":"whatsapp_business_account",
        "entry":[entry("1234","5678",events)]}))
    .unwrap()
}

const HELP: CommandSpec<'static> = CommandSpec {
    name: "help",
    description: "Ask for help",
};

#[tokio::test]
async fn registers_commands_once_and_keeps_other_components() {
    let catalog = CommandCatalog::new(&[HELP]).unwrap();
    let first = json!({"command_name":"orders","command_description":"View orders"});
    let expected = json!([first,{"command_name":"help","command_description":"Ask for help"}]);
    let config = |commands: Value| {
        (
            200,
            "",
            json!({"id":"5678","conversational_automation":{
        "prompts":["Hello"],"commands":commands}})
            .to_string(),
        )
    };
    let (url, requests) = server(vec![
        config(json!([first])),
        (200, "", json!({"success":true}).to_string()),
        config(expected.clone()),
        config(expected.clone()),
    ]);
    let mut api = bot("1234", "5678");
    api.origin = url;
    for _ in 0..2 {
        let _connected = api.connect(&catalog).await.unwrap();
    }
    let read = "GET /5678?fields=conversational_automation HTTP/1.1\r\n";
    assert_eq!(requests.recv().unwrap().request, read);
    let post = requests.recv().unwrap();
    assert!(
        post.request
            .starts_with("POST /5678/conversational_automation ")
    );
    assert_eq!(post.body, json!({"commands":expected}));
    for _ in 0..2 {
        assert_eq!(requests.recv().unwrap().request, read);
    }
}

#[tokio::test]
async fn refuses_unverified_command_state() {
    let catalog = CommandCatalog::new(&[HELP]).unwrap();
    let old = json!({"id":"5678","conversational_automation":{}});
    let (url, _requests) = server(
        [
            json!({"id":"9999","conversational_automation":{}}),
            json!({"id":"5678"}),
            old.clone(),
            json!({"success":true}),
            old,
        ]
        .into_iter()
        .map(|v| (200, "", v.to_string()))
        .collect(),
    );
    let mut api = bot("1234", "5678");
    api.origin = url;
    assert!(matches!(
        api.connect(&catalog).await,
        Err(Error::WrongDestination)
    ));
    assert!(matches!(api.connect(&catalog).await, Err(Error::Payload)));
    assert!(matches!(
        api.connect(&catalog).await,
        Err(Error::ProviderRejected)
    ));
}

#[tokio::test]
async fn combined_stream_keeps_quotes_choices_and_decisions_in_order() {
    let (url, requests) = server(
        [
            "wamid.buttons",
            "wamid.list",
            "wamid.approval",
            "wamid.react",
            "wamid.remove",
        ]
        .into_iter()
        .map(|id| (200, "", json!({"messages":[{"id":id}]}).to_string()))
        .collect(),
    );
    let mut api = bot("1234", "5678");
    api.origin = url;
    let connected = api
        .connect(&CommandCatalog::new(&[]).unwrap())
        .await
        .unwrap();
    let grants = [Interaction::Command, Interaction::Approval].map(|interaction| AccessRule {
        provider: Provider::WhatsApp,
        conversation: "123",
        sender: SenderScope::Exact("123"),
        context: ContextScope::Main,
        interaction,
    });
    let policy = AccessPolicy::new(&grants);
    let body = delivery(vec![event("wamid.original", "123")]);
    let incoming = api.events(&sign(&body), &body).unwrap();
    let msg = &incoming[0];
    let buttons = api
        .reply_with_quick_buttons(
            msg,
            "Choose",
            &[WhatsAppQuickReplyButton {
                id: "go",
                title: "Go",
            }],
            &policy,
        )
        .await
        .unwrap();
    let list = api
        .reply_with_list(
            msg,
            "Choose",
            "Options",
            &[WhatsAppListRow {
                id: "next",
                title: "Next",
                description: None,
            }],
            &policy,
        )
        .await
        .unwrap();
    let approval = api
        .reply_with_approval_reactions(msg, "Send?", &policy)
        .await
        .unwrap();
    let prompts = [
        WhatsAppPrompt::Buttons(&buttons),
        WhatsAppPrompt::List(&list),
        WhatsAppPrompt::Approval(&approval),
    ];
    let mut quoted = event("wamid.quoted", "123");
    quoted["context"] = json!({"id":"wamid.original"});
    let click = json!({"type":"interactive","from":"123","id":"wamid.clicked","context":{"id":"wamid.buttons"},
        "interactive":{"type":"button_reply","button_reply":{"id":"go"}}});
    let choice = json!({"type":"interactive","from":"123","id":"wamid.selected","context":{"id":"wamid.list"},
        "interactive":{"type":"list_reply","list_reply":{"id":"next"}}});
    let react = json!({"type":"reaction","from":"123","id":"wamid.decided","reaction":{"message_id":"wamid.approval","emoji":"✅"}});
    let body = delivery(vec![
        choice,
        quoted,
        click.clone(),
        click,
        react,
        event("wamid.collision", "123"),
        event("wamid.collision", "456"),
    ]);
    let read = |policy: &AccessPolicy<'_>| {
        connected
            .events(&sign(&body), &body, &prompts, policy)
            .unwrap()
    };
    let events = read(&policy);
    assert!(matches!(&events[..],[
        WhatsAppEvent::List{selection:row,..},
        WhatsAppEvent::Message{quoted_message_id:Some(id),..},
        WhatsAppEvent::Button{selection:button,..},
        WhatsAppEvent::Approval(decision)] if row.row_id=="next" && id=="wamid.original" && button.button_id=="go" && decision.event_id()=="wamid.decided"));
    assert!(matches!(
        &read(&AccessPolicy::new(&[]))[..],
        [WhatsAppEvent::Message { .. }]
    ));
    assert!(matches!(
        connected.events("bad", &body, &prompts, &policy),
        Err(Error::Authentication)
    ));
    assert!(matches!(
        connected.events(
            &sign(&body),
            &body,
            &[
                WhatsAppPrompt::Buttons(&buttons),
                WhatsAppPrompt::Buttons(&buttons)
            ],
            &policy
        ),
        Err(Error::Configuration)
    ));
    let removed = delivery(vec![
        json!({"type":"reaction","from":"123","id":"wamid.removal","reaction":{"message_id":"wamid.original","emoji":""}}),
    ]);
    let observations = connected
        .events(&sign(&removed), &removed, &prompts, &policy)
        .unwrap();
    assert!(
        matches!(&observations[..],[WhatsAppEvent::Reaction{target_id,emoji,..}] if target_id=="wamid.original" && emoji.is_empty())
    );
    for _ in 0..3 {
        requests.recv().unwrap();
    }
    assert!(matches!(
        bot("1234", "9999").react(msg, "✅").await,
        Err(Error::WrongDestination)
    ));
    for emoji in ["👍", ""] {
        api.react(msg, emoji).await.unwrap();
        let call = requests.recv().unwrap();
        assert_eq!(
            call.body,
            json!({"messaging_product":"whatsapp","recipient_type":"individual","to":"123",
            "type":"reaction","reaction":{"message_id":"wamid.original","emoji":emoji}})
        );
    }
}
