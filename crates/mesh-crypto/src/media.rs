//! Media chunk encryption, PROTOCOL.md §8.2.
//!
//! Chunk *i* = XChaCha20-Poly1305(file_key, nonce = prefix(16) || u64_be(i),
//! aad = u64_be(total_chunks) || is_last). `chunk_id = BLAKE3(ciphertext)`.
//! An empty file is one empty chunk, so every file has a last chunk.

use std::io::Read;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use mesh_proto::MediaManifest;
use zeroize::Zeroizing;

use crate::util::{array, random};
use crate::{CryptoError, Result};

/// Plaintext bytes per chunk (64 KiB).
pub const CHUNK_SIZE: usize = 64 * 1024;
const TAG_LEN: usize = 16;

/// Number of chunks for a file of `plaintext_size` bytes (at least 1).
pub fn chunk_count(plaintext_size: u64) -> u64 {
    plaintext_size.div_ceil(CHUNK_SIZE as u64).max(1)
}

/// `BLAKE3(ciphertext_chunk)`.
pub fn chunk_id(ciphertext: &[u8]) -> [u8; 32] {
    *blake3::hash(ciphertext).as_bytes()
}

fn nonce(prefix: &[u8; 16], index: u64) -> XNonce {
    let mut n = [0u8; 24];
    n[..16].copy_from_slice(prefix);
    n[16..].copy_from_slice(&index.to_be_bytes());
    XNonce::from(n)
}

fn aad(total: u64, is_last: bool) -> [u8; 9] {
    let mut a = [0u8; 9];
    a[..8].copy_from_slice(&total.to_be_bytes());
    a[8] = is_last as u8;
    a
}

/// Expected plaintext length of chunk `index`.
fn expected_len(plaintext_size: u64, index: u64, total: u64) -> usize {
    if index + 1 < total {
        CHUNK_SIZE
    } else {
        (plaintext_size - index * CHUNK_SIZE as u64) as usize
    }
}

/// Encrypt from a reader, handing each `(chunk_id, ciphertext)` to `sink` in
/// order. `plaintext_size` must be exact; a short or long reader is an error.
/// Returns the manifest with crypto fields filled in (`mime` set, media
/// metadata such as dimensions left for the caller).
pub fn encrypt_stream<R: Read>(
    mut reader: R,
    plaintext_size: u64,
    mime: &str,
    mut sink: impl FnMut([u8; 32], Vec<u8>) -> Result<()>,
) -> Result<MediaManifest> {
    let file_key = Zeroizing::new(random::<32>());
    let prefix = random::<16>();
    let cipher = XChaCha20Poly1305::new_from_slice(file_key.as_ref()).expect("32-byte key");
    let total = chunk_count(plaintext_size);

    let mut hasher = blake3::Hasher::new();
    let mut buf = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
    let mut chunk_ids = Vec::with_capacity(total as usize);
    for i in 0..total {
        let len = expected_len(plaintext_size, i, total);
        reader.read_exact(&mut buf[..len]).map_err(|e| match e.kind() {
            std::io::ErrorKind::UnexpectedEof => CryptoError::Malformed("reader shorter than plaintext_size"),
            _ => CryptoError::Io(e),
        })?;
        hasher.update(&buf[..len]);
        let ct = cipher
            .encrypt(&nonce(&prefix, i), Payload { msg: &buf[..len], aad: &aad(total, i + 1 == total) })
            .map_err(|_| CryptoError::Decrypt)?;
        let id = chunk_id(&ct);
        chunk_ids.push(id.to_vec());
        sink(id, ct)?;
    }
    if reader.read(&mut [0u8; 1])? != 0 {
        return Err(CryptoError::Malformed("reader longer than plaintext_size"));
    }

    Ok(MediaManifest {
        mime: mime.to_owned(),
        plaintext_size,
        file_key: file_key.to_vec(),
        file_nonce_prefix: prefix.to_vec(),
        chunk_ids,
        plaintext_blake3: hasher.finalize().as_bytes().to_vec(),
        ..Default::default()
    })
}

/// An encrypted file held in memory.
pub struct EncryptedMedia {
    pub manifest: MediaManifest,
    /// Ciphertext chunks, in order, matching `manifest.chunk_ids`.
    pub chunks: Vec<Vec<u8>>,
}

