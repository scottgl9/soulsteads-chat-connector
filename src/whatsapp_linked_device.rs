//! Opt-in native WhatsApp linked-device session and same-chat message operations.
//!
//! This is separate from the signed Business Cloud API. It does not admit
//! senders, interpret commands, render replies, or dispatch agent work. The host
//! explicitly chooses a private, exclusively used authentication directory,
//! displays QR material privately, and starts the session.

use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, RwLock, watch};
use whatsapp_rust::{
    Jid,
    bot::{Bot, MessageContext},
    download::MediaType,
    transport::{TokioWebSocketTransportFactory, TransportFactory},
    upload::{UploadOptions, UploadResponse},
    wacore::proto_helpers::MessageBuilderExt,
    waproto::whatsapp as wa,
};
use whatsapp_rust_sqlite_storage::SqliteStore;

mod upload_http;
use upload_http::{LinkedDeviceHttp, single_media_upload};

/// A local observation of the running SDK, not evidence of message delivery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Health {
    AwaitingConnection,
    Connected,
    Stopped,
}

/// Secret pairing material. Do not log, publish, or send this object to chat.
/// It intentionally has no Debug, Display, Clone, or serialization implementation.
pub struct PairingQr {
    svg: String,
    valid_for: Duration,
}

impl PairingQr {
    /// Rendered private QR image, usable only for explicit device linking.
    pub fn svg(&self) -> &str {
        &self.svg
    }

    /// Provider-reported validity from the time the QR was issued.
    pub fn valid_for(&self) -> Duration {
        self.valid_for
    }
}

fn render_qr(code: &str, valid_for: Duration) -> Option<PairingQr> {
    let svg = qrcode::QrCode::new(code.as_bytes())
        .ok()?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(320, 320)
        .build();
    Some(PairingQr { svg, valid_for })
}

/// Redacted failures: never include a filesystem path, QR, or credential.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum Error {
    #[error("linked-device state requires a private, exclusively used host directory")]
    InvalidState,
    #[error("linked-device storage could not be opened")]
    Storage,
    #[error("linked-device SDK could not be prepared")]
    Preparation,
}

/// Redacted failures from the reply handle, separate from preparation errors.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum ReplyError {
    #[error("linked-device message could not be sent")]
    Send,
    #[error("linked-device message could not be edited")]
    Edit,
    #[error("linked-device media could not be uploaded")]
    Upload,
}

/// Plain text and routing facts; callers must apply their own admission rules.
pub struct TextMessage {
    /// Full chat address, including its provider domain.
    pub chat: String,
    /// The same address without a linked-device suffix.
    pub canonical_chat: String,
    /// Alternate address for the same direct chat, supplied by WhatsApp.
    pub alternate_chat: Option<String>,
    /// User component without a device suffix or domain.
    pub chat_user: String,
    pub sender_user: String,
    pub id: String,
    pub text: String,
    pub from_me: bool,
    pub group: bool,
    pub quote: Option<QuoteTarget>,
}

/// Quoted-message metadata is a correlation hint. Authorize the incoming
/// sender and match the ID against an outstanding prompt in this exact chat.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuoteTarget {
    SameChat(String),
    /// The quote is malformed, cross-chat, or delivered during offline sync.
    Unusable,
}

/// A live same-chat reaction. It conveys routing facts only; the host
/// must correlate the exact target with its own pending one-use control.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Reaction {
    pub chat: String,
    pub canonical_chat: String,
    /// Provider-supplied alternate direct-chat address, when available.
    pub alternate_chat: Option<String>,
    pub sender_user: String,
    pub id: String,
    pub target: String,
    pub text: String,
}

type ReactionCallback =
    Arc<dyn Fn(Reaction, Reply) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;
#[derive(Default)]
struct ReactionTracker {
    seen: std::sync::Mutex<HashMap<(String, String), Instant>>,
    include_incoming: bool,
}
impl ReactionTracker {
    fn admit(&self, chat: &str, id: &str) -> bool {
        let Ok(mut seen) = self.seen.lock() else {
            return false;
        };
        seen.retain(|_, at| at.elapsed() < Duration::from_secs(600));
        let key = (chat.to_owned(), id.to_owned());
        if seen.len() >= 8192 || seen.contains_key(&key) {
            return false;
        }
        seen.insert(key, Instant::now());
        true
    }
}

