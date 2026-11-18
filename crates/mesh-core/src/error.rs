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
    #[error("add a community node first; a contact card needs a mailbox")]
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

pub type Result<T, E = CoreError> = std::result::Result<T, E>;
