//! Records and enums that cross the FFI boundary, and their conversions.

use mesh_core::{
    ContactRow, ContactState, CoreError, DeliveryStatus, GroupMemberView, GroupRole, GroupState, GroupView, InviteState, MediaMeta, MediaStatus,
    MentionView, MessageBody, MessageId, MessageView, NewMention, Path, Reach, TransferState,
};
use mesh_proto::{ContactCard, Message, SignedContactCard, card_features};

/// Errors Kotlin sees. `msg` is a human-readable English reason.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum MeshError {
    #[error("{msg}")]
    NoIdentity { msg: String },
    /// Nobody could reach this phone yet: it has neither a node nor an onion
    /// address of its own, which it gets the first time it goes online.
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
            CoreError::NoSuchContact | CoreError::NoSuchGroup | CoreError::NoSuchMember | CoreError::NoSuchMessage => {
                Self::NotFound { msg }
            }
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
            | CoreError::NotInGroup
            | CoreError::NotGroupAdmin
            | CoreError::NoGroupSupport
            | CoreError::GroupNeedsUpdate
            | CoreError::GroupFull
            | CoreError::GroupNameTooLong
            | CoreError::GroupEmpty
            | CoreError::CannotRetry(_)
            | CoreError::CannotChange(_)
            | CoreError::NoChangeSupport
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
    /// Not a contact: someone we only share a group with (§5.5.2).
    GroupPeer,
}

impl From<ContactState> for ContactStatus {
    fn from(s: ContactState) -> Self {
        match s {
            ContactState::Request => Self::Request,
            ContactState::Accepted => Self::Accepted,
            ContactState::Blocked => Self::Blocked,
            ContactState::GroupPeer => Self::GroupPeer,
        }
    }
}

/// Where our request to a contact stands whom we added by their code (§6.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum InviteStatus {
    /// Not there yet.
    OnItsWay,
    /// They have it, and may accept it.
    Delivered,
    /// Their code no longer works: somebody else used it, or it is too old.
    Refused,
}

impl From<InviteState> for InviteStatus {
    fn from(s: InviteState) -> Self {
        match s {
            InviteState::OnItsWay => Self::OnItsWay,
            InviteState::Delivered => Self::Delivered,
            InviteState::Refused => Self::Refused,
        }
    }
}

/// How the last envelope to a contact travelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DeliveryPath {
    Direct,
    /// Straight to their phone, through Tor.
    Tor,
    Relay,
    Mailbox,
}