fn reaction(context: &MessageContext, tracker: &ReactionTracker) -> Option<Reaction> {
    let info = &context.info;
    let source = &info.source;
    let same_actor = source.chat.is_same_chat_as(&source.sender);
    let admitted_source = if source.is_from_me {
        !source.is_group && same_actor
    } else if source.is_group {
        tracker.include_incoming && source.chat.server.as_str() == "g.us"
    } else {
        tracker.include_incoming && same_actor
    };
    if info.is_offline
        || info.unavailable_request_id.is_some()
        || !(source.sender.is_pn() || source.sender.is_lid())
        || !admitted_source
    {
        return None;
    }
    let valid_id =
        |id: &str| (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic());
    if context.message.conversation.is_some()
        || context.message.extended_text_message.as_option().is_some()
    {
        return None;
    }
    let payload = context.message.reaction_message.as_option()?;
    let key = payload.key.as_option()?;
    let target = key.id.as_deref().filter(|id| valid_id(id))?;
    // Incoming keys can be relative to the other device. Only accept a
    // remote direct address for this chat or this device's own identity.
    let own = |jid: &Jid| {
        [context.client.pn(), context.client.lid()]
            .iter()
            .flatten()
            .any(|me| me.is_same_chat_as(jid))
    };
    let same_chat = key.remote_jid.as_deref().is_none_or(|remote| {
        remote.parse::<Jid>().is_ok_and(|remote| {
            remote.is_same_chat_as(&source.chat)
                || (!source.is_group && !source.is_from_me && own(&remote))
        })
    });
    if source.is_group
        && !key
            .participant
            .as_deref()
            .is_some_and(|p| p.parse::<Jid>().is_ok_and(|jid| own(&jid)))
    {
        return None;
    }
    let text = payload.text.as_deref().filter(|text| {
        (tracker.include_incoming || !text.is_empty())
            && text.len() <= 64
            && !text.chars().any(|c| c.is_control() || c.is_whitespace())
    })?;
    if !valid_id(&info.id)
        || !same_chat
        || key.from_me != Some(source.is_from_me)
        || !tracker.admit(&source.chat.to_non_ad_string(), &info.id)
    {
        return None;
    }
    let alternate_chat = if source.is_from_me {
        source.recipient_alt.as_ref()
    } else {
        source.sender_alt.as_ref()
    }
    .filter(|alternate| {
        (source.chat.is_lid() && alternate.is_pn()) || (source.chat.is_pn() && alternate.is_lid())
    })
    .map(|alternate| alternate.to_non_ad_string());
    Some(Reaction {
        chat: source.chat.to_string(),
        canonical_chat: source.chat.to_non_ad_string(),
        alternate_chat,
        sender_user: source.sender.user.to_string(),
        id: info.id.clone(),
        target: target.into(),
        text: text.into(),
    })
}

async fn dispatch_reaction(
    context: MessageContext,
    tracker: &ReactionTracker,
    callback: &ReactionCallback,
) {
    if let Some(event) = reaction(&context, tracker) {
        callback(event, Reply(context)).await;
    }
}

/// Reply to the original message's chat without exposing the native client.
#[derive(Clone)]
pub struct Reply(MessageContext);

fn command_list(catalog: &crate::commands::CommandCatalog<'_>) -> Result<String, ReplyError> {
    let lines = catalog
        .entries()
        .iter()
        .map(|spec| format!("/{} — {}", spec.name, spec.description))
        .collect::<Vec<_>>()
        .join("\n");
    if lines.is_empty() || lines.encode_utf16().count() > 4096 {
        return Err(ReplyError::Send);
    }
    Ok(lines)
}

impl Reply {
    /// Send unquoted text to the same chat and return the SDK's outbound message ID.
    pub async fn text(&self, text: &str) -> Result<String, ReplyError> {
        self.0
            .reply(text)
            .await
            .map(|sent| sent.message_id)
            .map_err(|_| ReplyError::Send)
    }

    /// The actor address, including the domain, for host authorization.
    pub fn sender_address(&self) -> String {
        self.0.info.source.sender.to_non_ad_string()
    }

