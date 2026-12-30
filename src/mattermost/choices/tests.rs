use super::*;
use crate::{
    access::{AccessRule, ContextScope, SenderScope},
    test_support::server,
};

const TEAM: &str = "tttttttttttttttttttttttttt";
const ACTOR: &str = "uuuuuuuuuuuuuuuuuuuuuuuuuu";
const CHANNEL: &str = "cccccccccccccccccccccccccc";
const ROOT: &str = "rrrrrrrrrrrrrrrrrrrrrrrrrr";
const EVENT: &str = "eeeeeeeeeeeeeeeeeeeeeeeeee";
const PROMPT: &str = "pppppppppppppppppppppppppp";
const BOT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbb";
const TOKEN: &str = "test.bot.token";
const URL: &str = "https://integrations.example.com/mattermost/choice";
const NONCE: [u8; 32] = [0x42; 32];
const MIME: &str = "application/json; charset=utf-8";
const CHOICES: &[MattermostChoice<'_>] = &[
    MattermostChoice {
        id: "blue",
        label: "Blue",
    },
    MattermostChoice {
        id: "red",
        label: "Red",
    },
];

fn message(connector: &Mattermost, root: &str) -> Message {
    super::super::posted(
        &json!({
            "event":"posted",
            "data":{"post":json!({
                "id":EVENT,"type":"","user_id":ACTOR,"channel_id":CHANNEL,
                "root_id":root,"message":"choose","props":{},"delete_at":0
            }).to_string()}
        }),
        connector.api.as_str(),
        BOT,
    )
    .unwrap()
}

