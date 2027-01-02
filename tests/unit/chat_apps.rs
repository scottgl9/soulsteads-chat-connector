use super::*;
use crate::{
    Provider, Reply,
    access::{AccessRule, ContextScope, SenderScope},
    test_support::server,
};
use serde_json::{Value, json};

fn grants(
    provider: Provider,
    conversation: &'static str,
    sender: &'static str,
    context: ContextScope<'static>,
) -> [AccessRule<'static>; 2] {
    [Interaction::Approval, Interaction::Command].map(|interaction| AccessRule {
        provider,
        conversation,
        sender: SenderScope::Exact(sender),
        context,
        interaction,
    })
}

fn simulator() -> String {
    let port = std::env::var("CHAT_SIM_PORT")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    format!("http://127.0.0.1:{port}")
}

async fn receive(name: &str) -> Value {
    crate::http::body_json(
        crate::http::client(std::time::Duration::from_secs(4))
            .unwrap()
            .get(format!("{}/event/{name}", simulator())),
    )
    .await
    .unwrap()
}

#[cfg(feature = "google-chat")]
mod google {
    use super::*;
    use crate::google_chat::{GoogleChat, GoogleChatEvent as Event};
    const THREAD: &str = "spaces/A/threads/t";
    const CREATED: &str = "google.workspace.chat.reaction.v1.created";
    fn event() -> Value {
        json!({"type":"MESSAGE","user":{"name":"users/7","type":"HUMAN"},"space":{"name":"spaces/A"},
            "message":{"sender":{"name":"users/7","type":"HUMAN"},"text":"ping",
                "space":{"name":"spaces/A"},"name":"spaces/A/messages/t.t",
                "thread":{"name":THREAD},"createTime":"2026-01-01T01:00:00Z"}})
    }
    fn bot() -> GoogleChat {
        GoogleChat::connect("local").unwrap()
    }
    fn decode(bot: &GoogleChat, v: &Value) -> Message {
        let Event::Message(msg) = bot.verified_event(v).unwrap().unwrap() else {
            panic!()
        };
        msg
    }
    fn selection(bot: &GoogleChat, v: &Value) -> Selection {
        let Event::Selection(s) = bot.verified_event(v).unwrap().unwrap() else {
            panic!()
        };
        s
    }
    #[test]
    fn distinguish_roots_threads_and_conflicting_commands() {
        let bot = bot();
        let mut e = event();
        let m = decode(&bot, &e);
        assert_eq!(m.context(), crate::ChatContext::Main);
        e["message"]["threadReply"] = json!(true);
        let m = decode(&bot, &e);
        assert_eq!(m.thread_id(), Some(THREAD));
        for (path, bad) in [
            ("/message/name", "spaces/B/messages/t.t"),
            ("/message/name", "spaces/A/messages/.."),
            ("/message/thread/name", "spaces/B/threads/b"),
            ("/user/name", "users/9"),
            ("/message/sender/type", "BOT"),
        ] {
            let mut v = e.clone();
            *v.pointer_mut(path).unwrap() = json!(bad);
            assert!(bot.verified_event(&v).is_err());
        }
        e["message"]["annotations"] =
            json!([{"type":"SLASH_COMMAND","slashCommand":{"commandId":"3"}}]);
        assert!(matches!(
            bot.verified_event(&e),
            Ok(Some(Event::Command { id: 3, .. }))
        ));
        e["message"]["slashCommand"] = json!({"commandId":"7"});
        assert!(bot.verified_event(&e).is_err());
    }
    #[test]
    fn quick_command_keeps_its_thread_and_rejects_another_space() {
        let api = bot();
        let mut e = json!({"type":"APP_COMMAND","space":{"name":"spaces/A"},
            "user":{"name":"users/7","type":"HUMAN"},"eventTime":"2026-01-01T01:00:00Z",
            "appCommandMetadata":{"appCommandId":19,"appCommandType":"QUICK_COMMAND"},
            "thread":{"name":THREAD}});
        let Event::Command { id: 19, message } = api.verified_event(&e).unwrap().unwrap() else {
            panic!()
        };
        assert_eq!(message.thread_id(), Some(THREAD));
        e["thread"]["name"] = json!("spaces/B/threads/t");
        assert!(api.verified_event(&e).is_err());
    }