    /// List the host's commands in a quoted text reply on a linked device.
    pub async fn command_menu(
        &self,
        catalog: &crate::commands::CommandCatalog<'_>,
    ) -> Result<String, ReplyError> {
        let body = command_list(catalog)?;
        self.quoted_text(&body).await
    }

    /// Quote the original message in its own chat.
    pub async fn quoted_text(&self, text: &str) -> Result<String, ReplyError> {
        self.0
            .reply_quoting(text)
            .await
            .map(|sent| sent.message_id)
            .map_err(|_| ReplyError::Send)
    }

    /// React on the source message. An empty emoji removes the reaction.
    pub async fn react(&self, emoji: &str) -> Result<String, ReplyError> {
        if emoji.len() > 64 || emoji.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(ReplyError::Send);
        }
        self.0
            .react(emoji)
            .await
            .map(|sent| sent.message_id)
            .map_err(|_| ReplyError::Send)
    }

    /// Edit a previously sent message by ID, in the same chat.
    pub async fn edit(&self, message_id: &str, text: &str) -> Result<(), ReplyError> {
        self.0
            .edit_message(message_id, wa::Message::text(text))
            .await
            .map(|_| ())
            .map_err(|_| ReplyError::Edit)
    }

    /// Upload bytes and send them in the same chat. An image MIME type sends an
    /// image; other content sends a document with the supplied filename. An
    /// uncertain upload receipt returns an error without trying another host
    /// or sending a room message.
    pub async fn upload(&self, name: &str, mime: &str, bytes: Vec<u8>) -> Result<(), ReplyError> {
        let image = mime.starts_with("image/");
        let kind = if image {
            MediaType::Image
        } else {
            MediaType::Document
        };
        let uploaded = single_media_upload(self.0.client.upload(bytes, kind, UploadOptions::new()))
            .await
            .map_err(|_| ReplyError::Upload)?;
        self.0
            .send_message(media_message(name, mime, image, uploaded))
            .await
            .map(|_| ())
            .map_err(|_| ReplyError::Send)
    }
}