impl From<Path> for DeliveryPath {
    fn from(p: Path) -> Self {
        match p {
            Path::Direct => Self::Direct,
            Path::Tor => Self::Tor,
            Path::Relay => Self::Relay,
            Path::Mailbox => Self::Mailbox,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ContactItem {
    pub id: i64,
    /// The name to show: what the user calls them, or else the one they chose.
    pub display_name: String,
    /// `7KQ2 · M4XD · 9PRA`, from the identity key (screens 4, 7, 8).
    pub short_id: String,
    pub status: ContactStatus,
    pub verified: bool,
    /// Unix seconds.
    pub added_at: u64,
    /// Their app understands groups (`ContactCard.features`), so they can be
    /// invited (§5.5.2).
    pub supports_groups: bool,
    /// It understands reactions, edits, deleting for everyone and timers
    /// (§5.6). Offer none of them otherwise.
    #[uniffi(default = false)]
    pub supports_changes: bool,
    /// We asked them with the code we added them by. `None` once they have
    /// us as a contact too, and for a code that can't ask.
    #[uniffi(default = None)]
    pub invite: Option<InviteStatus>,
    /// They have us as a contact, or asked to. `false` can also mean that we
    /// just haven't heard.
    #[uniffi(default = false)]
    pub has_us: bool,
    /// The name they chose, if the user calls them something else.
    #[uniffi(default = None)]
    pub own_name: Option<String>,
}

fn supports(card: &[u8], feature: u32) -> bool {
    SignedContactCard::decode(card)
        .ok()
        .and_then(|s| ContactCard::decode(s.card.as_slice()).ok())
        .is_some_and(|c| c.features & feature != 0)
}

impl From<&ContactRow> for ContactItem {
    fn from(c: &ContactRow) -> Self {
        Self {
            id: c.id,
            display_name: c.name().to_owned(),
            short_id: short_id(&c.identity_key),
            status: c.state.into(),
            verified: c.verified,
            added_at: c.card_issued_at.max(c.added_at),
            supports_groups: supports(&c.card, card_features::GROUPS),
            supports_changes: supports(&c.card, card_features::CHANGES),
            invite: c.invite.map(Into::into),
            has_us: c.has_us,
            own_name: c.nickname.is_some().then(|| c.display_name.clone()),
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

/// A prepared photo, video or file to send (§8.1 is done in Kotlin).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OutgoingMedia {
    pub path: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub duration_ms: u32,
    /// ≤ 8 KiB WebP, shown before the download finishes; empty for none.
    pub thumbnail: Vec<u8>,
    /// For files. Photos and videos go without: their names say when they
    /// were taken.
    pub file_name: Option<String>,
    /// The message this one answers, if any.
    pub reply_to: Option<String>,
    /// What the user wrote under it.
    #[uniffi(default = None)]
    pub caption: Option<String>,
    /// Whom the caption means, in a group.
    #[uniffi(default = [])]
    pub mentions: Vec<Mention>,
}

impl OutgoingMedia {
    pub(crate) fn meta(&self) -> Result<MediaMeta> {
        let caption = self.caption.as_deref().unwrap_or_default();
        Ok(MediaMeta {
            width: self.width,
            height: self.height,
            duration_ms: self.duration_ms,
            thumbnail: self.thumbnail.clone(),
            file_name: self.file_name.clone().unwrap_or_default(),
            caption: caption.trim().to_owned(),
            mentions: mentions_in(caption, &self.mentions)?,
            reply_to: self.reply_to.as_deref().map(parse_message_id).transpose()?,
        })
    }
}

/// A member our group message means with "@" (§5.5.13): where its text or
/// caption says so, "@" included, counted as Kotlin counts (UTF-16).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Mention {
    /// As in `GroupMemberItem`.
    pub identity_key: String,
    pub start: u32,
    pub end: u32,
}

/// Whom `text` means once it is trimmed, in bytes. One that lies outside of
/// it is left out here or by the core.
pub(crate) fn mentions_in(text: &str, mentions: &[Mention]) -> Result<Vec<NewMention>> {
    let cut = text.len() - text.trim_start().len();
    let byte = |at: u32| {
        let mut units = 0;
        let starts = text.char_indices().map(|(i, c)| {
            units += c.len_utf16();
            (i + c.len_utf8(), units)
        });
        std::iter::once((0, 0)).chain(starts).find(|(_, u)| *u == at as usize)?.0.checked_sub(cut)
    };
    let mut out = Vec::new();
    for m in mentions {
        let identity_key = parse_identity_key(&m.identity_key)?;
        if let (Some(start), Some(end)) = (byte(m.start), byte(m.end)) {
            out.push(NewMention { identity_key, start, end });
        }
    }
    Ok(out)
}

/// Somebody a group message means, and where its text or caption says so,
/// counted as in [`Mention`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MentionItem {
    pub identity_key: String,
    /// 0 for us.
    pub contact: i64,
    pub start: u32,
    pub end: u32,
}

fn mention_items(text: &str, mentions: &[MentionView]) -> Vec<MentionItem> {
    // Once through the text: they are in its order and don't overlap.
    let (mut at, mut units) = (0, 0);
    let mut units = |to: usize| {
        units += text.get(at..to).map_or(0, |s| s.encode_utf16().count()) as u32;
        at = to;
        units
    };
    mentions
        .iter()
        .map(|m| MentionItem { identity_key: hex(&m.identity_key), contact: m.contact, start: units(m.start), end: units(m.end) })
        .collect()
}

/// A photo, video or file message (screens 3, 10).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MediaItem {
    pub mime: String,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub duration_ms: u32,
    /// What the file is called, made safe to show and to save under.
    pub file_name: Option<String>,
    /// A ≤ 8 KiB WebP preview exists; fetch it with `MeshClient::thumbnail`
    /// (P11-a: lists don't carry the bytes, so a reload stays cheap).
    pub has_thumbnail: bool,
    /// Incoming: tap-to-download state. Outgoing: always `Done`.
    pub download: TransferStatus,
    /// Outgoing: copy to the recipient's mailbox, when one was needed.
    pub upload: TransferStatus,
    /// Bytes on this device (download progress).
    pub have_bytes: u64,
    /// Bytes in the recipient's mailbox (upload progress).
    pub uploaded_bytes: u64,
    /// What the sender wrote under it.
    #[uniffi(default = None)]
    pub caption: Option<String>,
}

/// One person's reaction to a message.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ReactionItem {
    /// 0 for ours.
    pub contact: i64,
    /// Their name; empty for ours.
    pub name: String,
    pub emoji: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MessageItem {
    /// 32 lowercase hex characters.
    pub id: String,
    /// The other side of a 1:1 chat, or the author of an incoming group
    /// message. 0 for our own group messages and system lines.
    pub contact: i64,
    pub outgoing: bool,
    /// `None` for media. For a system line, the line itself.
    pub text: Option<String>,
    /// The group this message belongs to, if any (§5.5).
    pub group: Option<i64>,
    /// The author's name, for incoming group messages.
    pub sender_name: Option<String>,
    /// A group system line ("Alice added Bob"), shown centred.
    pub is_system: bool,
    pub is_media: bool,
    pub media: Option<MediaItem>,
    /// The message this one answers. The sender chose it: it may not exist
    /// here, or be in another chat, which the app must not quote.
    pub reply_to: Option<String>,
    pub sent_at_ms: u64,
    pub received_at_ms: Option<u64>,
    pub status: MessageStatus,
    /// Its author deleted it for everyone; nothing of it is left.
    #[uniffi(default = false)]
    pub is_deleted: bool,
    /// Its author changed what it says after sending it.
    #[uniffi(default = false)]
    pub edited: bool,
    /// Oldest first.
    #[uniffi(default = [])]
    pub reactions: Vec<ReactionItem>,
    /// When it disappears from this phone.
    #[uniffi(default = None)]
    pub expires_at_ms: Option<u64>,
    /// Whom a group message means, in the order of its text or caption.
    #[uniffi(default = [])]
    pub mentions: Vec<MentionItem>,
}

impl From<&MessageView> for MessageItem {
    fn from(m: &MessageView) -> Self {
        let (text, media) = match &m.body {
            MessageBody::Text(t) | MessageBody::System(t) => (Some(t.clone()), None),
            MessageBody::Deleted => (None, None),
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
                    file_name: mesh_core::clean_file_name(&x.file_name),
                    has_thumbnail: !x.thumbnail.is_empty(),
                    download: st.download.into(),
                    upload: st.upload.into(),
                    have_bytes: st.have_bytes,
                    uploaded_bytes: st.uploaded_bytes,
                    caption: Some(x.caption.clone()).filter(|c| !c.trim().is_empty()),
                };
                (None, Some(item))
            }
        };
        let words = text.as_deref().or(media.as_ref().and_then(|x| x.caption.as_deref()));
        let mentions = mention_items(words.unwrap_or_default(), &m.mentions);
        Self {
            id: hex(&m.id),
            contact: m.contact,
            outgoing: m.outgoing,
            text,
            group: m.group,
            sender_name: m.sender_name.clone(),
            is_system: matches!(m.body, MessageBody::System(_)),
            is_media: media.is_some(),
            media,
            reply_to: m.reply_to.map(|r| hex(&r)),
            sent_at_ms: m.sent_at_ms,
            received_at_ms: m.received_at_ms,
            status: m.status.into(),
            is_deleted: matches!(m.body, MessageBody::Deleted),
            edited: m.edited,
            reactions: m
                .reactions
                .iter()
                .map(|r| ReactionItem { contact: r.contact, name: r.name.clone(), emoji: r.emoji.clone() })
                .collect(),
            expires_at_ms: m.expires_at_ms,
            mentions,
        }
    }
}

