//! Personal WeChat through Tencent's iLink ClawBot conversation.
//! Only the owner who completed self-binding can send messages to this adapter.
mod login;
use crate::{
    Destination, Error, Message, Provider, Receipt, Reply, Typing, TypingOutcome,
    access::{AccessPolicy, Interaction},
    chat_resource_id, check_text, http,
    native_prompt::{Decision, Prompt, Selection, credential},
};
use base64::{Engine, engine::general_purpose::STANDARD};
pub use login::{Pairing, Status};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

// Tencent specifies the compatible plugin version first and the host as a suffix.
const VERSION: &str = concat!("3.0.1/soulsteads-", env!("CARGO_PKG_VERSION"));
const AGENT: &str = concat!("Soulsteads/", env!("CARGO_PKG_VERSION"));

fn headers(req: reqwest::RequestBuilder, post: bool) -> reqwest::RequestBuilder {
    let req = req
        .header("iLink-App-Id", "bot")
        .header("iLink-App-ClientVersion", 0x030001u32);
    if !post {
        return req;
    }
    let random = (Uuid::new_v4().as_u128() as u32).to_string();
    req.header("AuthorizationType", "ilink_bot_token")
        .header("X-WECHAT-UIN", STANDARD.encode(random))
}

async fn response(req: reqwest::RequestBuilder, require_ret: bool) -> Result<Value, Error> {
    let v = http::body_json(req).await?;
    if v["ret"] == -14 || v["errcode"] == -14 {
        return Err(Error::Authentication);
    }
    if !v.is_object() || (require_ret && v.get("ret").is_none()) {
        return Err(Error::Payload);
    }
    for key in ["ret", "errcode"] {
        if let Some(n) = v.get(key)
            && n.as_i64().ok_or(Error::Payload)? != 0
        {
            return Err(Error::ProviderRejected);
        }
    }
    Ok(v)
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str, Error> {
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 8192 && !s.chars().any(char::is_control))
        .ok_or(Error::Payload)
}

#[derive(Clone)]
pub(crate) struct Route {
    pub(crate) session: Arc<()>,
    context: String,
}
impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("iLink [redacted]")
    }
}

pub struct PersonalWeChat {
    client: reqwest::Client,
    origin: String,
    token: String,
    bot: String,
    owner: String,
    session: Arc<()>,
}

/// Persist the next cursor with the inbox only after durable handling.
pub struct Updates {
    pub messages: Vec<Message>,
    pub skipped: usize,
    pub next_cursor: String,
}

impl PersonalWeChat {
    /// Restore an atomic record from the host's private credential store.
    pub fn restore(bot: &str, owner: &str, base_url: &str, token: &str) -> Result<Self, Error> {
        if !bot.strip_suffix("@im.bot").is_some_and(chat_resource_id)
            || !owner
                .strip_suffix("@im.wechat")
                .is_some_and(chat_resource_id)
        {
            return Err(Error::Configuration);
        }
        credential(token)?;
        Ok(Self {
            client: http::client(Duration::from_secs(45))?,
            origin: login::origin(base_url)?.into(),
            token: token.into(),
            bot: bot.into(),
            owner: owner.into(),
            session: Arc::new(()),
        })
    }
    pub fn bot_id(&self) -> &str {
        &self.bot
    }
    pub fn owner_id(&self) -> &str {
        &self.owner
    }
    pub fn base_url(&self) -> &str {
        &self.origin
    }
    /// Store only alongside this bot, owner and base URL. Never log the token.
    pub fn token_for_storage(&self) -> &str {
        &self.token
    }

    async fn post(&self, method: &str, mut body: Value) -> Result<Value, Error> {
        body["base_info"] = json!({"channel_version":VERSION,"bot_agent":AGENT});
        let request = self
            .client
            .post(format!("{}/ilink/bot/{method}", self.origin))
            .bearer_auth(&self.token);
        let request = if method == "getupdates" {
            request
        } else {
            request.timeout(Duration::from_secs(15))
        };
        response(headers(request, true).json(&body), true).await
    }

    /// One long poll. Start with an empty cursor and run one consumer per bot.
    pub async fn poll(&self, cursor: &str) -> Result<Updates, Error> {
        if cursor.len() > 65536 || cursor.chars().any(char::is_control) {
            return Err(Error::Configuration);
        }
        let v = self
            .post("getupdates", json!({"get_updates_buf":cursor}))
            .await?;
        let rows = match v.get("msgs") {
            None => &[][..],
            Some(value) => value.as_array().ok_or(Error::Payload)?.as_slice(),
        };
        let next = match v.get("get_updates_buf") {
            Some(Value::String(s))
                if s.len() <= 65536 && !s.chars().any(char::is_control) && !s.is_empty() =>
            {
                s
            }
            None if rows.is_empty() => cursor,
            Some(Value::String(s)) if s.is_empty() && rows.is_empty() => cursor,
            _ => return Err(Error::Payload),
        };
        let messages: Vec<_> = rows.iter().filter_map(|row| self.decode(row)).collect();
        Ok(Updates {
            skipped: rows.len() - messages.len(),
            messages,
            next_cursor: next.to_owned(),
        })
    }

