use crate::{CryptoError, Result};

/// N bytes from the OS CSPRNG. An RNG failure is unrecoverable for a
/// messenger, so it panics rather than returning weak keys.
pub(crate) fn random<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).expect("OS random number generator failed");
    buf
}

/// Copy a slice into a fixed-size array, or fail with `what`.
pub(crate) fn array<const N: usize>(bytes: &[u8], what: &'static str) -> Result<[u8; N]> {
    bytes.try_into().map_err(|_| CryptoError::Malformed(what))
}

/// `context || parts...` as one buffer, used as the signed message.
pub(crate) fn concat(context: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let len = context.len() + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(context);
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}
