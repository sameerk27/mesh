//! Row types and the persisted enums.

use zeroize::{Zeroize, ZeroizeOnDrop};

/// Local row ID of a contact.
pub type ContactId = i64;
/// `Payload.message_id` (§5.3).
pub type MessageId = [u8; 16];
/// A position in a conversation's display order: `(sent_at_ms, id)` (§5.3).
pub type MessageCursor = (u64, MessageId);
/// `(inbox_id, node_id, bound contact)` of one of our inboxes (§7.2).
pub type InboxRow = ([u8; 32], i64, Option<ContactId>);

macro_rules! int_enum {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $v:ident = $n:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($(#[$vm])* $v = $n),+ }

        impl $name {
            /// Value stored in the database.
            pub fn code(self) -> i64 { self as i64 }

            /// Parse a stored value.
            pub fn from_code(code: i64) -> Option<Self> {
                match code { $($n => Some(Self::$v),)+ _ => None }
            }
        }
    };
}

int_enum!(
    /// Where a contact stands with us (§4.2, §7.2).
    ContactState {
        /// Arrived by `ContactIntro`; nothing is shown until the user accepts.
        Request = 0,
        Accepted = 1,
        Blocked = 2,
        /// Not a contact: someone we reach only because we share a group
        /// (§5.5.2). Not listed, not on phone-node allowlists.
        GroupPeer = 3,
    }
);

int_enum!(
    /// What a message row holds.
    MessageKind {
        Text = 1,
        Media = 2,
        /// A system line ("Alice added Bob"), UTF-8 text made here.
        System = 3,
        /// Its author deleted it for everyone (§5.6); the body is empty.
        Deleted = 4,
    }
);

int_enum!(
    /// Where one direction of a media transfer stands (§8.3).
    TransferState {
        /// Not asked for (download not yet wanted / upload not needed).
        Idle = 0,
        /// Wanted: the media worker keeps trying, resuming where it stopped.
        Pending = 1,
        Done = 2,
        /// Gave up (the file is corrupt, or the mailbox refused it for good).
        Failed = 3,
    }
);

/// Transfer state of one media message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRow {
    pub message_id: MessageId,
    pub contact_id: Option<ContactId>,
    pub outgoing: bool,
    pub download: TransferState,
    pub upload: TransferState,
    pub attempts: u32,
    pub next_attempt_ms: u64,
    pub last_error: Option<String>,
}

/// How much of a media message's ciphertext is here (or uploaded).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChunkProgress {
    pub total: u32,
    /// Chunks whose bytes we hold.
    pub have: u32,
    /// Chunks already in the recipient's mailbox (outgoing only).
    pub uploaded: u32,
}

int_enum!(
    /// Which receipt we owe a contact.
    ReceiptKind {
        Delivered = 1,
        Read = 2,
    }
);

int_enum!(
    /// Delivery status of a message (§6.4, §10.1).
    ///
    /// Outgoing: `Queued → Sent | Mailbox → Delivered → Read`, or `Queued →
    /// Failed`. Transport ACKs give `Sent`/`Mailbox`; only a `Receipt` gives
    /// `Delivered`/`Read`. Incoming messages are stored as `Delivered` and move
    /// to `Read` locally.
    DeliveryStatus {
        Queued = 0,
        /// Deposited at the recipient's mailbox; not yet on their phone.
        Mailbox = 1,
        /// Handed directly to the recipient's device.
        Sent = 2,
        Delivered = 3,
        Read = 4,
        Failed = 5,
    }
);

impl DeliveryStatus {
    fn rank(self) -> u8 {
        match self {
            Self::Queued | Self::Failed => 0,
            Self::Mailbox => 1,
            Self::Sent => 2,
            Self::Delivered => 3,
            Self::Read => 4,
        }
    }

    /// Whether moving from `self` to `to` is allowed. Status only moves
    /// forward, so a late transport ACK never overwrites a receipt, and
    /// `Failed` is reachable only from `Queued`. A receipt still wins over
    /// `Failed`: the message got there after all.
    pub fn can_advance_to(self, to: Self) -> bool {
        match to {
            Self::Failed => self == Self::Queued,
            _ => to.rank() > self.rank(),
        }
    }
}

/// The local identity. Secrets are wiped when the row is dropped.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct IdentityRow {
    pub ik_secret: [u8; 32],
    pub dk_secret: [u8; 32],
    pub olm_account: String,
    pub fallback_key: [u8; 32],
    pub pickle_key: [u8; 32],
    pub locator_secret: [u8; 32],
    pub display_name: String,
    pub created_at: u64,
}

