//! Microsoft Teams activities from a host-authenticated Agents SDK turn.
//! Never pass an unverified HTTP request to this adapter.
use crate::{
    Destination, Error, Message, Provider, Receipt, Reply, Typing, TypingOutcome,
    access::{AccessPolicy, Interaction},
    check_text,
    commands::CommandCatalog,
};
use serde_json::{Value, json};
use std::{future::Future, sync::Arc};

/// Implement with the host's authenticated reply-to-activity API. Use the
/// verified installation's service endpoint, never a URL from raw JSON.
pub trait TeamsTransport: Send + Sync {
    fn reply_to_activity(
        &self,
        conversation: &str,
        activity_id: &str,
        body: Value,
    ) -> impl Future<Output = Result<Receipt, Error>> + Send;
}

pub struct Teams<T> {
    tenant: String,
    bot: String,
    session: Arc<()>,
    transport: T,
}

pub enum TeamsEvent {
    Message(Message),
    Submit(TeamsSubmit),
    Reaction(TeamsReaction),
}

pub struct TeamsSubmit {
    origin: Message,
    nonce: String,
    index: usize,
    target: String,
}

pub struct TeamsReaction {
    origin: Message,
    target: String,
    kind: String,
    added: bool,
}

impl TeamsReaction {
    pub fn origin(&self) -> &Message {
        &self.origin
    }
    pub fn target(&self) -> &str {
        &self.target
    }
    pub fn kind(&self) -> &str {
        &self.kind
    }
    pub fn added(&self) -> bool {
        self.added
    }
}

impl TeamsSubmit {
    pub fn origin(&self) -> &Message {
        &self.origin
    }
    pub fn target(&self) -> &str {
        &self.target
    }
}

/// Retain server-side until expiry. Atomically consume the host's pending
/// action once, including across duplicate or competing deliveries.
pub struct TeamsPrompt {
    origin: Message,
    receipt: Receipt,
    nonce: String,
    intent: Interaction,
    count: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TeamsDecision {
    Choice(usize),
    Approve,
    Deny,
}

impl TeamsPrompt {
    pub fn message_id(&self) -> &str {
        &self.receipt.message_id
    }

    /// Match the current installation, original actor, physical conversation
    /// and card. Re-check the host's grant immediately before claiming.
    pub fn admit(&self, event: &TeamsEvent, policy: &AccessPolicy<'_>) -> Option<TeamsDecision> {
        let (actor, index) = match event {
            TeamsEvent::Submit(s)
                if s.nonce == self.nonce
                    && s.index < self.count
                    && s.target == self.message_id() =>
            {
                (&s.origin, s.index)
            }
            TeamsEvent::Reaction(r)
                if self.intent == Interaction::Approval
                    && r.added
                    && r.kind == "like"
                    && r.target == self.message_id() =>
            {
                (&r.origin, 0)
            }
            _ => return None,
        };
        if self.origin.sender_id() != actor.sender_id()
            || self.origin.conversation_id() != actor.conversation_id()
            // A card posted from the channel root is itself a reply. Bind
            // its callback to that root, then authorize the original scope.
            || !(self.origin.context() == actor.context()
                || (self.origin.thread_id().is_none()
                    && actor.thread_id().is_some()))
            || !policy.allows(&self.origin, self.intent)
        {
            return None;
        }
        #[allow(unreachable_patterns)]
        match (self.origin.destination.as_ref(), actor.destination.as_ref()) {
            (
                Destination::Teams {
                    session: a,
                    conversation: x,
                },
                Destination::Teams {
                    session: b,
                    conversation: y,
                },
            ) if Arc::ptr_eq(a, b) && x == y => {}
            _ => return None,
        }
        Some(match self.intent {
            Interaction::Approval if index == 0 => TeamsDecision::Approve,
            Interaction::Approval => TeamsDecision::Deny,
            _ => TeamsDecision::Choice(index),
        })
    }
}

fn valid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 1024 && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}
fn id(v: &Value) -> Result<&str, Error> {
    v.as_str().filter(|s| valid(s)).ok_or(Error::Payload)
}

/// Value for one bots[].commandLists entry in the Teams app manifest.
/// Install the updated manifest in the scopes enabled for this bot.
pub fn command_list(catalog: &CommandCatalog<'_>, scope: &str) -> Result<Value, Error> {
    if !matches!(scope, "personal" | "team" | "groupChat")
        || !(1..=10).contains(&catalog.entries().len())
    {
        return Err(Error::Configuration);
    }
    let commands: Vec<_> = catalog
        .entries()
        .iter()
        .map(|c| json!({"title":format!("/{}",c.name),"description":c.description}))
        .collect();
    Ok(json!({"scopes":[scope],"commands":commands}))
}

