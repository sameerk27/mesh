//! Safety number, PROTOCOL.md §4.3.
//!
//! `SHA-512(min(IK_a, IK_b) || max(IK_a, IK_b))`; the first 60 bytes form
//! 12 groups of 5 bytes, each reduced mod 100,000 to five digits.

use sha2::{Digest, Sha512};

const GROUPS: usize = 12;

/// 60-digit safety number for two identity keys, as 12 space-separated groups
/// of five digits. Symmetric: both sides compute the same string.
pub fn safety_number(ik_a: &[u8; 32], ik_b: &[u8; 32]) -> String {
    let (lo, hi) = if ik_a <= ik_b { (ik_a, ik_b) } else { (ik_b, ik_a) };
    let hash = Sha512::new().chain_update(lo).chain_update(hi).finalize();
    hash.as_chunks::<5>()
        .0
        .iter()
        .take(GROUPS)
        .map(|c| {
            let v = c.iter().fold(0u64, |acc, &b| (acc << 8) | b as u64);
            format!("{:05}", v % 100_000)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symmetric_sixty_digits() {
        let a = [1u8; 32];
        let b = [2u8; 32];
        let n = safety_number(&a, &b);
        assert_eq!(n, safety_number(&b, &a));
        assert_eq!(n.split(' ').count(), 12);
        assert_eq!(n.chars().filter(char::is_ascii_digit).count(), 60);
        assert_eq!(n.len(), 71);
    }

    #[test]
    fn changes_with_either_key() {
        let a = [1u8; 32];
        let b = [2u8; 32];
        let mut c = b;
        c[31] ^= 1;
        assert_ne!(safety_number(&a, &b), safety_number(&a, &c));
        assert_ne!(safety_number(&a, &b), safety_number(&c, &b));
    }

    #[test]
    fn known_vector() {
        // Pins the derivation so a refactor can't silently change it:
        // SHA-512 of 32 zero bytes followed by 32 0xff bytes.
        let n = safety_number(&[0xff; 32], &[0; 32]);
        let hash = Sha512::digest([[0u8; 32], [0xff; 32]].concat());
        let first = hash[..5].iter().fold(0u64, |a, &b| (a << 8) | b as u64) % 100_000;
        assert!(n.starts_with(&format!("{first:05} ")));
    }
}
