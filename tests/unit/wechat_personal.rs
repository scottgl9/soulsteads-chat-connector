use super::*;
use crate::{
    Chat, ReplyOutcome,
    access::{AccessRule, ContextScope, SenderScope},
    commands::{CommandCatalog, CommandSpec},
    test_support::server,
};

const OWNER: &str = "owner@im.wechat";
const BOT: &str = "example@im.bot";
const API: &str = "https://ilinkai.weixin.qq.com";

fn account() -> PersonalWeChat {
    PersonalWeChat::restore(BOT, OWNER, API, "local").unwrap()
}

fn event() -> Value {
    json!({"from_user_id":OWNER,"to_user_id":BOT,"message_type":1,"message_state":2,
        "message_id":"18446744073709551615","context_token":"secret-context",
        "item_list":[{"type":1,"text_item":{"text":"hello\nworld"}}]})
}

#[test]
fn accept_only_documented_ilink_origins_and_an_owner_pair() {
    for invalid in [
        "https://example.com",
        "https://ilinkai.weixin.qq.com.evil.org",
        "http://ilinkai.weixin.qq.com",
        "https://idc-1.weixin.qq.com@other.test",
        "https://idc-4.wechat.com/path",
        "https://idc-.wechat.com",
        "https://idc-3.wechat.com:444",
    ] {
        assert!(PersonalWeChat::restore(BOT, OWNER, invalid, "local").is_err());
    }
    for valid in [
        API,
        "https://idc-3.weixin.qq.com/",
        "https://ilinkai.wechat.com",
    ] {
        assert!(PersonalWeChat::restore(BOT, OWNER, valid, "local").is_ok());
    }
    assert!(PersonalWeChat::restore(BOT, BOT, API, "local").is_err());
    assert!(PersonalWeChat::restore(BOT, OWNER, API, "bad token").is_err());
}

#[test]
fn only_completed_owner_text_with_an_exact_reply_context() {
    let bot = account();
    let m = bot.decode(&event()).unwrap();
    assert_eq!(m.text(), "hello\nworld");
    assert_eq!(m.event_id(), u64::MAX.to_string());
    assert!(!format!("{m:?}").contains("secret-context"));
    for (field, value) in [
        ("message_type", json!(2)),
        ("message_state", json!(1)),
        ("group_id", json!("family")),
        ("to_user_id", json!("another@im.bot")),
        ("from_user_id", json!("other@im.wechat")),
        ("delete_time_ms", json!(1)),
        ("message_id", json!(0)),
        ("context_token", json!("")),
        ("item_list", json!([{"type":2}])),
        (
            "item_list",
            json!([{"type":1,"text_item":{"text":"/help"}},{"type":3}]),
        ),
    ] {
        let mut v = event();
        v[field] = value;
        assert!(bot.decode(&v).is_none(), "{field}");
    }
    let posted = crate::PostedReply::new(
        &m,
        Receipt {
            message_id: "local".into(),
        },
    );
    assert_eq!(
        posted.validate(&account().decode(&event()).unwrap()),
        Err(Error::WrongDestination)
    );
}

#[tokio::test]
async fn expired_and_invalid_login_never_yield_an_account() {
    for (status, expected) in [
        (json!({"status":"expired"}), true),
        (json!({"status":"verify_code_blocked"}), true),
        (
            json!({"status":"confirmed","ilink_bot_id":BOT,"ilink_user_id":OWNER,"bot_token":"local","baseurl":"https://example.com"}),
            false,
        ),
        (
            json!({"status":"scaned_but_redirect","redirect_host":"other.test"}),
            false,
        ),
    ] {
        let (url, _calls) = server(vec![
            (
                200,
                "",
                json!({"qrcode":"session","qrcode_img_content":"local"}).to_string(),
            ),
            (200, "", status.to_string()),
        ]);
        let mut login = Pairing::request(&url).await.unwrap();
        assert!(login.poll(Some("1234")).await.is_err());
        let result = login.poll(None).await;
        if expected {
            assert!(matches!(result, Ok(Status::Expired)));
            assert!(login.qr_svg().is_empty());
            assert!(login.poll(None).await.is_err());
        } else {
            assert!(result.is_err());
        }
    }
}

