//! Google Chat HTTP interaction events and authenticated Chat REST delivery.
//! The host verifies Google's identity and audience before decoding an event.
use crate::{
    Destination, Error, Message, Provider, Receipt, Reply, Typing, TypingOutcome,
    access::{AccessPolicy, Interaction},
    chat_resource_id, check_text, http,
    native_prompt::{Prompt, Selection, credential},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

pub struct GoogleChat {
    client: reqwest::Client,
    pub(crate) origin: String,
    token: String,
    session: Arc<()>,
}

#[non_exhaustive]
pub enum GoogleChatEvent {
    Message(Message),
    /// Look up the configured numeric command ID and require a Command grant.
    Command {
        id: u32,
        message: Message,
    },
    Selection(Selection),
    Stop(StopRequest),
}

/// An active progress indicator. Discard it on completion or cancellation.
#[must_use]
pub struct Progress {
    session: Arc<()>,
    actor: String,
    stream: String,
}

/// A verified Stop event can only cancel its own actor's matching stream.
pub struct StopRequest {
    session: Arc<()>,
    actor: String,
    stream: String,
}

impl Progress {
    pub fn matches_stop(&self, request: &StopRequest) -> bool {
        Arc::ptr_eq(&self.session, &request.session)
            && self.actor == request.actor
            && self.stream == request.stream
    }
}

fn space(name: &str) -> bool {
    name.strip_prefix("spaces/").is_some_and(chat_resource_id)
}

fn resource<'a>(name: &'a Value, parent: &str, collection: &str) -> Result<&'a str, Error> {
    let name = name.as_str().ok_or(Error::Payload)?;
    let prefix = format!("{parent}/{collection}/");
    let id = name.strip_prefix(&prefix).ok_or(Error::WrongDestination)?;
    if !(1..=512).contains(&id.len()) || !id.split('.').all(chat_resource_id) {
        return Err(Error::Payload);
    }
    Ok(name)
}

fn human(user: &Value) -> Result<&str, Error> {
    if user["type"] != "HUMAN" || user["isAnonymous"] == true {
        return Err(Error::WrongDestination);
    }
    user["name"]
        .as_str()
        .filter(|s| s.strip_prefix("users/").is_some_and(chat_resource_id))
        .ok_or(Error::Payload)
}

fn command_id(value: &Value) -> Result<u32, Error> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|id| (1..=i32::MAX as u32).contains(id))
        .ok_or(Error::Payload)
}

fn slash(message: &Value) -> Result<Option<u32>, Error> {
    let mut found = None;
    let mut add = |value: &Value| -> Result<(), Error> {
        let id = command_id(&value["commandId"])?;
        if found.replace(id).is_some_and(|old| old != id) {
            return Err(Error::Payload);
        }
        Ok(())
    };
    if let Some(s) = message.get("slashCommand") {
        add(s)?
    }
    if let Some(notes) = message.get("annotations") {
        for note in notes.as_array().ok_or(Error::Payload)? {
            if note["type"] == "SLASH_COMMAND" || note.get("slashCommand").is_some() {
                add(&note["slashCommand"])?;
            }
        }
    }
    Ok(found)
}

fn action_key(event: &Value) -> Result<&str, Error> {
    let common = &event["common"];
    let action = &event["action"];
    let mut key = None;
    if !common["invokedFunction"].is_null() || !common["parameters"].is_null() {
        if common["invokedFunction"] != "soulsteadsChoose" {
            return Err(Error::Payload);
        }
        key = Some(
            common["parameters"]["option"]
                .as_str()
                .ok_or(Error::Payload)?,
        );
    }
    if !action.is_null() {
        if action["actionMethodName"] != "soulsteadsChoose" {
            return Err(Error::Payload);
        }
        let [entry] = action["parameters"]
            .as_array()
            .ok_or(Error::Payload)?
            .as_slice()
        else {
            return Err(Error::Payload);
        };
        let value = entry["value"].as_str().ok_or(Error::Payload)?;
        if entry["key"] != "option" || key.is_some_and(|k| k != value) {
            return Err(Error::Payload);
        }
        key = Some(value);
    }
    key.filter(|key| chat_resource_id(key))
        .ok_or(Error::Payload)
}

impl GoogleChat {
    /// Use a host-managed app access token. Keep one instance per installation.
    pub fn connect(access_token: &str) -> Result<Self, Error> {
        credential(access_token)?;
        Ok(Self {
            client: http::client(Duration::from_secs(15))?,
            origin: "https://chat.googleapis.com/v1".into(),
            token: access_token.into(),
            session: Arc::new(()),
        })
    }

