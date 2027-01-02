//! WeChat Official Accounts. The host verifies and decrypts the callback with
//! its SDK, then passes the flat XML fields to this adapter without renaming.
use crate::{
    Destination, Error, Message, Provider, Receipt, Reply, Typing, TypingOutcome,
    access::{AccessPolicy, Interaction},
    chat_resource_id, check_text,
    commands::CommandCatalog,
    http,
    native_prompt::{Prompt, Selection, credential},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

pub struct WeChat {
    pub(crate) origin: String,
    client: reqwest::Client,
    token: String,
    account: String,
    session: Arc<()>,
}

#[non_exhaustive]
pub enum WeChatEvent {
    Message(Message),
    /// A configured CLICK event. Check the current Command grant before use.
    Command(Message),
    Selection(Selection),
}

fn decimal(v: &Value) -> Result<String, Error> {
    let n = if let Some(s) = v.as_str() {
        if !s.bytes().all(|c| c.is_ascii_digit()) {
            return Err(Error::Payload);
        }
        s.parse().ok()
    } else {
        v.as_u64()
    };
    n.filter(|v| *v != 0)
        .map(|v| v.to_string())
        .ok_or(Error::Payload)
}

impl WeChat {
    /// Bind to the account's original ID (ToUserName), not its display name.
    pub fn connect(original_id: &str, access_token: &str) -> Result<Self, Error> {
        if !chat_resource_id(original_id) {
            return Err(Error::Configuration);
        }
        credential(access_token)?;
        Ok(Self {
            origin: "https://api.weixin.qq.com/cgi-bin".into(),
            client: http::client(Duration::from_secs(15))?,
            token: access_token.into(),
            account: original_id.into(),
            session: Arc::new(()),
        })
    }
    /// Refresh a token for the same Official Account without losing prompt bindings.
    ///
    /// The host must verify the replacement belongs to this installation.
    /// The SDK checks token syntax only. Connect a new instance for a different account.
    pub fn refresh_access_token(&mut self, token: &str) -> Result<(), Error> {
        credential(token)?;
        self.token = token.into();
        Ok(())
    }

    /// Only for signature-checked, decrypted messages with verified AppID.
    /// Preserve unknown XML fields, especially bizmsgmenuid, and reject duplicates.
    pub fn verified_event(
        &self,
        fields: &Value,
        catalog: &CommandCatalog<'_>,
    ) -> Result<Option<WeChatEvent>, Error> {
        if fields["ToUserName"] != self.account {
            return Err(Error::WrongDestination);
        }
        let actor = fields["FromUserName"]
            .as_str()
            .filter(|s| chat_resource_id(s) && *s != self.account)
            .ok_or(Error::Payload)?;
        let (id, text, command) = match fields["MsgType"].as_str() {
            Some("text") => {
                let id = decimal(&fields["MsgId"])?;
                if let Some(value) = fields.get("bizmsgmenuid") {
                    let key = value
                        .as_str()
                        .filter(|s| chat_resource_id(s))
                        .ok_or(Error::Payload)?;
                    return Ok(Some(WeChatEvent::Selection(Selection {
                        session: self.session.clone(),
                        actor: actor.into(),
                        chat: actor.into(),
                        target: None,
                        thread: None,
                        key: key.into(),
                        reaction: None,
                    })));
                }
                let content = fields["Content"].as_str().ok_or(Error::Payload)?;
                check_text(content, 16384)?;
                (id, content.into(), false)
            }
            Some("event") if fields["Event"] == "CLICK" => {
                if fields.get("bizmsgmenuid").is_some() {
                    return Err(Error::Payload);
                }
                let Some(name) = fields["EventKey"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("soulsteads."))
                    .and_then(|s| catalog.get(s))
                else {
                    return Ok(None);
                };
                let time = decimal(&fields["CreateTime"])?;
                (
                    format!("click:{actor}:{time}:{}", name.name),
                    format!("/{}", name.name),
                    true,
                )
            }
            Some(_) => return Ok(None),
            None => return Err(Error::Payload),
        };
        let msg = Message {
            provider: Provider::WeChat,
            event_id: id,
            sender_id: actor.into(),
            conversation_id: actor.into(),
            thread_id: None,
            text,
            destination: Box::new(Destination::WeChat {
                session: self.session.clone(),
            }),
        };
        Ok(Some(if command {
            WeChatEvent::Command(msg)
        } else {
            WeChatEvent::Message(msg)
        }))
    }

    async fn post(&self, path: &str, body: Value) -> Result<(), Error> {
        let result = http::body_json(
            self.client
                .post(format!("{}/{path}", self.origin))
                .query(&[("access_token", &self.token)])
                .json(&body),
        )
        .await?;
        match result["errcode"].as_i64() {
            Some(0) => Ok(()),
            Some(_) => Err(Error::ProviderRejected),
            None => Err(Error::Payload),
        }
    }

    /// End the typing signal when work is cancelled before sending a reply.
    pub async fn cancel_typing(&self, to: &Message) -> Result<(), Error> {
        self.route(to)?;
        self.post(
            "message/custom/typing",
            json!({"touser":to.sender_id(),"command":"CancelTyping"}),
        )
        .await
    }

    /// Explicit installation step. Replaces the entire default menu.
    /// Never call automatically on reconnect or for an incoming message.
    pub async fn replace_command_menu(&self, catalog: &CommandCatalog<'_>) -> Result<(), Error> {
        let entries = catalog.entries();
        if !(1..=3).contains(&entries.len()) || entries.iter().any(|c| c.name.len() > 16) {
            return Err(Error::Configuration);
        }
        let buttons: Vec<_> = entries
            .iter()
            .map(|c| json!({"type":"click","name":c.name,"key":format!("soulsteads.{}",c.name)}))
            .collect();
        self.post("menu/create", json!({"button":buttons})).await
    }

    #[allow(unreachable_patterns)]
    fn route(&self, to: &Message) -> Result<(), Error> {
        match to.destination.as_ref() {
            Destination::WeChat { session } if Arc::ptr_eq(session, &self.session) => Ok(()),
            _ => Err(Error::WrongDestination),
        }
    }

    pub async fn choices(
        &self,
        to: &Message,
        question: &str,
        labels: &[&str],
        policy: &AccessPolicy<'_>,
    ) -> Result<Prompt, Error> {
        self.menu(to, question, labels, Interaction::Command, policy)
            .await
    }

    pub async fn approval(
        &self,
        to: &Message,
        question: &str,
        policy: &AccessPolicy<'_>,
    ) -> Result<Prompt, Error> {
        self.menu(
            to,
            question,
            &["Approve", "Deny"],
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
    ) -> Result<Prompt, Error> {
        self.route(to)?;
        let prompt = Prompt::new(&self.session, to, labels, intent, policy)?;
        check_text(question, 512)?;
        let list: Vec<_> = labels
            .iter()
            .zip(&prompt.keys)
            .map(|(label, id)| json!({"id":id,"content":label}))
            .collect();
        self.post(
            "message/custom/send",
            json!({"touser":to.sender_id(),"msgtype":"msgmenu",
            "msgmenu":{"head_content":question,"list":list,"tail_content":""}}),
        )
        .await?;
        Ok(prompt)
    }
}

impl Reply for WeChat {
    async fn reply(&self, to: &Message, text: &str) -> Result<Receipt, Error> {
        self.route(to)?;
        check_text(text, 2048)?;
        if text.len() > 2048 {
            return Err(Error::TextLimit);
        }
        self.post(
            "message/custom/send",
            json!({"touser":to.sender_id(),"msgtype":"text","text":{"content":text}}),
        )
        .await?;
        // This API acknowledges acceptance without assigning a message ID.
        Ok(Receipt {
            message_id: String::new(),
        })
    }
}

impl Typing for WeChat {
    async fn typing(&self, to: &Message) -> Result<TypingOutcome, Error> {
        self.route(to)?;
        self.post(
            "message/custom/typing",
            json!({"touser":to.sender_id(),"command":"Typing"}),
        )
        .await?;
        Ok(TypingOutcome::Sent)
    }
}