#[tokio::test]
async fn preserve_checkpoint_on_idle_and_stop_on_errors() {
    let (url, calls) = server(vec![
        (
            200,
            "",
            json!({"ret":0,"msgs":[],"get_updates_buf":""}).to_string(),
        ),
        (200, "", json!({"ret":0,"msgs":[event()]}).to_string()),
        (200, "", json!({"ret":0,"errcode":-14}).to_string()),
        (200, "", json!({"ret":0}).to_string()),
        (200, "", json!({"ret":0,"errcode":11}).to_string()),
        (200, "", "{}".into()),
    ]);
    let mut bot = account();
    bot.origin = url;
    let m = bot.decode(&event()).unwrap();
    assert_eq!(bot.poll("current").await.unwrap().next_cursor, "current");
    assert!(matches!(bot.poll("current").await, Err(Error::Payload)));
    assert!(matches!(
        bot.poll("current").await,
        Err(Error::Authentication)
    ));
    assert_eq!(bot.typing(&m).await, Ok(TypingOutcome::Unsupported));
    assert_eq!(bot.reply(&m, "hey").await, Err(Error::ProviderRejected));
    assert_eq!(
        ReplyOutcome::classify(&bot.reply(&m, "again").await),
        ReplyOutcome::Unknown
    );
    let sent: Vec<_> = calls.try_iter().collect();
    assert_eq!(sent.len(), 6);
    assert!(sent[0].request.starts_with("POST /ilink/bot/getupdates "));
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|v| v.eq_ignore_ascii_case("authorization: Bearer local"))
    );
    assert_eq!(sent[0].body["get_updates_buf"], "current");
}

#[tokio::test]
#[ignore = "run tests/chat_apps/simulate.py"]
async fn simulate_personal() {
    let url = format!(
        "http://127.0.0.1:{}",
        std::env::var("CHAT_SIM_PORT")
            .unwrap()
            .parse::<u16>()
            .unwrap()
    );
    let mut pairing = Pairing::request(&url).await.unwrap();
    assert!(!pairing.qr_terminal().is_empty());
    http::checked(
        http::client(Duration::from_secs(5))
            .unwrap()
            .post(format!("{url}/scan"))
            .json(&json!({"svg":pairing.qr_svg(),"terminal":pairing.qr_terminal()})),
    )
    .await
    .unwrap();
    assert!(matches!(pairing.poll(None).await, Ok(Status::Scanned)));
    assert!(matches!(pairing.poll(None).await, Ok(Status::PinRequired)));
    assert!(pairing.poll(None).await.is_err());
    assert!(matches!(
        pairing.poll(Some("012345")).await,
        Ok(Status::Scanned)
    ));
    let Status::Connected(account) = pairing.poll(None).await.unwrap() else {
        panic!()
    };
    assert!(pairing.qr_svg().is_empty());
    assert!(pairing.qr_terminal().is_empty());
    assert!(pairing.poll(None).await.is_err());
    let mut bot = PersonalWeChat::restore(
        account.bot_id(),
        account.owner_id(),
        account.base_url(),
        account.token_for_storage(),
    )
    .unwrap();
    bot.origin = url;
    let first = bot.poll("").await.unwrap();
    assert_eq!(first.skipped, 2);
    let [msg, cmd] = first.messages.as_slice() else {
        panic!()
    };
    assert_eq!(account.reply(msg, "no").await, Err(Error::WrongDestination));
    let rules = [
        Interaction::Command,
        Interaction::Approval,
        Interaction::Text,
    ]
    .map(|interaction| AccessRule {
        provider: Provider::WeChatPersonal,
        conversation: OWNER,
        sender: SenderScope::Exact(OWNER),
        context: ContextScope::Main,
        interaction,
    });
    let p = AccessPolicy::new(&rules);
    let none = AccessPolicy::default();
    assert!(p.allows(msg, Interaction::Text));
    let catalog = CommandCatalog::new(&[CommandSpec {
        name: "help",
        description: "Help",
    }])
    .unwrap();
    assert_eq!(
        catalog.admit_text(cmd, &p, None).unwrap().arguments,
        "reports"
    );
    assert!(catalog.admit_text(cmd, &none, None).is_none());
    assert_eq!(bot.indicate_typing(msg).await, Ok(TypingOutcome::Sent));
    assert_eq!(bot.cancel_typing(msg).await, Ok(TypingOutcome::Sent));
    bot.respond_quoted(msg, "pong").await.unwrap();
    let mut menu = bot
        .choices(cmd, "Choose", &["Red", "Blue"], &p)
        .await
        .unwrap();
    let second = bot.poll(&first.next_cursor).await.unwrap();
    let pick = &second.messages[0];
    assert_eq!(menu.admit(pick, &none), None);
    assert_eq!(menu.admit(pick, &p), Some(Decision::Choice(1)));
    assert_eq!(menu.admit(pick, &p), None);
    let mut cursor = second.next_cursor;
    for decision in [Decision::Approve, Decision::Deny] {
        let mut prompt = bot.approval(cmd, "Publish?", &p).await.unwrap();
        assert_eq!(prompt.admit(pick, &p), None);
        let updates = bot.poll(&cursor).await.unwrap();
        let answer = &updates.messages[0];
        let mut other = event();
        other["item_list"][0]["text_item"]["text"] = json!(answer.text());
        assert_eq!(prompt.admit(&account.decode(&other).unwrap(), &p), None);
        assert_eq!(prompt.admit(answer, &none), None);
        assert_eq!(prompt.admit(answer, &p), Some(decision));
        assert_eq!(prompt.admit(answer, &p), None);
        cursor = updates.next_cursor;
    }
}