fn media_message(name: &str, mime: &str, image: bool, uploaded: UploadResponse) -> wa::Message {
    if image {
        wa::Message {
            image_message: wa::message::ImageMessage {
                url: Some(uploaded.url),
                mimetype: Some(mime.into()),
                file_sha256: Some(uploaded.file_sha256.to_vec()),
                file_length: Some(uploaded.file_length),
                media_key: Some(uploaded.media_key.to_vec()),
                file_enc_sha256: Some(uploaded.file_enc_sha256.to_vec()),
                direct_path: Some(uploaded.direct_path),
                media_key_timestamp: Some(uploaded.media_key_timestamp),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
    } else {
        wa::Message {
            document_message: wa::message::DocumentMessage {
                url: Some(uploaded.url),
                mimetype: Some(mime.into()),
                file_sha256: Some(uploaded.file_sha256.to_vec()),
                file_length: Some(uploaded.file_length),
                media_key: Some(uploaded.media_key.to_vec()),
                file_enc_sha256: Some(uploaded.file_enc_sha256.to_vec()),
                direct_path: Some(uploaded.direct_path),
                media_key_timestamp: Some(uploaded.media_key_timestamp),
                file_name: Some(name.into()),
                title: Some(name.into()),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
    }
}

async fn dispatch_message<F, Fut>(context: MessageContext, receive: F)
where
    F: FnOnce(TextMessage, Reply) -> Fut,
    Fut: Future<Output = ()>,
{
    let extended = context.message.extended_text_message.as_option();
    let Some(text) = context
        .message
        .conversation
        .as_deref()
        .or_else(|| extended.and_then(|text| text.text.as_deref()))
    else {
        return;
    };
    let source = &context.info.source;
    let alternate = if source.is_from_me {
        source.recipient_alt.as_ref()
    } else {
        (source.chat.to_non_ad() == source.sender.to_non_ad())
            .then_some(source.sender_alt.as_ref())
            .flatten()
    };
    let alternate_chat = alternate
        .filter(|alternate| {
            (source.chat.is_lid() && alternate.is_pn())
                || (source.chat.is_pn() && alternate.is_lid())
        })
        .map(|alternate| alternate.to_non_ad_string());
    let message = TextMessage {
        chat: source.chat.to_string(),
        canonical_chat: source.chat.to_non_ad_string(),
        alternate_chat,
        chat_user: source.chat.user.to_string(),
        sender_user: source.sender.user.to_string(),
        id: context.info.id.clone(),
        text: text.to_owned(),
        from_me: source.is_from_me,
        group: source.is_group,
        quote: quote_target(&context),
    };
    receive(message, Reply(context)).await;
}

fn quote_target(context: &MessageContext) -> Option<QuoteTarget> {
    let quote = context
        .message
        .extended_text_message
        .as_option()?
        .context_info
        .as_option()?;
    if quote.stanza_id.is_none() && quote.quoted_message.is_unset() && quote.remote_jid.is_none() {
        return None;
    }
    let info = &context.info;
    let same_chat = quote.remote_jid.as_deref().is_none_or(|remote| {
        remote
            .parse::<Jid>()
            .is_ok_and(|remote| remote.is_same_chat_as(&info.source.chat))
    });
    let valid_id =
        |id: &str| (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic());
    if info.is_offline
        || info.unavailable_request_id.is_some()
        || !valid_id(&info.id)
        || !same_chat
        || quote.quoted_message.is_unset()
        || context.message.conversation.is_some()
    {
        return Some(QuoteTarget::Unusable);
    }
    Some(match quote.stanza_id.as_deref().filter(|id| valid_id(id)) {
        Some(id) => QuoteTarget::SameChat(id.to_owned()),
        None => QuoteTarget::Unusable,
    })
}

/// Opaque, prepared SDK state. No network starts until explicitly run.
pub struct LinkedDevice {
    bot: Bot,
    callbacks: Arc<CallbackGate>,
}

/// Read one invitation using the already linked device. This handle does not
/// keep the SDK alive or obtain a session on its own.
#[cfg(feature = "chat-selection")]
#[derive(Clone)]
pub struct GroupSelector(std::sync::Weak<whatsapp_rust::Client>);

#[cfg(feature = "chat-selection")]
impl GroupSelector {
    /// List groups for this active linked device. Participants, descriptions,
    /// contacts, and chat history are excluded.
    pub async fn discover_chats(
        &self,
        cursor: Option<&crate::chat_selection::discovery::ChatCursor>,
    ) -> Result<
        crate::chat_selection::discovery::ChatPage,
        crate::chat_selection::discovery::DiscoveryError,
    > {
        use crate::chat_selection::discovery::{
            ChatKind, DiscoveredChat, DiscoveryError, whatsapp_after, whatsapp_page,
        };
        use whatsapp_rust::{
            Jid, Server,
            request::InfoQuery,
            wacore::{
                iq::{
                    groups::{GROUP_IQ_NAMESPACE, GroupParticipatingIq, GroupParticipatingRequest},
                    spec::IqSpec,
                },
                protocol::ProtocolNode,
            },
            wacore_binary::NodeContent,
        };
        let after = whatsapp_after(cursor, &self.0)?;
        let client = self
            .0
            .upgrade()
            .filter(|client| client.is_connected() && client.is_logged_in())
            .ok_or(DiscoveryError::LinkedDeviceRequired)?;
        let inventory = GroupParticipatingRequest {
            include_participants: false,
            include_description: false,
        };
        let request = InfoQuery::get(
            GROUP_IQ_NAMESPACE,
            Jid::new("", Server::Group),
            Some(NodeContent::Nodes(vec![inventory.into_node()])),
        );
        let response = tokio::time::timeout(Duration::from_secs(5), client.send_iq(request))
            .await
            .map_err(|_| DiscoveryError::LookupFailed)?
            .map_err(|_| DiscoveryError::LookupFailed)?;
        let groups = GroupParticipatingIq::new()
            .parse_response(response.get())
            .map_err(|_| DiscoveryError::LookupFailed)?
            .groups;
        if groups.len() > 2_000 {
            return Err(DiscoveryError::LookupFailed);
        }
        let rooms = groups
            .into_iter()
            .filter_map(|group| {
                let id = selectable_group(
                    group.id.to_string(),
                    group.is_parent_group,
                    group.is_hidden_group,
                    group.is_suspended,
                )
                .ok()?;
                Some(DiscoveredChat {
                    id,
                    label: crate::bounded_chat_label(Some(group.subject.as_str())),
                    kind: ChatKind::Group,
                })
            })
            .collect();
        Ok(whatsapp_page(rooms, after, &self.0))
    }

    pub(crate) async fn resolve_code(
        &self,
        code: &str,
    ) -> Result<String, crate::chat_selection::SelectionError> {
        use crate::chat_selection::SelectionError;
        let client = self
            .0
            .upgrade()
            .filter(|client| client.is_connected() && client.is_logged_in())
            .ok_or(SelectionError::LinkedDeviceRequired)?;
        let groups = client.groups();
        let result = tokio::time::timeout(Duration::from_secs(5), groups.get_invite_info(code))
            .await
            .map_err(|_| SelectionError::LookupFailed)?
            .map_err(|_| SelectionError::LookupFailed)?;
        selectable_group(
            result.id.to_string(),
            result.is_parent_group,
            result.is_hidden_group,
            result.is_suspended,
        )
    }
}

#[cfg(feature = "chat-selection")]
fn selectable_group(
    id: String,
    parent: bool,
    hidden: bool,
    suspended: bool,
) -> Result<String, crate::chat_selection::SelectionError> {
    use crate::chat_selection::{SelectionError, whatsapp_group_id};
    if parent {
        return Err(SelectionError::AmbiguousInvitation);
    }
    if hidden || suspended || !whatsapp_group_id(&id) {
        return Err(SelectionError::LookupFailed);
    }
    Ok(id)
}

// The SDK dispatches callbacks on detached tasks. Keep text and reactions
// concurrent so that a pending request can still receive an approval.
// Closing the gate cancels host futures and drains all outstanding readers.
struct CallbackGate {
    enabled: watch::Sender<bool>,
    in_flight: RwLock<()>,
    pairing: Mutex<()>,
}

impl CallbackGate {
    fn new() -> Arc<Self> {
        let (enabled, _) = watch::channel(false);
        Arc::new(Self {
            enabled,
            in_flight: RwLock::new(()),
            pairing: Mutex::new(()),
        })
    }

    async fn while_active(&self, callback: impl Future<Output = ()>) {
        let _delivery = self.in_flight.read().await;
        let mut enabled = self.enabled.subscribe();
        if !*enabled.borrow() {
            return;
        }
        tokio::select! {
            biased;
            _ = enabled.wait_for(|enabled| !*enabled) => {},
            _ = callback => {},
        }
    }

    async fn deliver<F, Fut>(&self, code: String, valid_for: Duration, pairing: Arc<F>)
    where
        F: Fn(PairingQr) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let _pairing = self.pairing.lock().await;
        self.while_active(async move {
            if let Some(qr) = render_qr(&code, valid_for) {
                pairing(qr).await;
            }
        })
        .await;
    }
}

struct ActiveCallbacks(Arc<CallbackGate>);

impl ActiveCallbacks {
    fn new(gate: Arc<CallbackGate>) -> Self {
        gate.enabled.send_replace(true);
        Self(gate)
    }

    fn disable(&self) {
        self.0.enabled.send_replace(false);
    }

    async fn stop(&self) {
        self.disable();
        let _drained = self.0.in_flight.write().await;
    }
}

impl Drop for ActiveCallbacks {
    fn drop(&mut self) {
        self.disable();
    }
}

impl LinkedDevice {
    /// A read-only capability bound to this prepared session. Resolving an
    /// invitation succeeds only while this device is connected and logged in.
    #[cfg(feature = "chat-selection")]
    pub fn group_selector(&self) -> GroupSelector {
        GroupSelector(Arc::downgrade(&self.bot.client()))
    }
    /// Prepare one local state database in an existing host-approved directory.
    /// All physical ancestors must be owned by root or the current UID and
    /// protected from unrelated writers; root-owned sticky temporary
    /// ancestors are accepted. No account is enrolled by this constructor.
    /// The callback receives secret QR material only if the host subsequently
    /// starts the session. The caller must keep the directory exclusively
    /// assigned to one instance, and must trust root and same-UID processes.
    #[cfg(unix)]
    pub async fn prepare<F, Fut>(directory: &Path, pairing: F) -> Result<Self, Error>
    where
        F: Fn(PairingQr) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self::prepare_inner(
            private_database(directory, StateDirectory::Existing)?,
            pairing,
            None::<fn(TextMessage, Reply) -> std::future::Ready<()>>,
            None,
            TokioWebSocketTransportFactory::new(),
            None,
        )
        .await
    }

    /// Prepare the host's linked-device store and register a text callback.
    /// Missing directories are created privately under trusted ancestors.
    /// Existing directories and files must already pass the private-state checks;
    /// this does not change permissions, populate a second store, or re-pair.
    pub async fn prepare_with_messages<F, Fut, R, Recv>(
        directory: &Path,
        pairing: F,
        receive: R,
    ) -> Result<Self, Error>
    where
        F: Fn(PairingQr) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
        R: Fn(TextMessage, Reply) -> Recv + Send + Sync + 'static,
        Recv: Future<Output = ()> + Send + 'static,
    {
        Self::prepare_inner(
            private_database(directory, StateDirectory::Create)?,
            pairing,
            Some(receive),
            None,
            TokioWebSocketTransportFactory::new(),
            None,
        )
        .await
    }

    /// Prepare text and live same-chat reaction callbacks. Reactions are
    /// untrusted observations, never approvals or command authorization.
    pub async fn prepare_native<F, Fut, R, Recv, Q, React>(
        directory: &Path,
        pairing: F,
        receive: R,
        react: Q,
    ) -> Result<Self, Error>
    where
        F: Fn(PairingQr) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
        R: Fn(TextMessage, Reply) -> Recv + Send + Sync + 'static,
        Recv: Future<Output = ()> + Send + 'static,
        Q: Fn(Reaction, Reply) -> React + Send + Sync + 'static,
        React: Future<Output = ()> + Send + 'static,
    {
        let callback: ReactionCallback =
            Arc::new(move |event, reply| Box::pin(react(event, reply)));
        Self::prepare_inner(
            private_database(directory, StateDirectory::Create)?,
            pairing,
            Some(receive),
            Some((callback, true)),
            TokioWebSocketTransportFactory::new(),
            None,
        )
        .await
    }

    /// Prepare text and live self-chat reaction callbacks. Reactions are
    /// untrusted observations, never approvals or command authorization.
    pub async fn prepare_with_interactions<F, Fut, R, Recv, Q, React>(
        directory: &Path,
        pairing: F,
        receive: R,
        react: Q,
    ) -> Result<Self, Error>
    where
        F: Fn(PairingQr) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
        R: Fn(TextMessage, Reply) -> Recv + Send + Sync + 'static,
        Recv: Future<Output = ()> + Send + 'static,
        Q: Fn(Reaction, Reply) -> React + Send + Sync + 'static,
        React: Future<Output = ()> + Send + 'static,
    {
        let callback: ReactionCallback =
            Arc::new(move |event, reply| Box::pin(react(event, reply)));
        Self::prepare_inner(
            private_database(directory, StateDirectory::Create)?,
            pairing,
            Some(receive),
            Some((callback, false)),
            TokioWebSocketTransportFactory::new(),
            None,
        )
        .await
    }

    #[doc(hidden)]
    pub async fn prepare_loopback_with_interactions<F, Fut, R, Recv, Q, React>(
        directory: &Path,
        pairing: F,
        receive: R,
        react: Q,
        address: std::net::SocketAddr,
    ) -> Result<Self, Error>
    where
        F: Fn(PairingQr) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
        R: Fn(TextMessage, Reply) -> Recv + Send + Sync + 'static,
        Recv: Future<Output = ()> + Send + 'static,
        Q: Fn(Reaction, Reply) -> React + Send + Sync + 'static,
        React: Future<Output = ()> + Send + 'static,
    {
        if !address.ip().is_loopback() {
            return Err(Error::Preparation);
        }
        let callback: ReactionCallback =
            Arc::new(move |event, reply| Box::pin(react(event, reply)));
        Self::prepare_inner(
            private_database(directory, StateDirectory::FreshFixture)?,
            pairing,
            Some(receive),
            Some((callback, false)),
            TokioWebSocketTransportFactory::new().with_url(format!("ws://{address}/whatsapp")),
            Some((2, 3000, 0)),
        )
        .await
    }

    /// Exercise a fresh synthetic session against a numeric loopback peer only.
    /// A fixed SDK version avoids remote version discovery.
    #[doc(hidden)]
    pub async fn prepare_loopback<F, Fut, R, Recv>(
        directory: &Path,
        pairing: F,
        receive: R,
        address: std::net::SocketAddr,
    ) -> Result<Self, Error>
    where
        F: Fn(PairingQr) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
        R: Fn(TextMessage, Reply) -> Recv + Send + Sync + 'static,
        Recv: Future<Output = ()> + Send + 'static,
    {
        if !address.ip().is_loopback() {
            return Err(Error::Preparation);
        }
        Self::prepare_inner(
            private_database(directory, StateDirectory::FreshFixture)?,
            pairing,
            Some(receive),
            None,
            TokioWebSocketTransportFactory::new().with_url(format!("ws://{address}/whatsapp")),
            Some((2, 3000, 0)),
        )
        .await
    }

    async fn prepare_inner<F, Fut, R, Recv, T>(
        database: PathBuf,
        pairing: F,
        receive: Option<R>,
        react: Option<(ReactionCallback, bool)>,
        transport: T,
        version: Option<(u32, u32, u32)>,
    ) -> Result<Self, Error>
    where
        F: Fn(PairingQr) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
        R: Fn(TextMessage, Reply) -> Recv + Send + Sync + 'static,
        Recv: Future<Output = ()> + Send + 'static,
        T: TransportFactory + 'static,
    {
        let database = database.to_str().ok_or(Error::InvalidState)?;
        let store = SqliteStore::new(database)
            .await
            .map_err(|_| Error::Storage)?;
        let mut builder = Bot::builder()
            .with_backend(store)
            .with_transport_factory(transport)
            .with_http_client(LinkedDeviceHttp::default());
        if let Some(version) = version {
            builder = builder.with_version(version);
        }
        let gate = CallbackGate::new();
        if let Some(receive) = receive {
            let receive = Arc::new(receive);
            let gate = gate.clone();
            builder = builder.on_message(move |context| {
                let receive = receive.clone();
                let gate = gate.clone();
                async move {
                    gate.while_active(dispatch_message(context, move |message, reply| {
                        receive(message, reply)
                    }))
                    .await;
                }
            });
        }
        if let Some((react, include_incoming)) = react {
            let gate = gate.clone();
            let tracker = Arc::new(ReactionTracker {
                include_incoming,
                ..Default::default()
            });
            builder = builder.on_message(move |context| {
                let react = react.clone();
                let tracker = tracker.clone();
                let gate = gate.clone();
                async move {
                    gate.while_active(dispatch_reaction(context, &tracker, &react))
                        .await;
                }
            });
        }
        let pairing = Arc::new(pairing);
        let callback_gate = gate.clone();
        let bot = builder
            .on_qr_code(move |code, valid_for| {
                let gate = callback_gate.clone();
                let pairing = pairing.clone();
                async move { gate.deliver(code, valid_for, pairing).await }
            })
            .build()
            .await
            .map_err(|_| Error::Preparation)?;
        Ok(Self {
            bot,
            callbacks: gate,
        })
    }

    /// Explicitly connect the approved linked device. Stop on true or when
    /// the host drops its shutdown sender, flushing the native SDK first.
    /// An initial stop never starts the SDK. Before reporting [`Health::Stopped`],
    /// cancel outstanding pairing, text and reaction callbacks and wait for
    /// their futures to drop. Hosts own any tasks spawned by those callbacks.
    pub async fn run(self, shutdown: watch::Receiver<bool>, observe: impl FnMut(Health)) {
        self.run_inner(shutdown, observe, false).await;
    }

    /// Like [`Self::run`], also report unchanged observations every second so
    /// a host can expire stale health separately from a reported disconnect.
    pub async fn run_with_health_samples(
        self,
        shutdown: watch::Receiver<bool>,
        observe: impl FnMut(Health),
    ) {
        self.run_inner(shutdown, observe, true).await;
    }

    async fn run_inner(
        self,
        mut shutdown: watch::Receiver<bool>,
        mut observe: impl FnMut(Health),
        sample_health: bool,
    ) {
        if *shutdown.borrow() || shutdown.has_changed().is_err() {
            observe(Health::Stopped);
            return;
        }
        observe(Health::AwaitingConnection);
        let active_callbacks = ActiveCallbacks::new(self.callbacks);
        let client = self.bot.client();
        // Drive the SDK on this task rather than waiting on a detached
        // handshake after the host has requested disconnect.
        {
            let running = self.bot.run();
            tokio::pin!(running);
            let mut ticks = tokio::time::interval(Duration::from_secs(1));
            let mut last = Health::AwaitingConnection;
            loop {
                tokio::select! {
                    biased;
                    result = shutdown.changed() => {
                        if result.is_err() || *shutdown.borrow() {
                            active_callbacks.disable();
                            client.disconnect().await;
                            break;
                        }
                    }
                    () = &mut running => break,
                    _ = ticks.tick() => {
                        let state = if client.is_connected() && client.is_logged_in() {
                            Health::Connected
                        } else {
                            Health::AwaitingConnection
                        };
                        if sample_health || state != last {
                            observe(state);
                            last = state;
                        }
                    }
                }
            }
        }
        // The local run future is dropped before reporting Stopped.
        active_callbacks.stop().await;
        observe(Health::Stopped);
    }
}

// The SDK opens SQLite by pathname rather than an already opened directory
// descriptor. Every ancestor must therefore be controlled by the operator
// or root and resist replacement by unrelated accounts. A root-owned sticky
// temporary directory (such as /tmp) is the exception: sticky-bit entry
// ownership prevents another unprivileged account replacing the next
// checked, trusted entry. This is not isolation from root or the same UID.
#[cfg(unix)]
fn trusted_ancestor(uid: u32, mode: u32, owner: u32) -> bool {
    (uid == 0 || uid == owner) && (mode & 0o022 == 0 || (uid == 0 && mode & 0o1000 != 0))
}

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum StateDirectory {
    Existing,
    Create,
    FreshFixture,
}

#[cfg(unix)]
fn private_database(directory: &Path, setup: StateDirectory) -> Result<PathBuf, Error> {
    use std::{
        fs::{self, DirBuilder, OpenOptions},
        os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        path::Component,
    };

    if directory.as_os_str().is_empty() {
        return Err(Error::InvalidState);
    }
    let directory = if directory.is_absolute() {
        directory.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|_| Error::InvalidState)?
            .join(directory)
    };
    // SQLite's path semantics admit URI options. Only a normal filesystem
    // path should reach the SDK, with no query or fragment interpretation.
    if directory
        .to_str()
        .is_none_or(|path| path.contains(['?', '#', '\0']))
        || directory
            .components()
            .any(|part| part == Component::ParentDir)
    {
        return Err(Error::InvalidState);
    }

    let owner = rustix::process::geteuid().as_raw();
    let mut current = PathBuf::new();
    for part in directory.components() {
        current.push(part.as_os_str());
        let metadata = match fs::symlink_metadata(&current) {
            Err(error)
                if setup != StateDirectory::Existing
                    && error.kind() == std::io::ErrorKind::NotFound =>
            {
                match DirBuilder::new().mode(0o700).create(&current) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(_) => return Err(Error::Storage),
                }
                fs::symlink_metadata(&current)
            }
            result => result,
        }
        .map_err(|_| Error::InvalidState)?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || !trusted_ancestor(metadata.uid(), metadata.mode(), owner)
        {
            return Err(Error::InvalidState);
        }
    }
    let metadata = fs::symlink_metadata(&directory).map_err(|_| Error::InvalidState)?;
    if metadata.uid() != owner || metadata.mode() & 0o777 != 0o700 {
        return Err(Error::InvalidState);
    }

    let check_files = |require_absent: bool| -> Result<(), Error> {
        for name in [
            "whatsapp.db",
            "whatsapp.db-wal",
            "whatsapp.db-shm",
            "whatsapp.db-journal",
            "pairing-qr.svg",
        ] {
            match fs::symlink_metadata(directory.join(name)) {
                Ok(metadata)
                    if !require_absent
                        && metadata.is_file()
                        && metadata.uid() == owner
                        && metadata.nlink() == 1
                        && metadata.mode() & 0o077 == 0 => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err(Error::InvalidState),
            }
        }
        Ok(())
    };
    check_files(setup == StateDirectory::FreshFixture)?;
    let database = directory.join("whatsapp.db");
    match OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&database)
    {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if setup == StateDirectory::FreshFixture {
                return Err(Error::InvalidState);
            }
        }
        Err(_) => return Err(Error::Storage),
    }
    check_files(false)?;
    Ok(database)
}

#[cfg(test)]
mod tests;