/// Encrypt an in-memory file.
pub fn encrypt_media(plaintext: &[u8], mime: &str) -> Result<EncryptedMedia> {
    let mut chunks = Vec::new();
    let manifest = encrypt_stream(plaintext, plaintext.len() as u64, mime, |_, ct| {
        chunks.push(ct);
        Ok(())
    })?;
    Ok(EncryptedMedia { manifest, chunks })
}

/// Verify chunk `index` against the manifest and decrypt it. Safe to call
/// in any order, so a resumed transfer can decrypt what it already has.
pub fn decrypt_chunk(manifest: &MediaManifest, index: u64, ciphertext: &[u8]) -> Result<Vec<u8>> {
    let key: [u8; 32] = array(&manifest.file_key, "file_key")?;
    let key = Zeroizing::new(key);
    let prefix: [u8; 16] = array(&manifest.file_nonce_prefix, "file_nonce_prefix")?;
    let total = manifest.chunk_ids.len() as u64;
    if total != chunk_count(manifest.plaintext_size) {
        return Err(CryptoError::Malformed("chunk count does not match plaintext_size"));
    }
    let expected_id = manifest
        .chunk_ids
        .get(index as usize)
        .ok_or(CryptoError::Malformed("chunk index out of range"))?;
    if ciphertext.len() > CHUNK_SIZE + TAG_LEN {
        return Err(CryptoError::TooLarge);
    }
    if chunk_id(ciphertext).as_slice() != expected_id.as_slice() {
        return Err(CryptoError::ChunkIdMismatch);
    }
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_ref()).expect("32-byte key");
    let pt = cipher
        .decrypt(&nonce(&prefix, index), Payload { msg: ciphertext, aad: &aad(total, index + 1 == total) })
        .map_err(|_| CryptoError::Decrypt)?;
    if pt.len() != expected_len(manifest.plaintext_size, index, total) {
        return Err(CryptoError::Malformed("chunk length"));
    }
    Ok(pt)
}