    #[tokio::test]
    async fn exact_quote_and_no_fallback_on_missing_thread() {
        let (url, calls) = server(vec![
            (200, "", json!({"name":"spaces/A/messages/b.b"}).to_string()),
            (404, "", "{}".into()),
        ]);
        let mut api = bot();
        api.origin = url;
        let mut e = event();
        e["message"]["lastUpdateTime"] = json!("2026-01-01T02:00:00Z");
        let m = decode(&api, &e);
        check_session(&m, &decode(&bot(), &e));
        assert_eq!(bot().reply(&m, "no").await, Err(Error::WrongDestination));
        api.refresh_access_token("fresh").unwrap();
        api.reply(&m, "ok").await.unwrap();
        let call = calls.recv().unwrap();
        assert!(call.request.starts_with("POST /spaces/A/messages "));
        assert!(
            call.headers
                .iter()
                .any(|h| h.trim().eq_ignore_ascii_case("authorization: Bearer fresh"))
        );
        assert_eq!(
            call.body["quotedMessageMetadata"]["lastUpdateTime"],
            e["message"]["lastUpdateTime"]
        );
        assert!(call.body["thread"].is_null());
        e["message"]["threadReply"] = json!(true);
        let m = decode(&api, &e);
        assert_eq!(api.reply(&m, "ok").await, Err(Error::Rejected(404)));
        assert!(
            calls
                .recv()
                .unwrap()
                .request
                .contains("messageReplyOption=REPLY_MESSAGE_OR_FAIL")
        );
    }

    #[tokio::test]
    async fn private_receipts_require_exact_audience_after_rotation() {
        use crate::ReplyOutcome;
        let (url, calls) = server(vec![
            (200, "", json!({"name":"spaces/A/messages/a.a"}).to_string()),
            (
                200,
                "",
                json!({"name":"spaces/A/messages/a.b","privateMessageViewer":{"name":"users/8"}})
                    .to_string(),
            ),
            (
                200,
                "",
                json!({"name":"spaces/A/messages/a.c","privateMessageViewer":{"name":"users/7"}})
                    .to_string(),
            ),
        ]);
        let mut api = bot();
        api.origin = url;
        let mut e = event();
        e["message"]["slashCommand"] = json!({"commandId":17});
        let Event::Command { message, .. } = api.verified_event(&e).unwrap().unwrap() else {
            panic!()
        };
        api.refresh_access_token("rotated").unwrap();
        assert!(api.refresh_access_token("bad token").is_err());
        assert_eq!(
            bot().reply(&message, "no").await,
            Err(Error::WrongDestination)
        );
        for expected in [
            ReplyOutcome::Unknown,
            ReplyOutcome::Unknown,
            ReplyOutcome::Accepted,
        ] {
            assert_eq!(
                ReplyOutcome::classify(&api.reply(&message, "private").await),
                expected
            );
            let call = calls.recv().unwrap();
            assert_eq!(call.body["privateMessageViewer"]["name"], "users/7");
            assert!(call.headers.iter().any(|h| {
                h.trim()
                    .eq_ignore_ascii_case("authorization: Bearer rotated")
            }));
        }
    }

    #[tokio::test]
    async fn exact_actor_card_session_thread_and_policy_required() {
        let (url, calls) = server(vec![(
            200,
            "",
            json!({"name":"spaces/A/messages/t.card","thread":{"name":THREAD}}).to_string(),
        )]);
        let mut api = bot();
        api.origin = url;
        let mut e = event();
        e["message"]["threadReply"] = json!(true);
        let msg = decode(&api, &e);
        let rules = grants(
            Provider::GoogleChat,
            "spaces/A",
            "users/7",
            ContextScope::Thread(THREAD),
        );
        let policy = AccessPolicy::new(&rules);
        let none = AccessPolicy::default();
        assert!(api.approval(&msg, "test", &none).await.is_err());
        let mut prompt = api.approval(&msg, "test", &policy).await.unwrap();
        let call = calls.recv().unwrap();
        let action = &call.body["cardsV2"][0]["card"]["sections"][0]["widgets"][1]["buttonList"]["buttons"]
            [1]["onClick"]["action"];
        e["type"] = json!("CARD_CLICKED");
        e["message"]["name"] = json!(prompt.message_id());
        e["action"] =
            json!({"actionMethodName":action["function"],"parameters":action["parameters"]});
        for (path, bad) in [
            ("/message/name", "spaces/A/messages/t.else"),
            ("/message/thread/name", "spaces/A/threads/b"),
            ("/user/name", "users/8"),
            ("/action/parameters/0/value", "forged"),
        ] {
            let mut v = e.clone();
            *v.pointer_mut(path).unwrap() = json!(bad);
            assert_eq!(prompt.admit(&selection(&api, &v), &policy), None);
        }
        assert_eq!(prompt.admit(&selection(&bot(), &e), &policy), None);
        let click = selection(&api, &e);
        assert_eq!(prompt.admit(&click, &none), None);
        assert_eq!(prompt.admit(&click, &policy), Some(Decision::Deny));
        assert_eq!(prompt.admit(&click, &policy), None);
        e["common"] =
            json!({"invokedFunction":"soulsteadsChoose","parameters":{"option":"conflict"}});
        assert!(api.verified_event(&e).is_err());
    }

