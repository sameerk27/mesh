//! Records and enums that cross the FFI boundary, and their conversions.

use mesh_core::{
    ContactRow, ContactState, CoreError, DeliveryStatus, MediaStatus, MessageBody, MessageId, MessageView, Path, TransferState,
};

/// Errors Kotlin sees. `msg` is a human-readable English reason.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum MeshError {
    #[error("{msg}")]
    NoIdentity { msg: String },
    /// A contact card needs at least one community node (mailbox).
    #[error("{msg}")]
    NoNode { msg: String },
    #[error("{msg}")]
    InvalidInput { msg: String },
    #[error("{msg}")]
    NotFound { msg: String },
    #[error("{msg}")]
    Network { msg: String },
    #[error("{msg}")]
    Storage { msg: String },
    #[error("{msg}")]
    Internal { msg: String },
}

impl MeshError {
    pub(crate) fn invalid(msg: impl Into<String>) -> Self {
        Self::InvalidInput { msg: msg.into() }
    }

    pub(crate) fn internal(msg: impl Into<String>) -> Self {
        Self::Internal { msg: msg.into() }
    }
}

impl From<CoreError> for MeshError {
    fn from(e: CoreError) -> Self {
        let msg = e.to_string();
        match e {
            CoreError::NoIdentity => Self::NoIdentity { msg },
            CoreError::NoMailboxNode => Self::NoNode { msg },
            CoreError::NoSuchContact => Self::NotFound { msg },
            CoreError::Store(_) | CoreError::Io(_) => Self::Storage { msg },
            CoreError::NotMedia => Self::NotFound { msg },
            CoreError::Net(_) => Self::Network { msg },
            CoreError::Config(_) => Self::Internal { msg },
            CoreError::ContactNotAccepted
            | CoreError::ContactBlocked
            | CoreError::OwnCard
            | CoreError::NameTooLong
            | CoreError::MediaTooLarge
            | CoreError::MediaIncomplete
            | CoreError::BadPushEndpoint
            | CoreError::Rejected(_)
            | CoreError::Crypto(_)
            | CoreError::Decode(_) => Self::InvalidInput { msg },
        }
    }
}

pub type Result<T, E = MeshError> = std::result::Result<T, E>;

/// Delivery status (§6.4): queued → sent | mailbox → delivered → read, or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum MessageStatus {
    Queued,
    /// Waiting in the recipient's mailbox; their phone hasn't fetched it yet.
    Mailbox,
    Sent,
    Delivered,
    Read,
    Failed,
}

