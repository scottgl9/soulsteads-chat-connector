//! One-use native controls for Google Chat and WeChat.
//! Keep a prompt until expiry and persist a durable claim before performing work.
use crate::{
    Error, Message,
    access::{AccessPolicy, Interaction},
    check_text,
};
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// Zero-based index into the original labels.
    Choice(usize),
    Approve,
    Deny,
}

/// Parsed provider input. A selection alone grants no authority.
pub struct Selection {
    pub(crate) session: Arc<()>,
    pub(crate) actor: String,
    pub(crate) chat: String,
    pub(crate) target: Option<String>,
    pub(crate) thread: Option<String>,
    pub(crate) key: String,
    pub(crate) reaction: Option<bool>,
}

pub struct Prompt {
    session: Arc<()>,
    origin: Message,
    intent: Interaction,
    pub(crate) keys: Vec<String>,
    pub(crate) target: Option<String>,
    used: bool,
}

impl Prompt {
    pub(crate) fn new(
        session: &Arc<()>,
        to: &Message,
        labels: &[&str],
        intent: Interaction,
        policy: &AccessPolicy<'_>,
    ) -> Result<Self, Error> {
        if !policy.allows(to, intent) {
            return Err(Error::WrongDestination);
        }
        if !(1..=5).contains(&labels.len()) {
            return Err(Error::Configuration);
        }
        for (i, label) in labels.iter().enumerate() {
            check_text(label, 64)?;
            if label.chars().any(char::is_control) || labels[..i].contains(label) {
                return Err(Error::Configuration);
            }
        }
        Ok(Self {
            session: session.clone(),
            origin: to.clone(),
            intent,
            keys: labels
                .iter()
                .map(|_| uuid::Uuid::new_v4().simple().to_string())
                .collect(),
            target: None,
            used: false,
        })
    }

    /// Google Chat supplies a message name. WeChat echoes per-option IDs only.
    pub fn message_id(&self) -> Option<&str> {
        self.target.as_deref()
    }

    /// Admit at most one decision. Recheck the current policy at claim time.
    pub fn admit(&mut self, selection: &Selection, policy: &AccessPolicy<'_>) -> Option<Decision> {
        if self.used
            || !Arc::ptr_eq(&self.session, &selection.session)
            || selection.actor != self.origin.sender_id()
            || selection.chat != self.origin.conversation_id()
            || selection.target != self.target
            || (selection.reaction.is_none()
                && selection.thread.as_deref() != self.origin.thread_id())
            || !policy.allows(&self.origin, self.intent)
        {
            return None;
        }
        let index = if let Some(approve) = selection.reaction {
            if self.intent != Interaction::Approval {
                return None;
            }
            usize::from(!approve)
        } else {
            self.keys.iter().position(|key| key == &selection.key)?
        };
        self.used = true;
        Some(match self.intent {
            Interaction::Approval if index == 0 => Decision::Approve,
            Interaction::Approval => Decision::Deny,
            _ => Decision::Choice(index),
        })
    }
}

pub(crate) fn credential(token: &str) -> Result<(), Error> {
    if !(1..=8192).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::Configuration);
    }
    Ok(())
}

#[cfg(all(test, any(feature = "wechat", feature = "google-chat")))]
#[path = "../tests/unit/chat_apps.rs"]
mod tests;
