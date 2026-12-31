//! One ordered stream for the signed Business Cloud webhook.
use super::*;
use crate::{access::AccessPolicy, commands::CommandCatalog};
use std::collections::HashMap;

/// A configured Cloud API phone. The host owns webhook installation and grants.
#[must_use = "use the connection to receive the combined native stream"]
pub struct ConnectedWhatsApp<'a>(&'a WhatsApp);

pub enum WhatsAppPrompt<'a> {
    Buttons(&'a WhatsAppQuickReplyMenu),
    List(&'a WhatsAppListMenu),
    Approval(&'a WhatsAppApprovalMenu),
}

#[non_exhaustive]
pub enum WhatsAppEvent {
    Message {
        message: Message,
        quoted_message_id: Option<String>,
    },
    Button {
        prompt_id: String,
        selection: WhatsAppQuickReplySelection,
    },
    List {
        prompt_id: String,
        selection: WhatsAppListSelection,
    },
    /// Untrusted observation. An empty emoji represents removal.
    Reaction {
        event_id: String,
        sender_id: String,
        target_id: String,
        emoji: String,
    },
    Approval(WhatsAppApprovalSelection),
}

impl WhatsApp {
    /// Merge configured slash suggestions without replacing unrelated commands.
    /// An empty catalog enables the native webhook without management calls.
    pub async fn connect(
        &self,
        catalog: &CommandCatalog<'_>,
    ) -> Result<ConnectedWhatsApp<'_>, Error> {
        if catalog.entries().len() > 30 {
            return Err(Error::Configuration);
        }
        if !catalog.entries().is_empty() {
            let current = self.read_commands().await?;
            let mut commands = current.clone();
            for spec in catalog.entries() {
                let entry =
                    json!({"command_name":spec.name,"command_description":spec.description});
                if let Some(old) = commands.iter_mut().find(|c| c["command_name"] == spec.name) {
                    *old = entry;
                } else {
                    commands.push(entry);
                }
            }
            if commands.len() > 30 {
                return Err(Error::Configuration);
            }
            if commands != current {
                let response = http::body_json(
                    self.client
                        .post(format!(
                            "{}/{}/conversational_automation",
                            self.origin, self.phone
                        ))
                        .header(AUTHORIZATION, self.authorization.clone())
                        .json(&json!({"commands":commands})),
                )
                .await?;
                if response["success"] != true || self.read_commands().await? != commands {
                    return Err(Error::ProviderRejected);
                }
            }
        }
        Ok(ConnectedWhatsApp(self))
    }

    async fn read_commands(&self) -> Result<Vec<Value>, Error> {
        let data = http::body_json(
            self.client
                .get(format!("{}/{}", self.origin, self.phone))
                .query(&[("fields", "conversational_automation")])
                .header(AUTHORIZATION, self.authorization.clone()),
        )
        .await?;
        if data["id"] != self.phone {
            return Err(Error::WrongDestination);
        }
        let config = data["conversational_automation"]
            .as_object()
            .ok_or(Error::Payload)?;
        let Some(value) = config.get("commands") else {
            return Ok(vec![]);
        };
        let commands = value.as_array().ok_or(Error::Payload)?;
        let mut names = HashSet::new();
        for command in commands {
            let name = command["command_name"].as_str().ok_or(Error::Payload)?;
            if name.is_empty()
                || !names.insert(name)
                || command["command_description"]
                    .as_str()
                    .is_none_or(str::is_empty)
            {
                return Err(Error::Payload);
            }
        }
        Ok(commands.clone())
    }

    /// React to the exact incoming message. Pass an empty emoji to remove the reaction.
    pub async fn react(&self, to: &Message, emoji: &str) -> Result<Receipt, Error> {
        let (contact, message, _) = self.route(to)?;
        if emoji.len() > 64 || emoji.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(Error::Configuration);
        }
        self.send_message(
            contact,
            json!({"messaging_product":"whatsapp","recipient_type":"individual",
            "type":"reaction","reaction":{"message_id":message,"emoji":emoji}}),
        )
        .await
    }
}