impl From<DeliveryStatus> for MessageStatus {
    fn from(s: DeliveryStatus) -> Self {
        match s {
            DeliveryStatus::Queued => Self::Queued,
            DeliveryStatus::Mailbox => Self::Mailbox,
            DeliveryStatus::Sent => Self::Sent,
            DeliveryStatus::Delivered => Self::Delivered,
            DeliveryStatus::Read => Self::Read,
            DeliveryStatus::Failed => Self::Failed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ContactStatus {
    /// Arrived by link/intro; hidden until accepted (screen 8).
    Request,
    Accepted,
    Blocked,
}

impl From<ContactState> for ContactStatus {
    fn from(s: ContactState) -> Self {
        match s {
            ContactState::Request => Self::Request,
            ContactState::Accepted => Self::Accepted,
            ContactState::Blocked => Self::Blocked,
        }
    }
}

/// How the last envelope to a contact travelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DeliveryPath {
    Direct,
    Relay,
    Mailbox,
}

impl From<Path> for DeliveryPath {
    fn from(p: Path) -> Self {
        match p {
            Path::Direct => Self::Direct,
            Path::Relay => Self::Relay,
            Path::Mailbox => Self::Mailbox,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ContactItem {
    pub id: i64,
    pub display_name: String,
    /// `7KQ2 · M4XD · 9PRA`, from the identity key (screens 4, 7, 8).
    pub short_id: String,
    pub status: ContactStatus,
    pub verified: bool,
    /// Unix seconds.
    pub added_at: u64,
}

impl From<&ContactRow> for ContactItem {
    fn from(c: &ContactRow) -> Self {
        Self {
            id: c.id,
            display_name: c.display_name.clone(),
            short_id: short_id(&c.identity_key),
            status: c.state.into(),
            verified: c.verified,
            added_at: c.card_issued_at.max(c.added_at),
        }
    }
}

/// One direction of a media transfer (§8.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TransferStatus {
    /// Download: not asked for yet (tap to download). Upload: not needed.
    Idle,
    /// Moving, or waiting to retry.
    Pending,
    Done,
    Failed,
}

impl From<TransferState> for TransferStatus {
    fn from(s: TransferState) -> Self {
        match s {
            TransferState::Idle => Self::Idle,
            TransferState::Pending => Self::Pending,
            TransferState::Done => Self::Done,
            TransferState::Failed => Self::Failed,
        }
    }
}

/// A photo, video or file message (screens 3, 10).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MediaItem {
    pub mime: String,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub duration_ms: u32,
    /// ≤ 8 KiB WebP; may be empty.
    pub thumbnail: Vec<u8>,
    /// Incoming: tap-to-download state. Outgoing: always `Done`.
    pub download: TransferStatus,
    /// Outgoing: copy to the recipient's mailbox, when one was needed.
    pub upload: TransferStatus,
    /// Bytes on this device (download progress).
    pub have_bytes: u64,
    /// Bytes in the recipient's mailbox (upload progress).
    pub uploaded_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MessageItem {
    /// 32 lowercase hex characters.
    pub id: String,
    pub contact: i64,
    pub outgoing: bool,
    /// `None` for media.
    pub text: Option<String>,
    pub is_media: bool,
    pub media: Option<MediaItem>,
    pub sent_at_ms: u64,
    pub received_at_ms: Option<u64>,
    pub status: MessageStatus,
}

impl From<&MessageView> for MessageItem {
    fn from(m: &MessageView) -> Self {
        let (text, media) = match &m.body {
            MessageBody::Text(t) => (Some(t.clone()), None),
            MessageBody::Media(x) => {
                let st = m.media.unwrap_or(MediaStatus {
                    download: TransferState::Idle,
                    upload: TransferState::Idle,
                    have_bytes: 0,
                    uploaded_bytes: 0,
                    total_bytes: x.plaintext_size,
                });
                let item = MediaItem {
                    mime: x.mime.clone(),
                    size: x.plaintext_size,
                    width: x.width,
                    height: x.height,
                    duration_ms: x.duration_ms,
                    thumbnail: x.thumbnail.clone(),
                    download: st.download.into(),
                    upload: st.upload.into(),
                    have_bytes: st.have_bytes,
                    uploaded_bytes: st.uploaded_bytes,
                };
                (None, Some(item))
            }
        };
        Self {
            id: hex(&m.id),
            contact: m.contact,
            outgoing: m.outgoing,
            text,
            is_media: media.is_some(),
            media,
            sent_at_ms: m.sent_at_ms,
            received_at_ms: m.received_at_ms,
            status: m.status.into(),
        }
    }
}

/// One row of the chats list (screen 2).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ChatSummary {
    pub contact: ContactItem,
    pub last: Option<MessageItem>,
    pub unread: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NodeItem {
    pub id: i64,
    pub addr: String,
    pub enabled: bool,
    pub kind: NodeKind,
    /// A server or dedicated phone, rather than a helper phone (§7.6.6).
    pub always_on: bool,
}

/// Where a node in our list came from (§7.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NodeKind {
    /// Added by hand or shipped with the app.
    Added,
    /// Our own spare phone, paired with its QR; we can manage it.
    Paired,
    /// A node from a contact's card.
    Contact,
    /// The helper node on this phone.
    Own,
}

impl From<mesh_core::NodeKind> for NodeKind {
    fn from(k: mesh_core::NodeKind) -> Self {
        match k {
            mesh_core::NodeKind::Added => Self::Added,
            mesh_core::NodeKind::Paired => Self::Paired,
            mesh_core::NodeKind::Contact => Self::Contact,
            mesh_core::NodeKind::Own => Self::Own,
        }
    }
}

impl From<&mesh_core::NodeRow> for NodeItem {
    fn from(n: &mesh_core::NodeRow) -> Self {
        Self { id: n.id, addr: n.addr.clone(), enabled: n.enabled, kind: n.kind.into(), always_on: n.always_on() }
    }
}

/// How this phone runs a node (§7.6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NodeMode {
    /// Everyday phone, only while charging on unmetered Wi-Fi; serves our contacts.
    Helper,
    /// A spare phone that is only a node, with this much storage for others.
    Dedicated { storage_mib: u64 },
}

/// Whether others can dial a node (§7.6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Reachability {
    /// Still finding out.
    Unknown,
    /// Public IPv6 or a port mapped on the router: mailbox, relay and DHT.
    Public,
    /// Behind NAT with no mapping: mailbox only, through a relay.
    Unreachable,
}

/// Who may keep a mailbox on a node (§7.6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NodeScope {
    /// The owner's contacts only.
    Friends,
    /// Anyone, within the node's limits.
    Open,
}

impl From<mesh_proto::NodeScope> for NodeScope {
    fn from(s: mesh_proto::NodeScope) -> Self {
        if s == mesh_proto::NodeScope::Open { Self::Open } else { Self::Friends }
    }
}

impl From<NodeScope> for mesh_proto::NodeScope {
    fn from(s: NodeScope) -> Self {
        match s {
            NodeScope::Friends => Self::Friends,
            NodeScope::Open => Self::Open,
        }
    }
}

impl From<mesh_proto::Reachability> for Reachability {
    fn from(r: mesh_proto::Reachability) -> Self {
        match r {
            mesh_proto::Reachability::Public => Self::Public,
            mesh_proto::Reachability::Unreachable => Self::Unreachable,
            mesh_proto::Reachability::Unknown => Self::Unknown,
        }
    }
}