/// Decrypt a whole file and check `plaintext_blake3`.
pub fn decrypt_media(manifest: &MediaManifest, chunks: &[Vec<u8>]) -> Result<Vec<u8>> {
    if chunks.len() != manifest.chunk_ids.len() {
        return Err(CryptoError::Malformed("wrong number of chunks"));
    }
    let mut out = Vec::with_capacity(manifest.plaintext_size as usize);
    for (i, ct) in chunks.iter().enumerate() {
        out.extend_from_slice(&decrypt_chunk(manifest, i as u64, ct)?);
    }
    if blake3::hash(&out).as_bytes().as_slice() != manifest.plaintext_blake3.as_slice() {
        return Err(CryptoError::Decrypt);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[test]
    fn round_trip_at_chunk_boundaries() {
        for len in [0, 1, CHUNK_SIZE - 1, CHUNK_SIZE, CHUNK_SIZE + 1, 3 * CHUNK_SIZE + 17] {
            let pt = data(len);
            let enc = encrypt_media(&pt, "image/webp").unwrap();
            assert_eq!(enc.chunks.len() as u64, chunk_count(len as u64));
            assert_eq!(enc.manifest.mime, "image/webp");
            assert_eq!(enc.manifest.plaintext_size, len as u64);
            for (ct, id) in enc.chunks.iter().zip(&enc.manifest.chunk_ids) {
                assert_eq!(chunk_id(ct).as_slice(), id.as_slice());
            }
            assert_eq!(decrypt_media(&enc.manifest, &enc.chunks).unwrap(), pt, "len {len}");
        }
    }

    #[test]
    fn same_file_twice_gives_different_ids() {
        let pt = data(1000);
        let a = encrypt_media(&pt, "x").unwrap();
        let b = encrypt_media(&pt, "x").unwrap();
        assert_ne!(a.manifest.chunk_ids, b.manifest.chunk_ids);
        assert_eq!(a.manifest.plaintext_blake3, b.manifest.plaintext_blake3);
    }

    #[test]
    fn flipped_bytes_fail() {
        let enc = encrypt_media(&data(CHUNK_SIZE + 100), "x").unwrap();
        for i in [0, 100, enc.chunks[1].len() - 1] {
            let mut ct = enc.chunks[1].clone();
            ct[i] ^= 1;
            assert!(matches!(decrypt_chunk(&enc.manifest, 1, &ct), Err(CryptoError::ChunkIdMismatch)));
        }
        // Even with the id updated to match, the AEAD tag catches it.
        let mut m = enc.manifest.clone();
        let mut ct = enc.chunks[0].clone();
        ct[5] ^= 1;
        m.chunk_ids[0] = chunk_id(&ct).to_vec();
        assert!(matches!(decrypt_chunk(&m, 0, &ct), Err(CryptoError::Decrypt)));
        // Wrong key.
        let mut m = enc.manifest.clone();
        m.file_key[0] ^= 1;
        assert!(matches!(decrypt_chunk(&m, 0, &enc.chunks[0]), Err(CryptoError::Decrypt)));
        // Wrong whole-file hash.
        let mut m = enc.manifest.clone();
        m.plaintext_blake3[0] ^= 1;
        assert!(decrypt_media(&m, &enc.chunks).is_err());
    }

    #[test]
    fn reordering_and_truncation_fail() {
        let enc = encrypt_media(&data(3 * CHUNK_SIZE), "x").unwrap();
        // Swap chunks 0 and 1 in both manifest and data: ids match, nonces don't.
        let mut m = enc.manifest.clone();
        m.chunk_ids.swap(0, 1);
        let mut chunks = enc.chunks.clone();
        chunks.swap(0, 1);
        assert!(decrypt_media(&m, &chunks).is_err());
        // Truncate to 2 chunks, claiming a 2-chunk file: aad total / is_last differ.
        let mut m = enc.manifest.clone();
        m.chunk_ids.truncate(2);
        m.plaintext_size = 2 * CHUNK_SIZE as u64;
        assert!(matches!(decrypt_chunk(&m, 1, &enc.chunks[1]), Err(CryptoError::Decrypt)));
        // Inconsistent manifest.
        let mut m = enc.manifest.clone();
        m.chunk_ids.pop();
        assert!(matches!(decrypt_chunk(&m, 0, &enc.chunks[0]), Err(CryptoError::Malformed(_))));
        assert!(decrypt_media(&enc.manifest, &enc.chunks[..2]).is_err());
        assert!(decrypt_chunk(&enc.manifest, 3, &enc.chunks[0]).is_err());
        assert!(matches!(
            decrypt_chunk(&enc.manifest, 0, &vec![0; CHUNK_SIZE + TAG_LEN + 1]),
            Err(CryptoError::TooLarge)
        ));
        let mut m = enc.manifest.clone();
        m.file_nonce_prefix.pop();
        assert!(decrypt_chunk(&m, 0, &enc.chunks[0]).is_err());
    }

    #[test]
    fn stream_out_of_order_decrypt_and_size_mismatch() {
        let pt = data(2 * CHUNK_SIZE + 5);
        let mut stored = Vec::new();
        let m = encrypt_stream(pt.as_slice(), pt.len() as u64, "video/mp4", |id, ct| {
            stored.push((id, ct));
            Ok(())
        })
        .unwrap();
        // Resume-style: decrypt the last chunk first.
        let last = decrypt_chunk(&m, 2, &stored[2].1).unwrap();
        assert_eq!(last, pt[2 * CHUNK_SIZE..]);

        let short = encrypt_stream(&pt[..10], 11, "x", |_, _| Ok(()));
        assert!(matches!(short, Err(CryptoError::Malformed(_))));
        let long = encrypt_stream(&pt[..12], 11, "x", |_, _| Ok(()));
        assert!(matches!(long, Err(CryptoError::Malformed(_))));
        let failing = encrypt_stream(&pt[..10], 10, "x", |_, _| Err(CryptoError::TooLarge));
        assert!(matches!(failing, Err(CryptoError::TooLarge)));
    }

    #[test]
    fn io_errors_propagate() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("disk"))
            }
        }
        assert!(matches!(encrypt_stream(Broken, 10, "x", |_, _| Ok(())), Err(CryptoError::Io(_))));
    }
}