impl ConnectedWhatsApp<'_> {
    /// Verify once. Match only live handles and return events in delivery order.
    /// Recheck current policy and atomically claim a pending action before use.
    pub fn events(
        &self,
        header: &str,
        body: &[u8],
        prompts: &[WhatsAppPrompt<'_>],
        policy: &AccessPolicy<'_>,
    ) -> Result<Vec<WhatsAppEvent>, Error> {
        if prompts.len() > 64 {
            return Err(Error::Configuration);
        }
        let bot = self.0;
        let payload = bot.verified_payload(header, body)?;
        let mut events = HashMap::new();
        for message in bot.messages(&payload) {
            events.insert(
                message.event_id().to_owned(),
                WhatsAppEvent::Message {
                    message,
                    quoted_message_id: None,
                },
            );
        }
        let mut targets = HashSet::new();
        for prompt in prompts {
            let target = match prompt {
                WhatsAppPrompt::Buttons(m) => m.message_id(),
                WhatsAppPrompt::List(m) => m.message_id(),
                WhatsAppPrompt::Approval(m) => m.prompt_event_id(),
            };
            if !targets.insert(target) {
                return Err(Error::Configuration);
            }
            match prompt {
                WhatsAppPrompt::Buttons(menu) => {
                    for (event_id, button_id) in bot.button_items(&payload, menu, policy)? {
                        events.insert(
                            event_id.clone(),
                            WhatsAppEvent::Button {
                                prompt_id: target.into(),
                                selection: WhatsAppQuickReplySelection {
                                    event_id,
                                    button_id,
                                },
                            },
                        );
                    }
                }
                WhatsAppPrompt::List(menu) => {
                    for (event_id, row_id) in bot.list_items(&payload, menu, policy)? {
                        events.insert(
                            event_id.clone(),
                            WhatsAppEvent::List {
                                prompt_id: target.into(),
                                selection: WhatsAppListSelection { event_id, row_id },
                            },
                        );
                    }
                }
                WhatsAppPrompt::Approval(menu) => {
                    for decision in bot.approval_items(&payload, menu, policy)? {
                        events.insert(
                            decision.event_id().into(),
                            WhatsAppEvent::Approval(decision),
                        );
                    }
                }
            }
        }
        let mut seen = HashMap::new();
        let mut conflicts = HashSet::new();
        for item in bot.scoped_items(&payload) {
            let Some(id) = item["id"].as_str().filter(|s| message_id(s)) else {
                continue;
            };
            if let Some(old) = seen.insert(id, item) {
                if old != item {
                    conflicts.insert(id);
                }
                continue;
            }
            if item["type"] == "reaction"
                && let Some(actor) = sender(item)
                && let Some(target) = item["reaction"]["message_id"]
                    .as_str()
                    .filter(|s| message_id(s))
                && !targets.contains(target)
                && let Some(emoji) = item["reaction"]["emoji"].as_str()
                && emoji.len() <= 64
                && !emoji.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                events.insert(
                    id.into(),
                    WhatsAppEvent::Reaction {
                        event_id: id.into(),
                        sender_id: actor.into(),
                        target_id: target.into(),
                        emoji: emoji.into(),
                    },
                );
            }
        }
        let mut ordered = Vec::new();
        for item in bot.scoped_items(&payload) {
            let Some(id) = item["id"].as_str() else {
                continue;
            };
            if conflicts.contains(id) {
                continue;
            }
            if let Some(mut event) = events.remove(id) {
                if let WhatsAppEvent::Message {
                    quoted_message_id, ..
                } = &mut event
                {
                    *quoted_message_id = item["context"]["id"]
                        .as_str()
                        .filter(|s| message_id(s))
                        .map(str::to_owned);
                }
                ordered.push(event);
            }
        }
        Ok(ordered)
    }
}