    /// Replace only credentials for this same app after refreshing them.
    ///
    /// The host must verify the replacement belongs to this installation.
    /// The SDK checks token syntax only. Connect a new instance for a different account.
    pub fn refresh_access_token(&mut self, token: &str) -> Result<(), Error> {
        credential(token)?;
        self.token = token.into();
        Ok(())
    }

    /// Accept only authenticated Google Chat interaction events for this app.
    /// Workspace add-on event envelopes use a different schema.
    pub fn verified_event(&self, event: &Value) -> Result<Option<GoogleChatEvent>, Error> {
        let kind = event["type"].as_str().ok_or(Error::Payload)?;
        if !matches!(
            kind,
            "MESSAGE" | "APP_COMMAND" | "CARD_CLICKED" | "SYSTEM_COMMAND"
        ) {
            return Ok(None);
        }

        let chat = event["space"]["name"]
            .as_str()
            .filter(|s| space(s))
            .ok_or(Error::Payload)?;
        if kind == "SYSTEM_COMMAND" {
            let Some(cancel) = event["systemCommandMetadata"].get("cancelStream") else {
                return Ok(None);
            };
            let stream = resource(&cancel["streamMessage"], chat, "streamMessages")?;
            // Stop callbacks can omit the user type. Only the original
            // verified human sender can match the resulting StopRequest.
            let actor =
                if event["user"].get("type").is_none() && event["user"]["isAnonymous"] != true {
                    event["user"]["name"]
                        .as_str()
                        .filter(|s| s.strip_prefix("users/").is_some_and(chat_resource_id))
                        .ok_or(Error::Payload)?
                } else {
                    human(&event["user"])?
                };
            return Ok(Some(GoogleChatEvent::Stop(StopRequest {
                session: self.session.clone(),
                actor: actor.into(),
                stream: stream.into(),
            })));
        }
        let actor = human(&event["user"])?;
        let msg = &event["message"];
        if !msg["space"]["name"].is_null() && msg["space"]["name"] != chat {
            return Err(Error::WrongDestination);
        }
        let event_thread = event
            .get("thread")
            .map(|v| resource(&v["name"], chat, "threads"))
            .transpose()?;
        let thread = match msg.get("threadReply") {
            Some(Value::Bool(true)) => {
                Some(resource(&msg["thread"]["name"], chat, "threads")?.to_owned())
            }
            None if kind == "APP_COMMAND" => event_thread.map(str::to_owned),
            Some(Value::Bool(false)) | None => None,
            _ => return Err(Error::Payload),
        };
        if !msg["thread"]["name"].is_null() {
            let name = resource(&msg["thread"]["name"], chat, "threads")?;
            if event_thread.is_some_and(|other| other != name) {
                return Err(Error::WrongDestination);
            }
        }
        if kind == "CARD_CLICKED" {
            let target = resource(&msg["name"], chat, "messages")?;
            return Ok(Some(GoogleChatEvent::Selection(Selection {
                session: self.session.clone(),
                actor: actor.into(),
                chat: chat.into(),
                target: Some(target.into()),
                thread,
                key: action_key(event)?.into(),
                reaction: None,
            })));
        }
        let (id, text, command, version) = if kind == "APP_COMMAND" {
            let meta = &event["appCommandMetadata"];
            if meta["appCommandType"] != "QUICK_COMMAND" {
                return Ok(None);
            }
            let id = command_id(&meta["appCommandId"])?;
            let time = event["eventTime"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 64)
                .ok_or(Error::Payload)?;
            if !msg.is_null() {
                return Err(Error::Payload);
            }
            (
                format!("quick:{chat}:{actor}:{id}:{time}"),
                "",
                Some(id),
                None,
            )
        } else {
            if human(&msg["sender"])? != actor {
                return Err(Error::WrongDestination);
            }
            let id = resource(&msg["name"], chat, "messages")?;
            let command = slash(msg)?;
            let text = msg["argumentText"]
                .as_str()
                .or_else(|| msg["text"].as_str())
                .unwrap_or("")
                .trim();
            if command.is_none() && text.is_empty() {
                return Ok(None);
            }
            let version = msg
                .get("lastUpdateTime")
                .unwrap_or(&msg["createTime"])
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 64)
                .ok_or(Error::Payload)?;
            (id.into(), text, command, Some(version.into()))
        };
        let message = Message {
            provider: Provider::GoogleChat,
            event_id: id,
            sender_id: actor.into(),
            conversation_id: chat.into(),
            thread_id: thread,
            text: text.into(),
            destination: Box::new(Destination::GoogleChat {
                session: self.session.clone(),
                version,
                private: command.is_some() || !msg["privateMessageViewer"].is_null(),
            }),
        };
        Ok(Some(match command {
            Some(id) => GoogleChatEvent::Command { id, message },
            None => GoogleChatEvent::Message(message),
        }))
    }

    /// Accept single or batched Workspace Events deliveries. Collapse identical
    /// votes and discard conflicting decisions from the same actor on one card.
    pub fn verified_reactions(&self, kind: &str, data: &Value) -> Result<Vec<Selection>, Error> {
        use std::collections::BTreeMap;
        let rows = match kind {
            "google.workspace.chat.reaction.v1.created" => std::slice::from_ref(data),
            "google.workspace.chat.reaction.v1.batchCreated" => data["reactions"]
                .as_array()
                .filter(|rows| rows.len() <= 1000)
                .ok_or(Error::Payload)?
                .as_slice(),
            _ => return Ok(vec![]),
        };
        let mut votes = BTreeMap::new();
        for row in rows {
            if row["reaction"]["user"]["type"] == "BOT" {
                continue;
            }
            let Some(selection) = self.reaction(row)? else {
                continue;
            };
            let identity = (selection.actor.clone(), selection.target.clone());
            votes
                .entry(identity)
                .and_modify(|old: &mut Option<Selection>| {
                    if old
                        .as_ref()
                        .is_some_and(|s| s.reaction != selection.reaction)
                    {
                        *old = None
                    }
                })
                .or_insert(Some(selection));
        }
        Ok(votes.into_values().flatten().collect())
    }

    fn reaction(&self, data: &Value) -> Result<Option<Selection>, Error> {
        let r = &data["reaction"];
        let Some(approve) = r["emoji"]["unicode"]
            .as_str()
            .and_then(crate::chat_choice::approval_reaction)
        else {
            return Ok(None);
        };
        let name = r["name"].as_str().ok_or(Error::Payload)?;
        let (target, _) = name.rsplit_once("/reactions/").ok_or(Error::Payload)?;
        let (chat, _) = target.split_once("/messages/").ok_or(Error::Payload)?;
        if !space(chat) {
            return Err(Error::Payload);
        }
        resource(&r["name"], target, "reactions")?;
        resource(&json!(target), chat, "messages")?;
        Ok(Some(Selection {
            session: self.session.clone(),
            actor: human(&r["user"])?.into(),
            chat: chat.into(),
            target: Some(target.into()),
            thread: None,
            key: String::new(),
            reaction: Some(approve),
        }))
    }

    #[allow(unreachable_patterns)]
    fn route<'a>(&self, to: &'a Message) -> Result<(bool, Option<&'a str>), Error> {
        match to.destination.as_ref() {
            Destination::GoogleChat {
                session,
                private,
                version,
            } if Arc::ptr_eq(session, &self.session) => Ok((*private, version.as_deref())),
            _ => Err(Error::WrongDestination),
        }
    }

    async fn post(&self, to: &Message, mut body: Value) -> Result<Receipt, Error> {
        let (private, version) = self.route(to)?;
        let chat = to.conversation_id();
        let mut request = self
            .client
            .post(format!("{}/{chat}/messages", self.origin))
            .bearer_auth(&self.token);
        if private {
            body["privateMessageViewer"] = json!({"name":to.sender_id()});
        } else if let Some(time) = version {
            body["quotedMessageMetadata"] = json!({"name":to.event_id(),"lastUpdateTime":time});
        }
        if let Some(thread) = to.thread_id() {
            body["thread"] = json!({"name":thread});
            request = request.query(&[("messageReplyOption", "REPLY_MESSAGE_OR_FAIL")]);
        }
        if serde_json::to_vec(&body).map_err(|_| Error::Payload)?.len() > 32_000 {
            return Err(Error::TextLimit);
        }
        let result = http::body_json(request.json(&body)).await?;
        // After a POST, missing or inconsistent receipt data is ambiguous.
        // WrongDestination is reserved for a preflight refusal (NotSent).
        let name = resource(&result["name"], chat, "messages").map_err(|_| Error::Payload)?;
        if (private && result["privateMessageViewer"]["name"] != to.sender_id())
            || name == to.event_id()
            || to
                .thread_id()
                .is_some_and(|t| result["thread"]["name"] != t)
        {
            return Err(Error::Payload);
        }
        Ok(Receipt {
            message_id: name.into(),
        })
    }

    /// Show native streaming progress in a supported space. Google requires
    /// an explicit stream lifecycle, so this is separate from ephemeral typing.
    pub async fn start_progress(&self, to: &Message, label: &str) -> Result<Progress, Error> {
        if self.route(to)?.0 {
            return Err(Error::Unsupported);
        }
        check_text(label, 250)?;
        let chat = to.conversation_id();
        let response = http::body_json(
            self.client
                .post(format!("{}/{chat}/streamMessages", self.origin))
                .bearer_auth(&self.token)
                .json(&json!({"referencedMessage":to.event_id(),"progressText":label})),
        )
        .await?;
        let name = resource(&response["name"], chat, "streamMessages")?;
        Ok(Progress {
            session: self.session.clone(),
            actor: to.sender_id().into(),
            stream: name.into(),
        })
    }

    /// Remove only this app's still-active progress stream, without committing a message.
    pub async fn discard_progress(&self, progress: &Progress) -> Result<(), Error> {
        if !Arc::ptr_eq(&self.session, &progress.session) {
            return Err(Error::WrongDestination);
        }
        http::checked(
            self.client
                .delete(format!("{}/{}", self.origin, progress.stream))
                .bearer_auth(&self.token),
        )
        .await?;
        Ok(())
    }

    /// React on the exact source message. Never react publicly to a command.
    pub async fn react(&self, to: &Message, emoji: &str) -> Result<Receipt, Error> {
        if self.route(to)?.0 {
            return Err(Error::Unsupported);
        }
        if emoji.is_empty()
            || emoji.len() > 64
            || emoji.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(Error::Configuration);
        }
        let response = http::body_json(
            self.client
                .post(format!("{}/{}/reactions", self.origin, to.event_id()))
                .bearer_auth(&self.token)
                .json(&json!({"emoji":{"unicode":emoji}})),
        )
        .await?;
        Ok(Receipt {
            message_id: resource(&response["name"], to.event_id(), "reactions")?.into(),
        })
    }

    pub async fn choices(
        &self,
        to: &Message,
        question: &str,
        labels: &[&str],
        policy: &AccessPolicy<'_>,
    ) -> Result<Prompt, Error> {
        self.card(to, question, labels, Interaction::Command, policy)
            .await
    }
    pub async fn approval(
        &self,
        to: &Message,
        question: &str,
        policy: &AccessPolicy<'_>,
    ) -> Result<Prompt, Error> {
        self.card(
            to,
            question,
            &["Approve", "Deny"],
            Interaction::Approval,
            policy,
        )
        .await
    }
    async fn card(
        &self,
        to: &Message,
        question: &str,
        labels: &[&str],
        intent: Interaction,
        policy: &AccessPolicy<'_>,
    ) -> Result<Prompt, Error> {
        self.route(to)?;
        check_text(question, 2000)?;
        let mut prompt = Prompt::new(&self.session, to, labels, intent, policy)?;
        let buttons: Vec<_> = labels
            .iter()
            .zip(&prompt.keys)
            .map(|(label, key)| {
                json!({
                    "text": label,
                    "onClick": {"action": {
                        "function":"soulsteadsChoose",
                        "parameters":[{"key":"option","value":key}]
                    }}
                })
            })
            .collect();
        let mut question = question
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        if intent == Interaction::Approval {
            question.push_str("<br>Use the buttons below. When reaction events are connected, ✅ approves and ❌ denies.");
        }
        let body = json!({"cardsV2":[{"cardId":"soulsteads","card":{"sections":[{"widgets":[
            {"textParagraph":{"text":question}},{"buttonList":{"buttons":buttons}}
        ]}]}}]});
        prompt.target = Some(self.post(to, body).await?.message_id);
        Ok(prompt)
    }
}

impl Reply for GoogleChat {
    async fn reply(&self, to: &Message, text: &str) -> Result<Receipt, Error> {
        check_text(text, 4000)?;
        // Keep ordinary comparisons and code intact. Prevent agent output from
        // creating an active all-users or individual mention.
        let literal = text.replace("<users/", "＜users/");
        self.post(to, json!({"text":literal})).await
    }
}
impl Typing for GoogleChat {
    async fn typing(&self, _: &Message) -> Result<TypingOutcome, Error> {
        Ok(TypingOutcome::Unsupported)
    }
}