impl<T: TeamsTransport> Teams<T> {
    /// Bind an already authenticated host transport to a single tenant and
    /// bot recipient ID. Retain one instance for the lifetime of the connection.
    pub fn connect(tenant: &str, bot: &str, transport: T) -> Result<Self, Error> {
        if !valid(tenant) || !valid(bot) {
            return Err(Error::Configuration);
        }
        Ok(Self {
            tenant: tenant.into(),
            bot: bot.into(),
            session: Arc::new(()),
            transport,
        })
    }

    /// The SDK host must verify the Bot Framework token, audience, channel
    /// and service URL before calling this method. No network requests here.
    pub fn verified_activity(&self, a: &Value) -> Result<Option<TeamsEvent>, Error> {
        self.decode_activity(a, false)
    }

    /// Only for an authenticated channel post independently verified as a
    /// new root by the host when the SDK uses a different activity ID.
    /// Never infer this from a missing parent alone.
    pub fn verified_channel_post(&self, a: &Value) -> Result<Option<TeamsEvent>, Error> {
        if a["type"] != "message"
            || a["conversation"]["conversationType"] != "channel"
            || !a["replyToId"].is_null()
            || !a["value"].is_null()
        {
            return Err(Error::WrongDestination);
        }
        self.decode_activity(a, true)
    }

