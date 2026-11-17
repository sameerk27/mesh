//! Events for the UI, delivered on a tokio broadcast channel. The FFI layer
//! (P4) drains one receiver into the Kotlin `EventListener` (§10.1).

use mesh_proto::{MediaManifest, Message};
use mesh_store::{ContactId, DeliveryStatus, MessageId, MessageKind, MessageRow};

use crate::{CoreError, Result};

/// Content of a displayable message.
#[derive(Debug, Clone, PartialEq)]
pub enum MessageBody {
    Text(String),
    Media(MediaManifest),
}

/// A message as the UI sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct MessageView {
    pub id: MessageId,
    pub contact: ContactId,
    pub outgoing: bool,
    pub body: MessageBody,
    pub reply_to: Option<MessageId>,
    pub sent_at_ms: u64,
    pub received_at_ms: Option<u64>,
    pub status: DeliveryStatus,
}

impl TryFrom<MessageRow> for MessageView {
    type Error = CoreError;

    fn try_from(m: MessageRow) -> Result<Self> {
        let body = match m.kind {
            MessageKind::Text => MessageBody::Text(
                String::from_utf8(m.body).map_err(|_| CoreError::Rejected("stored text is not UTF-8"))?,
            ),
            MessageKind::Media => MessageBody::Media(MediaManifest::decode(m.body.as_slice())?),
        };
        Ok(Self {
            id: m.id,
            contact: m.contact_id,
            outgoing: m.outgoing,
            body,
            reply_to: m.reply_to,
            sent_at_ms: m.sent_at_ms,
            received_at_ms: m.received_at_ms,
            status: m.status,
        })
    }
}

/// Something the UI should react to.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A new incoming message from an accepted contact.
    Message(Box<MessageView>),
    /// An outgoing message changed status.
    Status { id: MessageId, contact: ContactId, status: DeliveryStatus },
    /// Someone we don't know sent their card (§4.2); accept or block.
    ContactRequest { contact: ContactId, display_name: String },
}
