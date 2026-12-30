use crate::{Provider, Reply, access::*, commands::*, mattermost::*, test_support::live::*};
use serde_json::{Value, json};
#[tokio::test]
#[ignore = "requires tests/native/run.py"]
async fn mattermost_live() {
    let d = read("mattermost");
    let base = "http://127.0.0.1:18065";
    let actor = field(&d, "actor");
    let ch = field(&d, "channel");
    let team = field(&d, "team");
    let bot = Mattermost::new(base, field(&d, "bt"), field(&d, "bot")).unwrap();
    let mut gw = bot.connect_with_approval_reactions().await.unwrap();
    let call = |path: &str, v: Value| post(format!("{base}/api/v4/{path}"), field(&d, "admin"), v);
    let mut root = String::new();
    for thread in [false, true] {
        let r = rules(Provider::Mattermost, ch, actor, &root);
        let p = AccessPolicy::new(&r);
        let post = call(
            "posts",
            json!({"channel_id":ch,"message":"qa ping","root_id":root}),
        )
        .await;
        let MattermostApprovalEvent::Message(msg) =
            tokio::time::timeout(std::time::Duration::from_secs(4), gw.next_event())
                .await
                .unwrap()
                .unwrap()
        else {
            panic!()
        };
        assert_eq!(msg.event_id(), post["id"]);
        assert!(p.allows(&msg, Interaction::Command));
        let reply = bot.reply(&msg, "pong").await.unwrap();
        let stored = request(
            reqwest::Method::GET,
            format!("{base}/api/v4/posts/{}", reply.message_id),
            field(&d, "admin"),
            Value::Null,
        )
        .await;
        assert_eq!(
            stored["root_id"],
            if thread { &root } else { msg.event_id() }
        );
        let route = MattermostChoiceRoute::new(team, "https://qahook:9443/choice").unwrap();
        let choices = [
            MattermostChoice {
                id: "blue",
                label: "Blue",
            },
            MattermostChoice {
                id: "red",
                label: "Red",
            },
        ];
        for (action, menu, body) in [
            (
                "choiceblue",
                MattermostChoiceMenu::Buttons(&choices),
                json!({}),
            ),
            (
                "selectchoice",
                MattermostChoiceMenu::StaticList {
                    label: "Pick",
                    choices: &choices,
                },
                json!({"selected_option":"blue"}),
            ),
        ] {
            let mut nonce = [0; 32];
            std::io::Read::read_exact(
                &mut std::fs::File::open("/dev/urandom").unwrap(),
                &mut nonce,
            )
            .unwrap();
            let pending = bot
                .post_choices(&msg, "Choose", &route, menu, nonce, &p)
                .await
                .unwrap();
            let id = pending.post_id();

            call(&format!("posts/{id}/actions/{action}"), body).await;
            let cb = read("hook/choice");
            let selection = pending
                .admit(field(&cb, "content"), field(&cb, "body").as_bytes(), &p)
                .unwrap();
            assert_eq!(selection.choice_id, "blue");
            assert_eq!(selection.thread_id, msg.thread_id());
        }
        let prompt = bot
            .post_reaction_approval(&msg, "test only", &p)
            .await
            .unwrap();
        call("reactions",json!({"user_id":actor,"post_id":prompt.post_id(),"emoji_name":if thread{"x"}else{"white_check_mark"}})).await;
        let MattermostApprovalEvent::Reaction(reaction) =
            tokio::time::timeout(std::time::Duration::from_secs(4), gw.next_event())
                .await
                .unwrap()
                .unwrap()
        else {
            panic!()
        };
        let decision = bot
            .admit_approval_reaction(&prompt, &reaction, &p)
            .await
            .unwrap();
        assert_eq!(
            decision,
            if thread {
                MattermostApprovalDecision::Deny
            } else {
                MattermostApprovalDecision::Approve
            }
        );
        assert!(
            bot.admit_approval_reaction(&prompt, &reaction, &AccessPolicy::default())
                .await
                .is_err()
        );
        root = msg.event_id().into();
    }
}
#[tokio::test]
#[ignore = "requires tests/native/run.py"]
async fn mattermost_slash() {
    let d = read("mattermost");
    let ch = field(&d, "channel");
    let team = field(&d, "team");
    let call = |path: &str, v: Value| {
        post(
            format!("http://127.0.0.1:18065/api/v4/{path}"),
            field(&d, "admin"),
            v,
        )
    };
    let entries = [CommandSpec {
        name: "qaping",
        description: "QA command",
    }];
    let catalog = CommandCatalog::new(&entries).unwrap();
    let cmd = MattermostSlashCommand::new(&catalog, "qaping", team, field(&d, "slash")).unwrap();
    let post = call("posts", json!({"channel_id":ch,"message":"slash thread"})).await;
    for root in ["", field(&post, "id")] {
        let r = rules(Provider::Mattermost, ch, field(&d, "actor"), root);
        call(
            "commands/execute",
            json!({"channel_id":ch,"team_id":team,"command":"/qaping high effort","root_id":root}),
        )
        .await;
        let cb = read("hook/slash");
        let v = cmd
            .admit(
                field(&cb, "authorization"),
                field(&cb, "content"),
                field(&cb, "body").as_bytes(),
                &AccessPolicy::new(&r),
            )
            .unwrap();
        assert_eq!(v.arguments, "high effort");
        assert_eq!(v.thread_id.as_deref().unwrap_or(""), root);
    }
}