impl std::fmt::Debug for IdentityRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityRow")
            .field("display_name", &self.display_name)
            .field("created_at", &self.created_at)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactRow {
    pub id: ContactId,
    pub identity_key: [u8; 32],
    /// The name in their card. To show it, see [`ContactRow::name`].
    pub display_name: String,
    /// Serialized `SignedContactCard`.
    pub card: Vec<u8>,
    pub card_issued_at: u64,
    pub state: ContactState,
    pub verified: bool,
    pub added_at: u64,
    /// The pass in the code we added them by (§6.7), until we hear from them.
    pub invite: Option<InviteState>,
    /// We have heard from them that they have us as a contact, or that they
    /// ask to. `false` can also mean that we just don't know.
    pub has_us: bool,
    /// What the user calls them, if not by `display_name`.
    pub nickname: Option<String>,
}

impl ContactRow {
    /// The name to show on this phone. For nothing that is sent: what the user
    /// calls somebody is nobody else's business.
    pub fn name(&self) -> &str {
        self.nickname.as_deref().unwrap_or(&self.display_name)
    }
}

/// An invite pass we gave out (§6.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitePass {
    /// Hash of the envelope that came with it.
    pub used_by: Option<[u8; 32]>,
}

/// What became of the invite pass in a contact's code (§6.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteState {
    /// Our request hasn't reached them yet.
    OnItsWay,
    /// They have it. Our contacts get their card when they accept.
    Delivered,
    /// The pass was used by somebody else, or is over.
    Refused,
}

impl InviteState {
    pub(crate) fn code(self) -> i64 {
        match self {
            Self::OnItsWay => 1,
            Self::Delivered => 2,
            Self::Refused => 3,
        }
    }

    pub(crate) fn from_code(code: i64) -> Option<Self> {
        [Self::OnItsWay, Self::Delivered, Self::Refused].into_iter().find(|s| s.code() == code)
    }
}

/// The invite pass from a contact's code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteRow {
    pub pass: [u8; 16],
    pub ends_ms: u64,
    pub state: InviteState,
    /// The outbox entry with our request, which the pass is for.
    pub request: Option<i64>,
}

/// Fields for a new contact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewContact {
    pub identity_key: [u8; 32],
    pub display_name: String,
    pub card: Vec<u8>,
    pub card_issued_at: u64,
    pub state: ContactState,
    pub added_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    pub session_id: String,
    pub contact_id: ContactId,
    pub pickle: String,
    pub last_used_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRow {
    pub id: MessageId,
    /// The other side of a 1:1 chat, or the author of an incoming group
    /// message. `None` for our own group messages and system lines.
    pub contact_id: Option<ContactId>,
    pub outgoing: bool,
    pub kind: MessageKind,
    pub body: Vec<u8>,
    pub reply_to: Option<MessageId>,
    pub sent_at_ms: u64,
    pub received_at_ms: Option<u64>,
    pub status: DeliveryStatus,
    /// Set for messages in a group conversation (§5.5).
    pub group: Option<GroupRef>,
    /// When its author last changed what it says (§5.6).
    pub edited_at_ms: Option<u64>,
    /// When it disappears from this phone (§5.6).
    pub expires_at_ms: Option<u64>,
    /// Whom a group message means (§5.5.13): serialized `Mentions`, empty if nobody.
    pub mentions: Vec<u8>,
}

/// One person's reaction to a message; `contact` is [`crate::US`] for ours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionRow {
    pub contact: ContactId,
    pub emoji: String,
}

/// A change to a message that isn't here (yet), see [`crate::Db::hold_change`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldChange {
    pub message_id: MessageId,
    /// Who made it.
    pub contact: ContactId,
    pub group: Option<GroupRef>,
    pub sent_at_ms: u64,
    /// Serialized `Payload`.
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxRow {
    pub seq: i64,
    pub contact_id: ContactId,
    pub message_id: Option<MessageId>,
    /// Serialized `Envelope`, already sealed.
    pub envelope: Vec<u8>,
    pub attempts: u32,
    pub next_attempt_ms: u64,
    pub created_ms: u64,
    pub last_error: Option<String>,
    /// It also waits at an intermittent mailbox (§7.6.6), so we only try them
    /// directly. It holds up nothing behind it.
    pub held: bool,
    /// A member who passes it on has a copy, or is about to get one
    /// ([`crate::Db::push_copy`]). It holds up nothing behind it either.
    pub copied: bool,
    /// Group traffic: deposit in the member's inbox for this group (§5.5.7).
    pub group: Option<GroupRef>,
    /// Our card, which has changed since: the new one goes out once this one
    /// has left ([`crate::Db::card_changed`]).
    pub outdated: bool,
    /// A copy that `contact_id` passes on; it is for this member (§5.5.7).
    pub member: Option<ContactId>,
    /// We pass this on; this contact gave it to us.
    pub passed_from: Option<ContactId>,
    /// The entry this is a copy of ([`crate::Db::push_copy`]).
    pub copy_of: Option<i64>,
    /// When we pass this on: how many others may still do so after us.
    pub hops: u32,
}