/// Our standing in a group (§5.5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum GroupStatus {
    /// Invited: show the invite, then accept or decline.
    Invited,
    /// Accepted; waiting for the admin to add us.
    Joining,
    Joined,
    Left,
    Removed,
    Declined,
}

impl From<GroupState> for GroupStatus {
    fn from(s: GroupState) -> Self {
        match s {
            GroupState::Invited => Self::Invited,
            GroupState::Joining => Self::Joining,
            GroupState::Joined => Self::Joined,
            GroupState::Left => Self::Left,
            GroupState::Removed => Self::Removed,
            GroupState::Declined => Self::Declined,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum MemberRole {
    Member,
    Admin,
}

impl From<GroupRole> for MemberRole {
    fn from(r: GroupRole) -> Self {
        if r == GroupRole::Admin { Self::Admin } else { Self::Member }
    }
}

impl From<MemberRole> for GroupRole {
    fn from(r: MemberRole) -> Self {
        match r {
            MemberRole::Member => GroupRole::Member,
            MemberRole::Admin => GroupRole::Admin,
        }
    }
}

/// A group, for the chats list and the group info screen.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GroupItem {
    pub id: i64,
    pub name: String,
    pub status: GroupStatus,
    /// Our role; `None` while we aren't a member.
    pub my_role: Option<MemberRole>,
    pub member_count: u32,
    pub muted: bool,
    /// Say so when a message means us, though the group is muted.
    #[uniffi(default = false)]
    pub tell_mentions: bool,
    /// Members disagree about who is in the group (§5.5.3).
    pub out_of_sync: bool,
    pub invited_by: Option<i64>,
    pub unread: u32,
    pub last: Option<MessageItem>,
    /// Every other member's app understands what §5.6 adds. If not, some
    /// still see a message we edit or delete as it was.
    #[uniffi(default = false)]
    pub supports_changes: bool,
}

impl From<&GroupView> for GroupItem {
    fn from(g: &GroupView) -> Self {
        Self {
            id: g.id,
            name: g.name.clone(),
            status: g.state.into(),
            my_role: g.role.map(Into::into),
            member_count: g.member_count,
            muted: g.muted,
            tell_mentions: g.tell_mentions,
            out_of_sync: g.out_of_sync,
            invited_by: g.invited_by,
            unread: g.unread,
            last: g.last_message.as_ref().map(MessageItem::from),
            supports_changes: g.supports_changes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GroupMemberItem {
    /// 64 lowercase hex characters; pass back to remove or change role.
    pub identity_key: String,
    pub short_id: String,
    pub contact: Option<i64>,
    pub display_name: String,
    pub role: MemberRole,
    /// An accepted contact; otherwise show "not a contact" (unless `is_me`).
    pub is_contact: bool,
    pub is_me: bool,
    /// Who passes our messages on to them, as our phones can't reach each
    /// other (§5.5.7).
    #[uniffi(default = None)]
    pub through: Option<String>,
    /// They don't get our messages: nobody in the group can pass them on.
    /// That ends once one of us has the other as a contact.
    #[uniffi(default = false)]
    pub cut_off: bool,
    /// The name they chose, if the user calls them something else. Only this
    /// one may go into a message (§5.5.13).
    #[uniffi(default = None)]
    pub own_name: Option<String>,
}

impl From<&GroupMemberView> for GroupMemberItem {
    fn from(m: &GroupMemberView) -> Self {
        Self {
            identity_key: hex(&m.identity_key),
            short_id: short_id(&m.identity_key),
            contact: m.contact,
            display_name: m.display_name.clone(),
            role: m.role.into(),
            is_contact: m.is_contact,
            is_me: m.is_me,
            through: match &m.reach {
                Reach::Through(name) => Some(name.clone()),
                Reach::Direct | Reach::Nobody => None,
            },
            cut_off: m.reach == Reach::Nobody,
            own_name: m.own_name.clone(),
        }
    }
}

/// One member's status for one of our group messages (the info sheet).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MemberReceipt {
    pub contact: i64,
    pub display_name: String,
    pub status: MessageStatus,
}

/// Text typed in a chat and not sent yet.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DraftItem {
    /// A contact, or a group's id negated.
    pub chat: i64,
    pub text: String,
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

/// A node a contact offers in their card (P12-c).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OfferedNodeItem {
    pub addr: String,
    /// A server or dedicated phone; otherwise a helper phone that comes and goes.
    pub always_on: bool,
    /// Our node row when we use it; stop with `remove_node`.
    pub node_id: Option<i64>,
}

impl From<&mesh_core::OfferedNode> for OfferedNodeItem {
    fn from(o: &mesh_core::OfferedNode) -> Self {
        Self {
            addr: o.addr.clone(),
            always_on: o.availability == mesh_proto::availability::ALWAYS_ON,
            node_id: o.node_id,
        }
    }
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
    /// Shipped with the app (P12-a): always on, used last.
    Default,
}

impl From<mesh_core::NodeKind> for NodeKind {
    fn from(k: mesh_core::NodeKind) -> Self {
        match k {
            mesh_core::NodeKind::Added => Self::Added,
            mesh_core::NodeKind::Paired => Self::Paired,
            mesh_core::NodeKind::Contact => Self::Contact,
            mesh_core::NodeKind::Own => Self::Own,
            mesh_core::NodeKind::Default => Self::Default,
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
    /// `tor`: contacts can also reach it through Tor, if the app supports it.
    Helper { tor: bool },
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

/// Whether contacts can reach the helper, or our own phone, through Tor
/// (docs/TOR_PLAN.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TorState {
    /// Connecting to the Tor network, or publishing our address there.
    Starting,
    Reachable,
    /// It was reachable and is publishing our address anew. Contacts most
    /// likely still get in through what it published before.
    Renewing,
    /// Tor gets nowhere: the network most likely blocks it.
    Unavailable,
    /// Tor could not start on this phone.
    Failed,
}

/// The helper's side of Tor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct TorInfo {
    pub state: TorState,
    /// Sent and received since the node started, Tor's own upkeep included.
    pub bytes: u64,
}

impl From<mesh_net::TorStatus> for TorInfo {
    fn from(s: mesh_net::TorStatus) -> Self {
        let state = match s.state {
            mesh_net::TorState::Starting => TorState::Starting,
            mesh_net::TorState::Reachable => TorState::Reachable,
            mesh_net::TorState::Renewing => TorState::Renewing,
            mesh_net::TorState::Unavailable => TorState::Unavailable,
            mesh_net::TorState::Failed => TorState::Failed,
        };
        Self { state, bytes: s.bytes }
    }
}

/// The node running on this phone, if any.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LocalNode {
    pub mode: NodeMode,
    pub peer_id: String,
    pub info: NodeInfo,
    /// `None` unless it runs as a helper with Tor on.
    pub tor: Option<TorInfo>,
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

/// This phone's own helper node, when it is one of our nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum HelperState {
    /// Not running: it waits for the charger, say, or was switched off.
    Off,
    /// Running, but contacts on other networks can't connect to it.
    Running,
    /// Contacts can leave messages on it from other networks: at a public
    /// address, through a relay, or through Tor.
    Reachable,
}

/// The connection strip on the chats list (screen 2).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ConnectionInfo {
    /// Networking is running (an identity exists and `start` was called).
    pub online: bool,
    /// Enabled nodes on other devices, and how many of them we have a
    /// connection to.
    pub nodes: u32,
    pub nodes_connected: u32,
    /// Our own helper, apart from `nodes`: reaching a node on this very phone
    /// doesn't mean that we are connected to anything. `None` if we have none.
    pub helper: Option<HelperState>,
    /// Relay reservations held, so contacts can reach us behind NAT.
    pub relays: u32,
    /// Another device confirmed a public address of ours (AutoNAT): direct
    /// connections can work. This phone's own helper doesn't count.
    pub direct: bool,
    /// Whether our contacts can reach this phone through Tor, with no node
    /// in between. `None` while that is off.
    pub tor: Option<TorState>,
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

/// A 32-byte identity key from 64 hex characters.
pub(crate) fn parse_identity_key(s: &str) -> Result<[u8; 32]> {
    let s = s.trim();
    if s.len() != 64 || !s.is_ascii() {
        return Err(MeshError::invalid("identity key must be 64 hex characters"));
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| MeshError::invalid("identity key is not hex"))?;
    }
    Ok(out)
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

    /// Kotlin counts an emoji as two and "ë" as one; the core counts bytes,
    /// in the trimmed text.
    #[test]
    fn mentions_go_there_and_back() {
        let text = "  🎉 @Zoë 🎉 @Bob  ";
        let units: Vec<u16> = text.encode_utf16().collect();
        let place = |s: &str| {
            let s: Vec<u16> = s.encode_utf16().collect();
            let at = units.windows(s.len()).position(|w| w == s).unwrap();
            (at as u32, (at + s.len()) as u32)
        };
        let of = |key: u8, (start, end)| Mention { identity_key: hex(&[key; 32]), start, end };
        let ours = [of(1, place("@Zoë")), of(2, place("@Bob"))];
        let core = mentions_in(text, &ours).unwrap();
        let trimmed = text.trim();
        assert_eq!(core.iter().map(|m| &trimmed[m.start..m.end]).collect::<Vec<_>>(), ["@Zoë", "@Bob"]);
        let views: Vec<_> = core
            .iter()
            .map(|m| MentionView { identity_key: m.identity_key, contact: 5, start: m.start, end: m.end })
            .collect();
        let shown: Vec<_> = mention_items(trimmed, &views).iter().map(|m| (m.start + 2, m.end + 2)).collect();
        assert_eq!(shown, [place("@Zoë"), place("@Bob")], "two spaces were trimmed");
        // Inside an emoji, past the end, or in what was trimmed.
        for (start, end) in [(3, 5), (5, 99), (0, 4)] {
            assert_eq!(mentions_in(text, &[of(1, (start, end))]).unwrap(), [], "{start} {end}");
        }
        assert!(mentions_in(text, &[Mention { identity_key: "zz".into(), start: 0, end: 1 }]).is_err());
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