    fn decode_activity(
        &self,
        a: &Value,
        confirmed_post: bool,
    ) -> Result<Option<TeamsEvent>, Error> {
        let kind = a["type"].as_str().ok_or(Error::Payload)?;
        if !matches!(kind, "message" | "messageReaction") {
            return Ok(None);
        }
        let conv = &a["conversation"];
        let data = &a["channelData"];
        if a["channelId"] != "msteams"
            || a["recipient"]["id"] != self.bot
            || (data["tenant"]["id"].is_null() && conv["tenantId"].is_null())
            || [&data["tenant"]["id"], &conv["tenantId"]]
                .iter()
                .any(|v| !v.is_null() && **v != self.tenant)
        {
            return Err(Error::WrongDestination);
        }
        if data["isTargeted"] == true
            || !data["onBehalfOf"].is_null()
            || !data["targetedMessage"].is_null()
            || !data["targetedMessageInfo"].is_null()
            || !a["deliveryMode"].is_null()
                && a["deliveryMode"] != "normal"
                && a["deliveryMode"] != "default"
        {
            return Ok(None);
        }
        let conversation = id(&conv["id"])?;
        let (channel, thread) = match conv["conversationType"].as_str() {
            Some("personal" | "groupChat") if data["channel"].is_null() => (conversation, None),
            Some("channel") => {
                let channel = id(&data["channel"]["id"])?;
                // A channel ID alone cannot identify a post. Teams encodes
                // the root activity separately from the physical channel.
                let root = conversation
                    .strip_prefix(channel)
                    .and_then(|suffix| suffix.strip_prefix(";messageid="))
                    .filter(|root| valid(root) && !root.contains(';'))
                    .ok_or(Error::WrongDestination)?;
                let activity = id(&a["id"])?;
                let thread = if kind == "messageReaction" || !a["value"].is_null() {
                    // For a card action or reaction, replyToId identifies
                    // the card, not the root. The pending prompt checks both.
                    Some(root.into())
                } else if (confirmed_post || activity == root) && a["replyToId"].is_null() {
                    None
                } else if activity != root && a["replyToId"] == root {
                    Some(root.into())
                } else {
                    return Err(Error::WrongDestination);
                };
                (channel, thread)
            }
            _ => return Ok(None),
        };
        let sender = id(&a["from"]["id"])?;
        if sender == self.bot || a["from"]["role"] == "bot" {
            return Ok(None);
        }
        let mut origin = Message {
            provider: Provider::Teams,
            event_id: id(&a["id"])?.into(),
            sender_id: sender.into(),
            conversation_id: channel.into(),
            thread_id: thread,
            text: String::new(),
            destination: Box::new(Destination::Teams {
                session: self.session.clone(),
                conversation: conversation.into(),
            }),
        };
        if kind == "messageReaction" {
            if !a["value"].is_null() || !a["text"].is_null() {
                return Ok(None);
            }
            let mut change = None;
            for (key, added) in [("reactionsAdded", true), ("reactionsRemoved", false)] {
                if a[key].is_null() {
                    continue;
                }
                for reaction in a[key].as_array().ok_or(Error::Payload)? {
                    if change.is_some() {
                        return Ok(None);
                    }
                    change = Some((id(&reaction["type"])?.to_owned(), added));
                }
            }
            let Some((kind, added)) = change else {
                return Ok(None);
            };
            return Ok(Some(TeamsEvent::Reaction(TeamsReaction {
                origin,
                target: id(&a["replyToId"])?.into(),
                kind,
                added,
            })));
        }
        if !a["reactionsAdded"].is_null() || !a["reactionsRemoved"].is_null() {
            return Ok(None);
        }
        if !a["value"].is_null() {
            let v = &a["value"];
            if v["soulsteads"].is_null() {
                return Ok(None);
            }
            let target = id(&a["replyToId"])?.into();
            let index = v["choice"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or(Error::Payload)?;
            return Ok(Some(TeamsEvent::Submit(TeamsSubmit {
                origin,
                nonce: id(&v["soulsteads"])?.into(),
                index,
                target,
            })));
        }
        let Some(text) = a["text"].as_str() else {
            return Ok(None);
        };
        if !a["attachments"].is_null()
            && !a["attachments"].as_array().is_some_and(|items| {
                items
                    .iter()
                    .all(|item| item["contentType"] == "text/html" && item["contentUrl"].is_null())
            })
        {
            return Ok(None);
        }
        // Only remove a Teams mention when its entity identifies this bot.
        let text = a["entities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["type"] == "mention" && e["mentioned"]["id"] == self.bot)
            .filter_map(|e| e["text"].as_str())
            .filter(|m| {
                m.len() > 9
                    && m.starts_with("<at>")
                    && m.ends_with("</at>")
                    && !m[4..m.len() - 5].contains(['<', '>'])
            })
            .find_map(|mention| text.strip_prefix(mention))
            .map_or(text, str::trim_start);
        if text.trim().is_empty() {
            return Ok(None);
        }
        check_text(text, 16384)?;
        origin.text = text.into();
        Ok(Some(TeamsEvent::Message(origin)))
    }

    async fn send(&self, to: &Message, mut body: Value) -> Result<Receipt, Error> {
        #[allow(unreachable_patterns)]
        let conversation = match to.destination.as_ref() {
            Destination::Teams {
                session,
                conversation,
            } if Arc::ptr_eq(session, &self.session) => conversation,
            _ => return Err(Error::WrongDestination),
        };
        body["type"] = json!("message");
        body["replyToId"] = json!(to.event_id());
        body["conversation"] = json!({"id":conversation});
        body["from"] = json!({"id":self.bot});
        body["recipient"] = json!({"id":to.sender_id()});
        let receipt = self
            .transport
            .reply_to_activity(conversation, to.event_id(), body)
            .await?;
        if !valid(&receipt.message_id) {
            return Err(Error::Payload);
        }
        Ok(receipt)
    }

    pub async fn choices(
        &self,
        to: &Message,
        question: &str,
        labels: &[&str],
        policy: &AccessPolicy<'_>,
    ) -> Result<TeamsPrompt, Error> {
        self.card(to, question, labels, Interaction::Command, policy)
            .await
    }
    pub async fn approval(
        &self,
        to: &Message,
        question: &str,
        policy: &AccessPolicy<'_>,
    ) -> Result<TeamsPrompt, Error> {
        check_text(question, 2000)?;
        self.card(
            to,
            &format!("{question}\n\nChoose Approve or Deny, or like this message to approve."),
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
    ) -> Result<TeamsPrompt, Error> {
        if !policy.allows(to, intent) {
            return Err(Error::WrongDestination);
        }
        check_text(question, 2000)?;
        if !(1..=5).contains(&labels.len()) {
            return Err(Error::Configuration);
        }
        let nonce = uuid::Uuid::new_v4().to_string();
        let mut actions = Vec::new();
        for (i, label) in labels.iter().enumerate() {
            check_text(label, 64)?;
            if labels[..i].contains(label) {
                return Err(Error::Configuration);
            }
            actions.push(json!({"type":"Action.Submit","title":label,"data":{"soulsteads":nonce,"choice":i}}));
        }
        let body = json!({"attachments":[{"contentType":"application/vnd.microsoft.card.adaptive","content":{
            "type":"AdaptiveCard","version":"1.4","body":[{"type":"TextBlock","text":question,"wrap":true}],"actions":actions
        }}]});
        let receipt = self.send(to, body).await?;
        Ok(TeamsPrompt {
            origin: to.clone(),
            receipt,
            nonce,
            intent,
            count: labels.len(),
        })
    }
}

impl<T: TeamsTransport> Reply for Teams<T> {
    async fn reply(&self, to: &Message, text: &str) -> Result<Receipt, Error> {
        check_text(text, 4000)?;
        self.send(to, json!({"textFormat":"plain","text":text}))
            .await
    }
}
impl<T: TeamsTransport> Typing for Teams<T> {
    async fn typing(&self, _: &Message) -> Result<TypingOutcome, Error> {
        Ok(TypingOutcome::Unsupported)
    }
}
