/// Errors from mesh-crypto. Variants deliberately say little about *why*
/// authentication failed, so callers can't leak it to a peer.
#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("signature verification failed")]
    BadSignature,
    #[error("invalid key material")]
    InvalidKey,
    #[error("unsupported version {0}")]
    UnsupportedVersion(u32),
    #[error("malformed input: {0}")]
    Malformed(&'static str),
    #[error("protobuf decode failed: {0}")]
    Decode(#[from] prost::DecodeError),
    #[error("decryption failed")]
    Decrypt,
    #[error("chunk id does not match ciphertext")]
    ChunkIdMismatch,
    #[error("payload exceeds the maximum size")]
    TooLarge,
    #[error("olm error: {0}")]
    Olm(String),
    #[error("pickle error: {0}")]
    Pickle(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = CryptoError> = std::result::Result<T, E>;
