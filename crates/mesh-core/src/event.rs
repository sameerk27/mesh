//! Events for the UI, delivered on a tokio broadcast channel. The FFI layer
//! (P4) drains one receiver into the Kotlin `EventListener` (§10.1).

use mesh_proto::{MediaManifest, Message};
use mesh_store::{ContactId, DeliveryStatus, GroupRef, MessageId, MessageKind, MessageRow, TransferState};

use crate::mentions::MentionView;
use crate::{CoreError, Result};

/// Content of a displayable message.
#[derive(Debug, Clone, PartialEq)]
pub enum MessageBody {
    Text(String),
    Media(Box<MediaManifest>),
    /// A system line made on this device ("Alice added Bob", §5.5.4 step 8).
    System(String),
    /// Its author deleted it for everyone (§5.6).
    Deleted,
}

/// One person's reaction to a message (§5.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionView {
    /// 0 for ours.
    pub contact: ContactId,
    /// Their name; empty for ours.
    pub name: String,
    pub emoji: String,
}

/// Where a media message's bytes are (§8.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaStatus {
    /// Incoming: `Idle` until asked for, then `Pending` → `Done` | `Failed`.
    /// Outgoing: always `Done` (we encrypted it here).
    pub download: TransferState,
    /// Outgoing: copying chunks to the recipient's mailbox, when the manifest
    /// didn't go over a direct connection. `Idle` when not needed.
    pub upload: TransferState,
    /// Plaintext bytes covered by the chunks we hold.
    pub have_bytes: u64,
    /// Plaintext bytes covered by chunks already in the recipient's mailbox.
    pub uploaded_bytes: u64,
    pub total_bytes: u64,
}

/// A message as the UI sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct MessageView {
    pub id: MessageId,
    /// The other side of a 1:1 chat, or the author of an incoming group
    /// message (a contact or group-peer row). 0 for our own group messages
    /// and system lines.
    pub contact: ContactId,
    /// Set for messages in a group conversation (§5.5).
    pub group: Option<GroupRef>,
    /// The author's display name, for incoming group messages.
    pub sender_name: Option<String>,
    pub outgoing: bool,
    pub body: MessageBody,
    pub reply_to: Option<MessageId>,
    pub sent_at_ms: u64,
    pub received_at_ms: Option<u64>,
    pub status: DeliveryStatus,
    /// Transfer state, for media messages.
    pub media: Option<MediaStatus>,
    /// Its author changed what it says after sending it (§5.6).
    pub edited: bool,
    /// Oldest first.
    pub reactions: Vec<ReactionView>,
    /// When it disappears from this phone (§5.6).
    pub expires_at_ms: Option<u64>,
    /// Whom a group message means (§5.5.13), in the order of its text.
    pub mentions: Vec<MentionView>,
}

impl TryFrom<MessageRow> for MessageView {
    type Error = CoreError;

    fn try_from(m: MessageRow) -> Result<Self> {
        let body = match m.kind {
            MessageKind::Text => MessageBody::Text(
                String::from_utf8(m.body).map_err(|_| CoreError::Rejected("stored text is not UTF-8"))?,
            ),
            MessageKind::Media => MessageBody::Media(Box::new(MediaManifest::decode(m.body.as_slice())?)),
            MessageKind::System => MessageBody::System(
                String::from_utf8(m.body).map_err(|_| CoreError::Rejected("stored text is not UTF-8"))?,
            ),
            MessageKind::Deleted => MessageBody::Deleted,
        };
        Ok(Self {
            id: m.id,
            contact: m.contact_id.unwrap_or(0),
            group: m.group,
            sender_name: None,
            outgoing: m.outgoing,
            body,
            reply_to: m.reply_to,
            sent_at_ms: m.sent_at_ms,
            received_at_ms: m.received_at_ms,
            status: m.status,
            media: None,
            edited: m.edited_at_ms.is_some(),
            reactions: Vec::new(),
            expires_at_ms: m.expires_at_ms,
            mentions: Vec::new(),
        })
    }
}

/// Something the UI should react to.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A new incoming message from an accepted contact, or in a group we
    /// are in (then `group` is set).
    Message(Box<MessageView>),
    /// An outgoing message changed status. For our group messages `contact`
    /// is 0 and `status` is the lowest over the members (§5.5.7); read the
    /// message for its group, and [`crate::MeshCore::message_receipts`] for
    /// each member.
    Status { id: MessageId, contact: ContactId, status: DeliveryStatus },
    /// Media transfer progress (§10.1 `on_transfer_progress`), in plaintext
    /// bytes. Sent while chunks move, throttled, and once more when the
    /// download or upload finishes or fails: then re-read the message.
    /// `contact` is 0 for our own group media.
    Transfer { id: MessageId, contact: ContactId, done: u64, total: u64 },
    /// Someone we don't know sent their card (§4.2); accept or block.
    ContactRequest { contact: ContactId, display_name: String },
    /// A contact invited us to a group (§5.5.4 step 3); show its members
    /// with [`crate::MeshCore::group_members`], then accept or decline.
    GroupInvite { group: GroupRef, name: String, invited_by: ContactId },
    /// A group's roster, name, roles, our state in it or its out-of-sync
    /// flag changed: re-read it.
    GroupChanged { group: GroupRef },
    /// A contact sent a newer card (a new name, mailbox or device key):
    /// re-read it, and update phone-node allowlists (they list device keys).
    ContactChanged { contact: ContactId },
    /// Something in a chat other than a new message changed: a message was
    /// edited, deleted, reacted to or disappeared, or the timer was set.
    /// Re-read the chat. `contact` is 0 for a group; `message` is the one it
    /// was about, if it was about one.
    ChatChanged { contact: ContactId, group: Option<GroupRef>, message: Option<MessageId> },
    /// A contact is typing to us, or stopped. Nothing says so when their
    /// connection drops, so forget it after a few seconds, and when a message
    /// from them arrives.
    Typing { contact: ContactId, active: bool },
}