impl OutboxRow {
    /// Whom it is for in the end: not always who gets it next.
    pub fn recipient(&self) -> ContactId {
        self.member.unwrap_or(self.contact_id)
    }
}

/// What waits for one member of a group, from us or from one contact who
/// asked us to pass it on (§5.5.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GroupLine {
    pub member: ContactId,
    pub group: GroupRef,
    pub passed_from: Option<ContactId>,
}

/// Our account on one mailbox node (§7.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxAccountRow {
    pub node_id: i64,
    /// Every address of the node, in the order to try them.
    pub addrs: Vec<String>,
    pub mok_secret: [u8; 32],
    pub registered: bool,
    /// The node confirmed it pushes our endpoint (§7.5).
    pub push: bool,
}

/// Where an inbox stands with its node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxSync {
    /// Handed out in a card; the node has not been told yet.
    CreatePending,
    Created,
    /// The contact was blocked; delete it on the node, then locally.
    DeletePending,
}

impl InboxSync {
    pub fn code(self) -> i64 {
        match self {
            Self::CreatePending => 0,
            Self::Created => 1,
            Self::DeletePending => 2,
        }
    }

    pub fn from_code(c: i64) -> Option<Self> {
        Some(match c {
            0 => Self::CreatePending,
            1 => Self::Created,
            2 => Self::DeletePending,
            _ => return None,
        })
    }
}

/// Where a node in our list came from (§7.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NodeKind {
    /// Added by hand (`MESHNODE1:`) or shipped with the app: usually a server.
    #[default]
    Added,
    /// Our own dedicated phone node, paired with `MESHNODE2:`; we administer it.
    Paired,
    /// A node from a contact's card; it may be `friends`-scoped.
    Contact,
    /// The helper node on this phone (§7.6.1): listed in our cards so our
    /// contacts can take it as a mailbox.
    Own,
    /// Shipped with the app (P12-a): always on, open to anyone. Used last,
    /// so a fresh install works and nobody depends on it once they have
    /// nodes of their own or their contacts'.
    Default,
}

impl NodeKind {
    pub fn code(self) -> i64 {
        match self {
            Self::Added => 0,
            Self::Paired => 1,
            Self::Contact => 2,
            Self::Own => 3,
            Self::Default => 4,
        }
    }