    #[tokio::test]
    #[ignore = "run tests/chat_apps/simulate.py"]
    async fn simulate_google_chat() {
        let mut bot = bot();
        bot.origin = format!("{}/v1", simulator());
        let msg = decode(&bot, &receive("google").await);
        let rules = grants(
            Provider::GoogleChat,
            "spaces/A",
            "users/7",
            ContextScope::Thread(THREAD),
        );
        let policy = AccessPolicy::new(&rules);
        assert_eq!(
            crate::Typing::typing(&bot, &msg).await,
            Ok(crate::TypingOutcome::Unsupported)
        );
        let progress = bot.start_progress(&msg, "Thinking").await.unwrap();
        let mut e = receive("google_stop").await;
        let Event::Stop(stop) = bot.verified_event(&e).unwrap().unwrap() else {
            panic!()
        };
        assert!(progress.matches_stop(&stop));
        let other = GoogleChat::connect("local").unwrap();
        assert_eq!(
            other.discard_progress(&progress).await,
            Err(Error::WrongDestination)
        );
        let Event::Stop(stop) = other.verified_event(&e).unwrap().unwrap() else {
            panic!()
        };
        assert!(!progress.matches_stop(&stop));
        e["user"]["name"] = json!("users/9");
        let Event::Stop(stop) = bot.verified_event(&e).unwrap().unwrap() else {
            panic!()
        };
        assert!(!progress.matches_stop(&stop));
        bot.discard_progress(&progress).await.unwrap();
        bot.reply(&msg, "pong").await.unwrap();
        bot.react(&msg, "👍").await.unwrap();
        for (name, expected) in [("slash", 17), ("quick", 19)] {
            let Event::Command { id, message } =
                bot.verified_event(&receive(name).await).unwrap().unwrap()
            else {
                panic!()
            };
            assert_eq!(id, expected);
            assert!(matches!(
                bot.start_progress(&message, "private").await,
                Err(Error::Unsupported)
            ));
            bot.reply(&message, "private").await.unwrap();
        }
        let mut choices = bot
            .choices(&msg, "Pick", &["Red", "Blue"], &policy)
            .await
            .unwrap();
        let click = selection(&bot, &receive("google_choice").await);
        assert_eq!(choices.admit(&click, &policy), Some(Decision::Choice(1)));
        let mut approval = bot.approval(&msg, "Publish?", &policy).await.unwrap();
        let reaction = receive("google_reaction").await;
        assert!(
            bot.verified_reactions("google.workspace.chat.reaction.v1.deleted", &reaction)
                .unwrap()
                .is_empty()
        );
        let mut deny = reaction.clone();
        deny["reaction"]["emoji"]["unicode"] = json!("❌");
        let batch = "google.workspace.chat.reaction.v1.batchCreated";
        assert!(
            bot.verified_reactions(batch, &json!({"reactions":[reaction,deny,reaction]}))
                .unwrap()
                .is_empty()
        );
        let added = bot
            .verified_reactions(CREATED, &reaction)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(approval.admit(&added, &AccessPolicy::default()), None);
        assert_eq!(approval.admit(&added, &policy), Some(Decision::Approve));
        assert_eq!(approval.admit(&added, &policy), None);
        let mut p = bot.approval(&msg, "Again?", &policy).await.unwrap();
        assert_eq!(
            p.admit(&selection(&bot, &receive("google_choice").await), &policy),
            Some(Decision::Deny)
        );
    }
}

