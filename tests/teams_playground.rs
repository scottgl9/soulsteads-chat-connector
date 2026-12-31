//! Synthetic local activities only. Never expose this unauthenticated fixture.
#![cfg(all(feature = "teams", feature = "bot-http"))]

use axum::{Json, Router, extract::State, routing::post};
use serde_json::Value;
use soulsteads_chat_connector::{
    Error, Provider, Receipt, Reply, access::*, commands::*, teams::*,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Mutex, mpsc};

struct Playground;

impl TeamsTransport for Playground {
    async fn reply_to_activity(
        &self,
        conversation: &str,
        id: &str,
        body: Value,
    ) -> Result<Receipt, Error> {
        assert_eq!(body["replyToId"], id);
        let mut url =
            reqwest::Url::parse("http://127.0.0.1:56151/_connector/v3/conversations/").unwrap();
        url.path_segments_mut()
            .unwrap()
            .pop_if_empty()
            .extend([conversation, "activities", id]);
        let data = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
            .post(url)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        Ok(Receipt {
            message_id: data["id"].as_str().unwrap().into(),
        })
    }
}

struct App {
    bot: Teams<Playground>,
    pending: Mutex<Vec<TeamsPrompt>>,
    decisions: mpsc::Sender<TeamsDecision>,
}

const COMMAND: [CommandSpec; 1] = [CommandSpec {
    name: "qaping",
    description: "Test command",
}];

async fn receive(State(app): State<Arc<App>>, Json(activity): Json<Value>) {
    let bot = &app.bot;
    // This synthetic scenario sends exactly one new channel post. The
    // playground assigns separate activity and post IDs for that turn.
    let event = if activity["type"] == "message"
        && activity["conversation"]["conversationType"] == "channel"
    {
        bot.verified_channel_post(&activity)
    } else {
        bot.verified_activity(&activity)
    };
    let Some(event) = event.unwrap() else {
        return;
    };
    let chat = activity["conversation"]["id"].as_str().unwrap();

    let kind = activity["conversation"]["conversationType"]
        .as_str()
        .unwrap();
    let rules = [Interaction::Command, Interaction::Approval].map(|interaction| AccessRule {
        interaction,
        provider: Provider::Teams,
        conversation: if kind == "channel" { "team-id" } else { chat },
        sender: SenderScope::Exact("user-id-0"),
        // The driver starts a new channel post, never a threaded reply.
        context: ContextScope::Main,
    });
    let policy = AccessPolicy::new(&rules);
    let mut pending = app.pending.lock().await;
    if let TeamsEvent::Message(message) = &event {
        let catalog = CommandCatalog::new(&COMMAND).unwrap();
        assert_eq!(
            catalog
                .admit_text(message, &policy, None)
                .unwrap()
                .arguments,
            "high"
        );
        bot.reply(message, &format!("pong {kind}")).await.unwrap();
        if kind != "personal" {
            return;
        }
        pending.push(
            bot.choices(message, "Select colour", &["Blue", "Red"], &policy)
                .await
                .unwrap(),
        );
        pending.push(
            bot.approval(message, "Approve sample?", &policy)
                .await
                .unwrap(),
        );
    } else {
        for prompt in pending.iter() {
            assert_eq!(prompt.admit(&event, &AccessPolicy::default()), None);
            if let Some(decision) = prompt.admit(&event, &policy) {
                app.decisions.send(decision).await.unwrap();
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires Microsoft 365 Agents Playground on loopback and the test driver"]
async fn personal_chat_cards() {
    let (decisions, mut results) = mpsc::channel(4);
    let app = Arc::new(App {
        bot: Teams::connect(
            "00000000-0000-0000-0000-0000000000001",
            "00000000-0000-0000-0000-00000000000011",
            Playground,
        )
        .unwrap(),
        pending: Mutex::new(vec![]),
        decisions,
    });
    let router = Router::new()
        .route("/api/messages", post(receive).head(|| async {}))
        .with_state(app);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:13979")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        tokio::select! {
            _ = axum::serve(listener,router).into_future() => panic!("fixture stopped"),
            _ = async {
                let values = [results.recv().await.unwrap(), results.recv().await.unwrap()];
                assert!(values.contains(&TeamsDecision::Choice(0)));
                assert!(values.contains(&TeamsDecision::Deny));
            } => {}
        }
    })
    .await
    .expect("missing card submissions");
}