    pub fn from_code(c: i64) -> Self {
        match c {
            1 => Self::Paired,
            2 => Self::Contact,
            3 => Self::Own,
            4 => Self::Default,
            _ => Self::Added,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRow {
    pub id: i64,
    pub addr: String,
    /// Addresses to try after `addr`, in order: of our own helper, or of a
    /// contact's whose card has several.
    pub more_addrs: Vec<String>,
    pub enabled: bool,
    pub added_at: u64,
    pub kind: NodeKind,
    /// `MailboxRef.availability` (§7.6.6): 0 unknown, 1 always-on, 2 intermittent.
    pub availability: u32,
    /// Mailbox syncs that reached the node, and that didn't.
    pub ok_count: u32,
    pub fail_count: u32,
    /// Unix seconds of the last sync that reached it; 0 if never.
    pub last_ok: u64,
}

impl NodeRow {
    /// Every address, in the order to try them (`MailboxRef.node_addrs`).
    pub fn addrs(&self) -> Vec<String> {
        std::iter::once(&self.addr).chain(&self.more_addrs).cloned().collect()
    }

    /// Share of recent syncs that reached the node, with a neutral prior so
    /// a new node isn't ranked first or last on one result.
    pub fn uptime(&self) -> f64 {
        (f64::from(self.ok_count) + 1.0) / (f64::from(self.ok_count + self.fail_count) + 2.0)
    }

    /// Servers and dedicated phones count as always-on; nodes added by hand
    /// are assumed to be servers.
    pub fn always_on(&self) -> bool {
        self.availability == 1 || (self.availability == 0 && self.kind == NodeKind::Added)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DeliveryStatus::*;

    #[test]
    fn status_only_moves_forward() {
        let all = [Queued, Mailbox, Sent, Delivered, Read, Failed];
        for s in all {
            assert_eq!(DeliveryStatus::from_code(s.code()), Some(s));
            assert!(!s.can_advance_to(s));
        }
        assert!(Queued.can_advance_to(Sent));
        assert!(Queued.can_advance_to(Mailbox));
        assert!(Queued.can_advance_to(Delivered)); // receipt before the ACK
        assert!(Queued.can_advance_to(Failed));
        assert!(Mailbox.can_advance_to(Delivered));
        assert!(Delivered.can_advance_to(Read));
        assert!(Failed.can_advance_to(Delivered));
        assert!(!Sent.can_advance_to(Mailbox));
        assert!(!Delivered.can_advance_to(Sent));
        assert!(!Read.can_advance_to(Delivered));
        assert!(!Sent.can_advance_to(Failed));
        assert!(!Failed.can_advance_to(Queued));
        assert_eq!(DeliveryStatus::from_code(9), None);
    }

    #[test]
    fn enums_round_trip_and_identity_debug_is_redacted() {
        for s in [ContactState::Request, ContactState::Accepted, ContactState::Blocked] {
            assert_eq!(ContactState::from_code(s.code()), Some(s));
        }
        for k in [MessageKind::Text, MessageKind::Media, MessageKind::System, MessageKind::Deleted] {
            assert_eq!(MessageKind::from_code(k.code()), Some(k));
        }
        for k in [ReceiptKind::Delivered, ReceiptKind::Read] {
            assert_eq!(ReceiptKind::from_code(k.code()), Some(k));
        }
        assert_eq!(ContactState::from_code(7), None);
        let id = IdentityRow {
            ik_secret: [1; 32],
            dk_secret: [2; 32],
            olm_account: "pickle".into(),
            fallback_key: [3; 32],
            pickle_key: [4; 32],
            locator_secret: [5; 32],
            display_name: "Alice".into(),
            created_at: 9,
        };
        let s = format!("{id:?}");
        assert!(s.contains("Alice") && !s.contains("pickle") && !s.contains("[1,"));
    }
}

/// Local row ID of a group.
pub type GroupRef = i64;

/// A held envelope: `(hash, held since ms, sealed envelope bytes)`.
pub type HeldEnvelope = ([u8; 32], u64, Vec<u8>);
/// A group's wire ID (§5.5.2).
pub type GroupId = [u8; 16];

int_enum!(
    /// Where we stand in a group (§5.5.4).
    GroupState {
        /// Invited; nothing is created until the user accepts.
        Invited = 0,
        /// We sent our `GroupJoin`; waiting for the admin's commit.
        Joining = 1,
        Joined = 2,
        Left = 3,
        Removed = 4,
        /// We declined the invite.
        Declined = 5,
    }
);

/// One group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupRow {
    pub id: GroupRef,
    pub group_id: GroupId,
    pub name: String,
    pub epoch: u64,
    pub state_hash: [u8; 32],
    pub state: GroupState,
    /// The contact whose invite this was.
    pub invited_by: Option<ContactId>,
    pub muted: bool,
    /// Muted, but messages that mean us (§5.5.13) are told all the same.
    pub tell_mentions: bool,
    /// A member's view of the group disagreed with ours after syncing (§5.5.3).
    pub out_of_sync: bool,
    pub created_at: u64,
}

/// Fields for a new group row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGroup {
    pub group_id: GroupId,
    pub name: String,
    pub epoch: u64,
    pub state_hash: [u8; 32],
    pub state: GroupState,
    pub invited_by: Option<ContactId>,
    pub created_at: u64,
}

/// One member of a group's current roster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMemberRow {
    pub identity_key: [u8; 32],
    /// The contact or group-peer row; `None` for ourselves.
    pub contact_id: Option<ContactId>,
    /// `GroupRole` wire value.
    pub role: i32,
    /// Serialized `SignedGroupCard`.
    pub card: Vec<u8>,
    pub joined_epoch: u64,
}

/// Our sending Megolm session in a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MegolmOutboundRow {
    pub session_id: String,
    pub pickle: String,
    pub created_ms: u64,
    pub sent_count: u32,
    /// Rotate before the next send (§5.5.5).
    pub rotate: bool,
}

/// A group message waiting for its Megolm key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingGroupMessage {
    pub hash: [u8; 32],
    pub sender_ik: [u8; 32],
    pub session_id: String,
    pub ciphertext: Vec<u8>,
    pub received_ms: u64,
}
