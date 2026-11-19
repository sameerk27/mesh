//! Row types and the persisted enums.

use zeroize::{Zeroize, ZeroizeOnDrop};

/// Local row ID of a contact.
pub type ContactId = i64;
/// `Payload.message_id` (§5.3).
pub type MessageId = [u8; 16];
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
    }
);

int_enum!(
    /// What a message row holds.
    MessageKind {
        Text = 1,
        Media = 2,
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
    pub contact_id: ContactId,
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
    pub display_name: String,
    /// Serialized `SignedContactCard`.
    pub card: Vec<u8>,
    pub card_issued_at: u64,
    pub state: ContactState,
    pub verified: bool,
    pub added_at: u64,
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
    pub contact_id: ContactId,
    pub outgoing: bool,
    pub kind: MessageKind,
    pub body: Vec<u8>,
    pub reply_to: Option<MessageId>,
    pub sent_at_ms: u64,
    pub received_at_ms: Option<u64>,
    pub status: DeliveryStatus,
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
    /// Deposited at an intermittent mailbox only; retried directly (§7.6.6).
    pub held: bool,
}

/// Our account on one mailbox node (§7.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxAccountRow {
    pub node_id: i64,
    pub addr: String,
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
}

impl NodeKind {
    pub fn code(self) -> i64 {
        match self {
            Self::Added => 0,
            Self::Paired => 1,
            Self::Contact => 2,
            Self::Own => 3,
        }
    }

    pub fn from_code(c: i64) -> Self {
        match c {
            1 => Self::Paired,
            2 => Self::Contact,
            3 => Self::Own,
            _ => Self::Added,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRow {
    pub id: i64,
    pub addr: String,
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
        for k in [MessageKind::Text, MessageKind::Media] {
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