#[cfg(feature = "wechat")]
mod wechat {
    use super::*;
    use crate::{
        Chat, Typing,
        commands::{CommandCatalog, CommandSpec},
        wechat::{WeChat, WeChatEvent as Event},
    };
    fn catalog() -> CommandCatalog<'static> {
        CommandCatalog::new(&[CommandSpec {
            name: "help",
            description: "Show commands",
        }])
        .unwrap()
    }
    fn bot() -> WeChat {
        WeChat::connect("gh_acct", "local").unwrap()
    }
    fn event() -> Value {
        json!({"ToUserName":"gh_acct","FromUserName":"o7","MsgType":"text","Content":"ping","MsgId":"9876543210123456789"})
    }
    fn message(bot: &WeChat, e: &Value) -> Message {
        let Event::Message(msg) = bot.verified_event(e, &catalog()).unwrap().unwrap() else {
            panic!()
        };
        msg
    }
    fn click(bot: &WeChat, e: &Value) -> Selection {
        let Event::Selection(s) = bot.verified_event(e, &catalog()).unwrap().unwrap() else {
            panic!()
        };
        s
    }

    #[test]
    fn only_registered_click_keys_become_commands() {
        let api = bot();
        let mut e = json!({"ToUserName":"gh_acct","FromUserName":"o7","MsgType":"event","Event":"CLICK","CreateTime":"1770000000","EventKey":"soulsteads.unknown"});
        assert!(api.verified_event(&e, &catalog()).unwrap().is_none());
        e["EventKey"] = json!("soulsteads.help");
        let Event::Command(cmd) = api.verified_event(&e, &catalog()).unwrap().unwrap() else {
            panic!()
        };
        assert_eq!(cmd.text(), "/help");
        assert!(
            catalog()
                .admit_text(&cmd, &AccessPolicy::default(), None)
                .is_none()
        );
        e["bizmsgmenuid"] = json!("also-a-choice");
        assert!(api.verified_event(&e, &catalog()).is_err());
    }

    #[tokio::test]
    async fn scoped_wechat_controls_and_provider_errors() {
        let (url, calls) = server(vec![
            (200, "", r#"{"errcode":0}"#.into()),
            (200, "", r#"{"errcode":45015}"#.into()),
        ]);
        let mut api = bot();
        api.origin = url;
        let mut e = event();
        let msg = message(&api, &e);
        check_session(&msg, &message(&bot(), &e));
        assert_eq!(msg.event_id(), "9876543210123456789");
        assert_eq!(
            bot().reply(&msg, "blocked").await,
            Err(Error::WrongDestination)
        );
        assert_eq!(
            api.reply(&msg, &"你".repeat(683)).await,
            Err(Error::TextLimit)
        );
        let rules = grants(Provider::WeChat, "o7", "o7", ContextScope::Main);
        let p = AccessPolicy::new(&rules);
        let none = AccessPolicy::default();
        assert!(api.approval(&msg, "Ask?", &none).await.is_err());
        api.refresh_access_token("second").unwrap();
        let mut prompt = api.approval(&msg, "Ask?", &p).await.unwrap();
        let call = calls.recv().unwrap();
        assert!(
            call.request
                .contains("/message/custom/send?access_token=second ")
        );
        assert!(call.headers.iter().any(|h| {
            h.trim()
                .eq_ignore_ascii_case("content-type: application/json")
        }));
        assert_eq!(call.body["touser"], "o7");
        e["Content"] = json!("/help");
        e["bizmsgmenuid"] = call.body["msgmenu"]["list"][1]["id"].clone();
        e["FromUserName"] = json!("o8");
        assert_eq!(prompt.admit(&click(&api, &e), &p), None);
        e["FromUserName"] = json!("o7");
        assert_eq!(prompt.admit(&click(&bot(), &e), &p), None);
        let choice = click(&api, &e);
        assert_eq!(prompt.admit(&choice, &none), None);
        assert_eq!(prompt.admit(&choice, &p), Some(Decision::Deny));
        assert_eq!(prompt.admit(&choice, &p), None);
        e["ToUserName"] = json!("gh_else");
        assert!(api.verified_event(&e, &catalog()).is_err());
        assert_eq!(api.reply(&msg, "test").await, Err(Error::ProviderRejected));
    }

    #[tokio::test]
    #[ignore = "run tests/chat_apps/simulate.py"]
    async fn simulate_wechat() {
        let mut api = bot();
        api.origin = format!("{}/cgi-bin", simulator());
        let msg = message(&api, &receive("wechat").await);
        let rules = grants(Provider::WeChat, "o7", "o7", ContextScope::Main);
        let p = AccessPolicy::new(&rules);
        assert_eq!(api.typing(&msg).await, Ok(crate::TypingOutcome::Sent));
        api.cancel_typing(&msg).await.unwrap();
        let slash = message(&api, &receive("wechat_slash").await);
        let commands = catalog();
        let call = commands.admit_text(&slash, &p, None).unwrap();
        assert_eq!(call.command.name, "help");
        assert_eq!(call.arguments, "reports");
        assert!(
            commands
                .admit_text(&slash, &AccessPolicy::default(), None)
                .is_none()
        );
        api.respond_quoted(&msg, "pong").await.unwrap();
        api.replace_command_menu(&catalog()).await.unwrap();
        let Event::Command(command) = api
            .verified_event(&receive("wechat_command").await, &catalog())
            .unwrap()
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(
            catalog()
                .admit_text(&command, &p, None)
                .unwrap()
                .command
                .name,
            "help"
        );
        assert!(
            catalog()
                .admit_text(&command, &AccessPolicy::default(), None)
                .is_none()
        );
        let mut menu = api
            .choices(&msg, "Pick", &["Red", "Blue"], &p)
            .await
            .unwrap();
        let c = click(&api, &receive("wechat_choice").await);
        assert_eq!(menu.admit(&c, &p), Some(Decision::Choice(1)));
        for (endpoint, expected) in [
            ("wechat_approve", Decision::Approve),
            ("wechat_choice", Decision::Deny),
        ] {
            let mut prompt = api.approval(&msg, "Send?", &p).await.unwrap();
            assert_eq!(prompt.admit(&c, &p), None);
            let decision = click(&api, &receive(endpoint).await);
            assert_eq!(prompt.admit(&decision, &p), Some(expected));
            assert_eq!(prompt.admit(&decision, &p), None);
        }
    }
}

fn check_session(first: &Message, second: &Message) {
    let posted = crate::PostedReply::new(
        first,
        crate::Receipt {
            message_id: String::new(),
        },
    );
    assert_eq!(posted.validate(first), Ok(()));
    assert_eq!(posted.validate(second), Err(Error::WrongDestination));
}

#[cfg(feature = "chat-selection")]
#[test]
fn manual_selection_requires_exact_provider_ids() {
    use crate::chat_selection::ChatReference;
    for (provider, id, invalid) in [
        (
            Provider::GoogleChat,
            "spaces/AA_7",
            "spaces/AA_7/messages/1",
        ),
        (Provider::WeChat, "open_78", "https://example.org/open_78"),
        (Provider::WeChatPersonal, "owner@im.wechat", "owner@im.bot"),
    ] {
        assert_eq!(
            ChatReference::parse(provider, id, None).unwrap().exact_id(),
            Some(id)
        );
        assert!(ChatReference::parse(provider, invalid, None).is_err());
    }
}

#[cfg(feature = "google-chat")]
#[test]
fn batch_reactions_require_consistent_votes_from_the_same_human() {
    let bot = crate::google_chat::GoogleChat::connect("local").unwrap();
    let row = |user: &str, emoji: &str| {
        json!({"reaction":{
        "name":"spaces/A/messages/t.vote/reactions/r",
        "user":{"name":user,"type":"HUMAN"},"emoji":{"unicode":emoji}}})
    };
    let yes = row("users/7", "✅");
    let no = row("users/7", "❌");
    let other = row("users/8", "❌");
    for votes in [json!([yes, no, other]), json!([no, yes, other, other])] {
        let selections = bot
            .verified_reactions(
                "google.workspace.chat.reaction.v1.batchCreated",
                &json!({"reactions":votes}),
            )
            .unwrap();
        assert_eq!(selections.len(), 1);
        assert_eq!(selections[0].actor, "users/8");
        assert_eq!(selections[0].reaction, Some(false));
    }
}