/// What a node reports about itself: the node on this phone, or one we
/// paired (the status screen and screen 6).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NodeInfo {
    pub reachability: Reachability,
    pub scope: NodeScope,
    /// Mailbox accounts held for others.
    pub accounts: u32,
    pub storage_used: u64,
    pub storage_total: u64,
    pub uptime_secs: u64,
    /// Contacts allowed to use it.
    pub allowlisted: u32,
    /// Phones that manage it (0 until paired).
    pub admins: u32,
    pub addrs: Vec<String>,
}

impl From<mesh_proto::NodeStats> for NodeInfo {
    fn from(s: mesh_proto::NodeStats) -> Self {
        Self {
            reachability: s.reachability().into(),
            scope: s.scope().into(),
            accounts: s.accounts,
            storage_used: s.storage_used,
            storage_total: s.storage_total,
            uptime_secs: s.uptime_secs,
            allowlisted: s.allowlisted,
            admins: s.admins,
            addrs: s.addrs,
        }
    }
}

/// The node running on this phone, if any.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LocalNode {
    pub mode: NodeMode,
    pub peer_id: String,
    pub info: NodeInfo,
    /// `MESHNODE2:` pairing QR while nobody manages the node (dedicated mode).
    pub pairing_code: Option<String>,
    /// `MESHNODE1:` code, for apps that can't pair: adds it in `open` scope.
    pub node_code: String,
}

/// One community node with live state, for the Network screen (screen 6).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NodeStatus {
    pub id: i64,
    pub addr: String,
    pub enabled: bool,
    /// An open connection right now.
    pub connected: bool,
    /// That connection goes through a relay rather than straight to the node.
    pub relayed: bool,
    /// Our mailbox account on it is registered.
    pub mailbox: bool,
    /// It confirmed push wake-ups for us (§7.5).
    pub push: bool,
    /// Inboxes we hold there (one per contact, §7.2).
    pub inboxes: u32,
    pub kind: NodeKind,
    /// A server or dedicated phone, rather than a helper phone (§7.6.6).
    pub always_on: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MyIdentity {
    pub display_name: String,
    pub short_id: String,
}

/// The connection strip on the chats list (screen 2).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ConnectionInfo {
    /// Networking is running (an identity exists and `start` was called).
    pub online: bool,
    pub nodes: u32,
    pub nodes_connected: u32,
    /// Relay reservations held, so contacts can reach us behind NAT.
    pub relays: u32,
    /// AutoNAT confirmed a public address: direct connections can work.
    pub direct: bool,
    /// Envelopes waiting to leave.
    pub outbox: u64,
}

/// Push wake-up state (§7.5) for the "Staying reachable" screen (13).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PushStatus {
    /// The endpoint our distributor gave us, if push is set up.
    pub endpoint: Option<String>,
    /// Enabled mailbox nodes.
    pub nodes: u32,
    /// Nodes that confirmed they will push the endpoint.
    pub nodes_pushing: u32,
    /// Nodes still to be told about a changed endpoint.
    pub nodes_pending: u32,
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(crate) fn parse_message_id(s: &str) -> Result<MessageId> {
    let s = s.trim();
    if s.len() != 32 || !s.is_ascii() {
        return Err(MeshError::invalid("message id must be 32 hex characters"));
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| MeshError::invalid("message id is not hex"))?;
    }
    Ok(out)
}

/// A short, human-comparable ID: 12 base32 characters of BLAKE3(IK), in
/// groups of four. Display only; the safety number (§4.3) is what verifies.
pub fn short_id(identity_key: &[u8; 32]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let h = blake3::hash(identity_key);
    let mut bits: u64 = u64::from_be_bytes(h.as_bytes()[..8].try_into().expect("8 bytes"));
    let mut chars = Vec::with_capacity(12);
    for _ in 0..12 {
        chars.push(ALPHABET[(bits >> 59) as usize] as char);
        bits <<= 5;
    }
    let s: String = chars.into_iter().collect();
    format!("{} · {} · {}", &s[0..4], &s[4..8], &s[8..12])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_id_round_trips() {
        let id: MessageId = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0xa, 0xb, 0xc, 0xd, 0xe, 0xff];
        let s = hex(&id);
        assert_eq!(s, "000102030405060708090a0b0c0d0eff");
        assert_eq!(parse_message_id(&s).unwrap(), id);
        assert!(parse_message_id("00").is_err());
        assert!(parse_message_id(&"zz".repeat(16)).is_err());
    }

    #[test]
    fn short_id_is_stable_and_grouped() {
        let a = short_id(&[7; 32]);
        assert_eq!(a, short_id(&[7; 32]));
        assert_ne!(a, short_id(&[8; 32]));
        let parts: Vec<_> = a.split(" · ").collect();
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.len() == 4 && p.chars().all(|c| c.is_ascii_uppercase() || ('2'..='7').contains(&c))));
    }
}
