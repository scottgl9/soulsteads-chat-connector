use super::Telegram;
use crate::{Error, commands::CommandCatalog, http};
use serde_json::{Value, json};

/// Native Telegram menu audience, configured by the host application.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum TelegramCommandScope {
    /// One operator-configured private chat, group, or supergroup ID.
    Chat(i64),
    /// Explicitly publish this menu to all private chats with this bot.
    AllPrivateChats,
}

impl TelegramCommandScope {
    fn encode(self) -> Result<Value, Error> {
        match self {
            Self::Chat(0) => Err(Error::Configuration),
            Self::Chat(chat) => Ok(json!({"type":"chat","chat_id":chat})),
            Self::AllPrivateChats => Ok(json!({"type":"all_private_chats"})),
        }
    }
}

/// A ready polling connection. Consume its single event stream before
/// checkpointing. Never run another poller for the same bot.
#[must_use = "poll this connection to receive messages, buttons and reactions"]
pub struct ConnectedTelegram<'a>(&'a Telegram);

impl ConnectedTelegram<'_> {
    /// Receive all native interactions by default in delivery order.
    pub async fn poll(
        &self,
        offset: Option<i64>,
        wait_seconds: u8,
    ) -> Result<super::TelegramInteractiveBatch, Error> {
        self.0.poll_interactive(offset, wait_seconds, true).await
    }
}

impl Telegram {
    /// Check polling readiness and publish the configured commands in one scope.
    /// Keep unrelated commands and skip writes when the menu is already current.
    /// Call once at startup, before the first poll. Never removes a webhook.
    pub async fn connect(
        &self,
        catalog: &CommandCatalog<'_>,
        scope: TelegramCommandScope,
    ) -> Result<ConnectedTelegram<'_>, Error> {
        let scope = scope.encode()?;
        if self.check_readiness().await? != super::TelegramReadiness::PollingReady {
            return Err(Error::Configuration);
        }
        if catalog.entries().is_empty() {
            return Ok(ConnectedTelegram(self));
        }
        let current = http::json(
            self.client
                .post(self.url("getMyCommands"))
                .json(&json!({"scope":scope})),
        )
        .await?;
        let existing = current["result"].as_array().ok_or(Error::Payload)?;
        let mut commands = existing.clone();
        for command in catalog.entries() {
            let value = json!({"command":command.name, "description":command.description});
            if let Some(entry) = commands.iter_mut().find(|c| c["command"] == command.name) {
                *entry = value;
            } else {
                commands.push(value);
            }
        }
        if commands.len() > 100 {
            return Err(Error::Configuration);
        }
        if &commands != existing {
            self.write_commands(scope, commands).await?;
        }
        Ok(ConnectedTelegram(self))
    }

    /// Replace the menu for an explicit Telegram scope. Registration is a
    /// provider write and says nothing about who may invoke the commands.
    /// Call deliberately with a host-configured scope, not IDs taken from
    /// an inbound user's command. Never retries an uncertain response.
    pub async fn register_commands(
        &self,
        catalog: &CommandCatalog<'_>,
        scope: TelegramCommandScope,
    ) -> Result<(), Error> {
        let scope = scope.encode()?;
        let commands: Vec<Value> = catalog
            .entries()
            .iter()
            .map(|command| json!({"command": command.name, "description": command.description}))
            .collect();
        if commands.is_empty() {
            return Err(Error::Configuration);
        }
        self.write_commands(scope, commands).await
    }

    async fn write_commands(&self, scope: Value, commands: Vec<Value>) -> Result<(), Error> {
        let response = http::json(
            self.client
                .post(self.url("setMyCommands"))
                .json(&json!({"commands": commands, "scope": scope})),
        )
        .await?;
        match response["result"].as_bool() {
            Some(true) => Ok(()),
            Some(false) => Err(Error::ProviderRejected),
            None => Err(Error::Payload),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/telegram/commands.rs"]
mod tests;