    fn decode(&self, row: &Value) -> Option<Message> {
        if row["message_type"] != 1
            || row["from_user_id"] != self.owner
            || row
                .get("to_user_id")
                .is_some_and(|v| v != &self.bot && v != "")
            || row.get("group_id").is_some_and(|v| v != "")
            || row.get("message_state").is_some_and(|v| v != 0 && v != 2)
            || row.get("delete_time_ms").is_some_and(|v| v != 0)
        {
            return None;
        }
        let [item] = row["item_list"].as_array()?.as_slice() else {
            return None;
        };
        if item["type"] != 1 || item.get("is_completed").is_some_and(|v| v != true) {
            return None;
        }
        let text = item["text_item"]["text"].as_str()?;
        if text.trim().is_empty() || text.len() > 65536 || text.contains('\0') {
            return None;
        }
        let id = &row["message_id"];
        let n = id.as_u64().or_else(|| id.as_str()?.parse::<u64>().ok())?;
        if n == 0 {
            return None;
        }
        Some(Message {
            provider: Provider::WeChatPersonal,
            event_id: n.to_string(),
            sender_id: self.owner.clone(),
            conversation_id: self.owner.clone(),
            thread_id: None,
            text: text.into(),
            destination: Box::new(Destination::WeChatPersonal(Route {
                session: self.session.clone(),
                context: field(row, "context_token").ok()?.into(),
            })),
        })
    }

    #[allow(unreachable_patterns)]
    fn route<'a>(&self, to: &'a Message) -> Result<&'a Route, Error> {
        match to.destination.as_ref() {
            Destination::WeChatPersonal(route) if Arc::ptr_eq(&route.session, &self.session) => {
                Ok(route)
            }
            _ => Err(Error::WrongDestination),
        }
    }

    async fn typing_status(&self, to: &Message, status: u8) -> Result<TypingOutcome, Error> {
        let route = self.route(to)?;
        let config = self
            .post(
                "getconfig",
                json!({"ilink_user_id":self.owner,"context_token":route.context}),
            )
            .await?;
        if config.get("typing_ticket").is_none() {
            return Ok(TypingOutcome::Unsupported);
        }
        let ticket = field(&config, "typing_ticket")?;
        self.post(
            "sendtyping",
            json!({"ilink_user_id":self.owner,"typing_ticket":ticket,"status":status}),
        )
        .await?;
        Ok(TypingOutcome::Sent)
    }
    pub async fn cancel_typing(&self, to: &Message) -> Result<TypingOutcome, Error> {
        self.typing_status(to, 2).await
    }

    pub async fn choices(
        &self,
        to: &Message,
        question: &str,
        labels: &[&str],
        policy: &AccessPolicy<'_>,
    ) -> Result<PersonalPrompt, Error> {
        self.menu(to, question, labels, Interaction::Command, policy)
            .await
    }
    pub async fn approval(
        &self,
        to: &Message,
        question: &str,
        policy: &AccessPolicy<'_>,
    ) -> Result<PersonalPrompt, Error> {
        self.menu(
            to,
            question,
            &["Approve once", "Deny"],
            Interaction::Approval,
            policy,
        )
        .await
    }
    async fn menu(
        &self,
        to: &Message,
        question: &str,
        labels: &[&str],
        intent: Interaction,
        policy: &AccessPolicy<'_>,
    ) -> Result<PersonalPrompt, Error> {
        self.route(to)?;
        check_text(question, 2000)?;
        let prompt = Prompt::new(&self.session, to, labels, intent, policy)?;
        let code = Uuid::new_v4().simple().to_string()[..8].to_owned();
        let list = labels
            .iter()
            .enumerate()
            .map(|(i, label)| format!("{}. {label}", i + 1))
            .collect::<Vec<_>>()
            .join("\n");
        self.reply(
            to,
            &format!(
                "{question}\n\n{list}\nReply with !pick {code} followed by the option number."
            ),
        )
        .await?;
        Ok(PersonalPrompt { code, prompt })
    }
}

/// iLink has no button callbacks. Require a code, choice and current grant.
pub struct PersonalPrompt {
    code: String,
    prompt: Prompt,
}
impl PersonalPrompt {
    #[allow(unreachable_patterns)]
    pub fn admit(&mut self, message: &Message, policy: &AccessPolicy<'_>) -> Option<Decision> {
        let route = match message.destination.as_ref() {
            Destination::WeChatPersonal(route) => route,
            _ => return None,
        };
        let (code, index) = crate::chat_choice::parse_reply(message.text())?;
        if code != self.code {
            return None;
        }
        let selection = Selection {
            session: route.session.clone(),
            actor: message.sender_id().into(),
            chat: message.conversation_id().into(),
            thread: None,
            target: None,
            reaction: None,
            key: self.prompt.keys.get(index - 1)?.clone(),
        };
        self.prompt.admit(&selection, policy)
    }
}

impl Reply for PersonalWeChat {
    async fn reply(&self, to: &Message, text: &str) -> Result<Receipt, Error> {
        let route = self.route(to)?;
        check_text(text, 4000)?;
        let id = Uuid::new_v4().simple().to_string();
        self.post(
            "sendmessage",
            json!({"msg":{"from_user_id":"","to_user_id":self.owner,
            "client_id":id,"message_type":2,"message_state":2,"context_token":route.context,
            "item_list":[{"type":1,"text_item":{"text":text}}]}}),
        )
        .await?;
        Ok(Receipt { message_id: id })
    }
}
impl Typing for PersonalWeChat {
    async fn typing(&self, to: &Message) -> Result<TypingOutcome, Error> {
        self.typing_status(to, 1).await
    }
}

#[cfg(test)]
#[path = "../tests/unit/wechat_personal.rs"]
mod tests;
