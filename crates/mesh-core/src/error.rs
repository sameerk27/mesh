use mesh_crypto::CryptoError;
use mesh_store::StoreError;

/// Errors from the core API.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("no identity yet; call create_identity first")]
    NoIdentity,
    #[error("no such contact")]
    NoSuchContact,
    #[error("contact has not been accepted")]
    ContactNotAccepted,
    #[error("contact is blocked")]
    ContactBlocked,
    #[error("that is your own card")]
    OwnCard,
    #[error("this phone has no address yet; contacts have no way to reach it")]
    NoMailboxNode,
    #[error("display name is longer than 64 bytes")]
    NameTooLong,
    #[error("file is larger than {} MiB", crate::media::MAX_MEDIA_BYTES >> 20)]
    MediaTooLarge,
    #[error("this media has not finished downloading")]
    MediaIncomplete,
    #[error("not a media message")]
    NotMedia,
    #[error("push endpoint must be an http(s) URL of at most 2048 bytes")]
    BadPushEndpoint,
    #[error("no such group")]
    NoSuchGroup,
    #[error("you are not in this group")]
    NotInGroup,
    #[error("only a group admin can do that")]
    NotGroupAdmin,
    #[error("this contact's app does not support groups")]
    NoGroupSupport,
    #[error("someone in this group has to update Mesh first; their version needs everyone to use a node")]
    GroupNeedsUpdate,
    #[error("a group has at most {} members", mesh_proto::MAX_GROUP_MEMBERS)]
    GroupFull,
    #[error("group name is longer than 64 bytes")]
    GroupNameTooLong,
    #[error("nobody else is in this group yet")]
    GroupEmpty,
    #[error("not a member of this group")]
    NoSuchMember,
    #[error("no such message")]
    NoSuchMessage,
    /// Why a message can't be sent again (P11-d).
    #[error("{0}")]
    CannotRetry(&'static str),
    /// Why a message can't be edited, deleted for everyone or reacted to (§5.6).
    #[error("{0}")]
    CannotChange(&'static str),
    #[error("this contact's app is too old for that")]
    NoChangeSupport,
    #[error("file: {0}")]
    Io(#[from] std::io::Error),
    #[error("envelope rejected: {0}")]
    Rejected(&'static str),
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("protobuf decode failed: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("network: {0}")]
    Net(#[from] mesh_net::NetError),
    #[error("{0}")]
    Config(String),
}

impl CoreError {
    /// A failure on this device (disk, database, no identity yet) that says
    /// nothing about the envelope or request itself: retrying later may work.
    pub fn is_local(&self) -> bool {
        matches!(self, CoreError::Store(_) | CoreError::Io(_) | CoreError::NoIdentity)
    }
}

pub type Result<T, E = CoreError> = std::result::Result<T, E>;