fn rule(context: ContextScope<'static>) -> AccessRule<'static> {
    AccessRule {
        provider: Provider::Mattermost,
        conversation: CHANNEL,
        context,
        sender: SenderScope::Exact(ACTOR),
        interaction: Interaction::Command,
    }
}

fn response(root: &str) -> (u16, &'static str, String) {
    (
        201,
        "",
        json!({"id":PROMPT,"channel_id":CHANNEL,"root_id":root}).to_string(),
    )
}

fn callback(context: Value) -> Value {
    json!({"team_id":TEAM,"channel_id":CHANNEL,"user_id":ACTOR,"post_id":PROMPT,"context":context})
}

#[tokio::test]
async fn posts_native_controls_with_exact_scope_and_admits_real_callback_shape() {
    let (site, calls) = server(vec![response(ROOT), response("")]);
    let mm = Mattermost::new(&format!("{site}/mattermost"), TOKEN, BOT).unwrap();
    let route = MattermostChoiceRoute::new(TEAM, URL).unwrap();
    let rules = [rule(ContextScope::Main), rule(ContextScope::Thread(ROOT))];
    let policy = AccessPolicy::new(&rules);
    let threaded = mm
        .post_choices(
            &message(&mm, ROOT),
            "Select @here",
            &route,
            MattermostChoiceMenu::Buttons(CHOICES),
            NONCE,
            &policy,
        )
        .await
        .unwrap();
    let main = mm
        .post_choices(
            &message(&mm, ""),
            "Select a color",
            &route,
            MattermostChoiceMenu::StaticList {
                label: "Color",
                choices: CHOICES,
            },
            NONCE,
            &policy,
        )
        .await
        .unwrap();
    let button_post = calls.recv().unwrap();
    assert!(
        button_post
            .request
            .starts_with("POST /mattermost/api/v4/posts?silent=true ")
    );
    assert!(
        button_post
            .headers
            .iter()
            .any(|h| h.eq_ignore_ascii_case("authorization: bearer test.bot.token"))
    );
    assert_eq!(button_post.body["channel_id"], CHANNEL);
    assert_eq!(button_post.body["root_id"], ROOT);
    assert_eq!(button_post.body["message"], "Select @\u{200b}here");
    let button = &button_post.body["props"]["attachments"][0]["actions"][0];
    assert_eq!(button["name"], "Blue");
    assert_eq!(button["id"], "choiceblue");
    assert_eq!(button["type"], "button");
    assert_eq!(button["integration"]["url"], URL);
    let response = callback(button["integration"]["context"].clone()).to_string();
    assert_eq!(
        threaded.admit(MIME, response.as_bytes(), &policy).unwrap(),
        MattermostChoiceSelection {
            choice_id: "blue",
            post_id: PROMPT,
            channel_id: CHANNEL,
            sender_id: ACTOR,
            thread_id: Some(ROOT),
        }
    );

    let select_post = calls.recv().unwrap();
    assert_eq!(select_post.body["root_id"], "");
    let select = &select_post.body["props"]["attachments"][0]["actions"][0];
    assert_eq!(select["type"], "select");
    assert_eq!(select["options"][1], json!({"text":"Red","value":"red"}));
    assert!(select.get("data_source").is_none());
    let mut selection_context = select["integration"]["context"].clone();
    selection_context["selected_option"] = json!("red");
    let response = callback(selection_context).to_string();
    let selected = main.admit(MIME, response.as_bytes(), &policy).unwrap();
    assert_eq!(selected.choice_id, "red");
    assert_eq!(selected.thread_id, None);
}

#[tokio::test]
async fn refuses_mismatches_revocation_and_invalid_choice_payloads() {
    let (site, calls) = server(vec![response(ROOT)]);
    let mm = Mattermost::new(&site, TOKEN, BOT).unwrap();
    let route = MattermostChoiceRoute::new(TEAM, URL).unwrap();
    let rules = [rule(ContextScope::Thread(ROOT))];
    let policy = AccessPolicy::new(&rules);
    let to = message(&mm, ROOT);
    assert!(matches!(
        mm.post_choices(
            &to,
            "Choose",
            &route,
            MattermostChoiceMenu::Buttons(CHOICES),
            NONCE,
            &AccessPolicy::default()
        )
        .await,
        Err(Error::WrongDestination)
    ));
    let pending = mm
        .post_choices(
            &to,
            "Choose",
            &route,
            MattermostChoiceMenu::Buttons(CHOICES),
            NONCE,
            &policy,
        )
        .await
        .unwrap();
    let _ = calls.recv().unwrap();
    let base = callback(json!({(NONCE_KEY):encode_nonce(NONCE),(BUTTON_KEY):"blue"}));
    for key in ["team_id", "channel_id", "user_id", "post_id"] {
        let mut value = base.clone();
        value[key] = json!("zzzzzzzzzzzzzzzzzzzzzzzzzz");
        assert!(matches!(
            pending.admit(MIME, value.to_string().as_bytes(), &policy),
            Err(Error::WrongDestination)
        ));
    }
    let revoked = AccessPolicy::default();
    assert!(matches!(
        pending.admit(MIME, base.to_string().as_bytes(), &revoked),
        Err(Error::WrongDestination)
    ));
    let wrong_context = [rule(ContextScope::Main)];
    assert!(matches!(
        pending.admit(
            MIME,
            base.to_string().as_bytes(),
            &AccessPolicy::new(&wrong_context)
        ),
        Err(Error::WrongDestination)
    ));
    let forged_context = callback(json!({(NONCE_KEY):encode_nonce([255;32]),(BUTTON_KEY):"blue"}));
    assert!(matches!(
        pending.admit(MIME, forged_context.to_string().as_bytes(), &policy),
        Err(Error::Authentication)
    ));
    for context in [
        json!({(NONCE_KEY):encode_nonce(NONCE),(BUTTON_KEY):"unregistered"}),
        json!({(NONCE_KEY):encode_nonce(NONCE),"selected_option":"blue"}),
    ] {
        assert!(matches!(
            pending.admit(MIME, callback(context).to_string().as_bytes(), &policy),
            Err(Error::Payload)
        ));
    }
    assert!(matches!(
        pending.admit("text/plain", base.to_string().as_bytes(), &policy),
        Err(Error::Payload)
    ));
    assert!(matches!(
        pending.admit(MIME, &vec![b' '; MAX_CALLBACK + 1], &policy),
        Err(Error::Payload)
    ));
    let mut root_supplied = base;
    root_supplied["root_id"] = json!("untrusted");
    assert_eq!(
        pending
            .admit(MIME, root_supplied.to_string().as_bytes(), &policy)
            .unwrap()
            .thread_id,
        Some(ROOT)
    );
}

#[test]
fn rejects_untrusted_url_shapes_and_invalid_registration() {
    let mut callback = Url::parse(URL).unwrap();
    let route = MattermostChoiceRoute::new(TEAM, callback.as_str()).unwrap();
    callback.set_username("fixture-user").unwrap();
    callback.set_password(Some("fixture-password")).unwrap();
    assert!(matches!(
        MattermostChoiceRoute::new(TEAM, callback.as_str()),
        Err(Error::Configuration)
    ));
    for url in [
        "http://callback.example.com",
        "https://callback.example.com/?token=secret",
        "https://callback.example.com/#fragment",
        "/relative",
    ] {
        assert!(MattermostChoiceRoute::new(TEAM, url).is_err(), "{url}");
    }
    let duplicate = [CHOICES[0], CHOICES[0]];
    let bad = [MattermostChoice {
        id: "contains-hyphen",
        label: "Invalid",
    }];
    for choices in [&duplicate[..], &bad[..], &[]] {
        assert!(actions(&route, MattermostChoiceMenu::Buttons(choices), "unused").is_err());
    }
}

#[tokio::test]
async fn rejects_provider_delivery_into_a_different_thread() {
    let (site, calls) = server(vec![response("")]);
    let mm = Mattermost::new(&site, TOKEN, BOT).unwrap();
    let route = MattermostChoiceRoute::new(TEAM, URL).unwrap();
    let rules = [rule(ContextScope::Thread(ROOT))];
    assert!(matches!(
        mm.post_choices(
            &message(&mm, ROOT),
            "Choose",
            &route,
            MattermostChoiceMenu::Buttons(CHOICES),
            NONCE,
            &AccessPolicy::new(&rules),
        )
        .await,
        Err(Error::Payload)
    ));
    let _ = calls.recv().unwrap();
}
