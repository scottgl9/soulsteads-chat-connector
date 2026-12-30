use crate::{Provider, Reply, access::*, commands::*, discord::*, test_support::live::*};
use serde_json::json;
#[tokio::test]
#[ignore = "requires tests/native/run.py"]
async fn sim_discord() {
    let mut bot = Discord::new("sim.bot", "100").unwrap();
    bot.api = "http://127.0.0.1:14044".into();
    let call = |v| post("http://127.0.0.1:14044/act".into(), "test", v);
    let id = bot
        .register_guild_command("900", &CommandCatalog::new(&COMMANDS).unwrap(), "qaping")
        .await
        .unwrap();
    let mut gw = bot
        .connect_controls_to(
            "ws://127.0.0.1:14044/gateway",
            Scope::DirectAndGuildMessages,
            Some("900"),
            Some("900"),
        )
        .await
        .unwrap();
    let GatewayEvent::Message(mut msg) = gw.next_event().await.unwrap() else {
        panic!()
    };
    bot.resolve_context(&mut msg).await.unwrap();
    bot.reply(&msg, "pong").await.unwrap();
    let rules = rules(Provider::Discord, "300", "200", "");
    let p = AccessPolicy::new(&rules);

    call(json!({"command":true})).await;
    let GatewayEvent::ApplicationCommand(cmd) = gw.next_event().await.unwrap() else {
        panic!()
    };
    assert_eq!(cmd.command_id(), id);
    assert_eq!(cmd.name(), "qaping");
    bot.acknowledge_guild_command(cmd, "ok").await.unwrap();
    for style in [DiscordChoiceStyle::Buttons, DiscordChoiceStyle::Select] {
        let menu = bot
            .post_choice_menu(
                &msg,
                "pick",
                DiscordMenuSpec {
                    id: "qa",
                    intent: ChoiceIntent::Command,
                    style,
                    choices: &[DiscordChoice {
                        id: "blue",
                        label: "Blue",
                    }],
                },
                &p,
            )
            .await
            .unwrap();
        call(json!({"click":menu.message_id()})).await;
        let GatewayEvent::ComponentInteraction(e) = gw.next_event().await.unwrap() else {
            panic!()
        };
        assert_eq!(menu.authorized_choice(&e, &p), Some("blue"));
        assert_eq!(menu.authorized_choice(&e, &AccessPolicy::default()), None);
        bot.acknowledge_choice(&menu, e, "ok", &p).await.unwrap();
    }
    let a = bot
        .post_reaction_approval(&msg, "test only", &p)
        .await
        .unwrap();
    let result = call(json!({"react":a.post_id()})).await;
    assert_eq!(result["pending"], 0);
    let GatewayEvent::ApprovalReaction(e) = gw.next_event().await.unwrap() else {
        panic!()
    };
    assert!(a.admit(&e, &AccessPolicy::default()).is_err());
    assert_eq!(a.admit(&e, &p).unwrap(), DiscordApprovalDecision::Approve);
}
