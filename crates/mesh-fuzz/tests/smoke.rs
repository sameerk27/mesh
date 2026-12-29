//! Stable-Rust smoke fuzzing for CI: every target gets its valid seeds, then
//! seeded random mutations of them (bit flips, truncation, splices, junk).
//! The real runs use cargo-fuzz; see fuzz/README.md.

use mesh_fuzz::{TARGETS, seeds};

/// xorshift64*: deterministic, so a failure reproduces.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn mutate(rng: &mut Rng, seed: &[u8], other: &[u8]) -> Vec<u8> {
    let mut v = seed.to_vec();
    for _ in 0..=rng.below(4) {
        match rng.below(7) {
            0 if !v.is_empty() => {
                let i = rng.below(v.len());
                v[i] ^= 1 << rng.below(8);
            }
            1 if !v.is_empty() => {
                let i = rng.below(v.len());
                v[i] = rng.next() as u8;
            }
            2 => v.truncate(rng.below(v.len() + 1)),
            3 => {
                let i = rng.below(v.len() + 1);
                let n = rng.below(16);
                let junk: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
                v.splice(i..i, junk);
            }
            4 if !v.is_empty() => {
                let i = rng.below(v.len());
                let j = (i + rng.below(16)).min(v.len());
                v.drain(i..j);
            }
            5 if !other.is_empty() => {
                let i = rng.below(v.len() + 1);
                let j = rng.below(other.len());
                v.splice(i..i, other[j..].iter().copied().take(64));
            }
            // Varint-shaped lengths, the classic protobuf trouble spot.
            _ => {
                let i = rng.below(v.len() + 1);
                v.splice(i..i, [0xFF, 0xFF, 0xFF, 0xFF, 0x0F]);
            }
        }
    }
    v
}

#[test]
fn every_target_survives_seeds_and_mutations() {
    let rounds: usize = std::env::var("MESH_FUZZ_ROUNDS").ok().and_then(|s| s.parse().ok()).unwrap_or(3000);
    for (name, target) in TARGETS {
        let seeds = seeds::for_target(name);
        assert!(!seeds.is_empty(), "{name} has no seeds");
        for s in &seeds {
            target(s);
        }
        target(&[]);
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ name.len() as u64);
        for _ in 0..rounds {
            let a = &seeds[rng.below(seeds.len())];
            let b = &seeds[rng.below(seeds.len())];
            target(&mutate(&mut rng, a, b));
            let n = rng.below(256);
            let junk: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
            target(&junk);
        }
    }
}

#[test]
fn seeds_reach_the_deep_paths() {
    // A seed that fails early would make the fuzzer start from nothing.
    let account = mesh_fuzz::fixture_account();
    for s in seeds::for_target("envelope_open") {
        let env = mesh_proto::Envelope::decode(s.as_slice()).unwrap();
        mesh_crypto::open_envelope(&account, &env).expect("seed envelope opens");
    }
    let request = &seeds::for_target("contact_request")[0];
    mesh_crypto::open_request(&mut mesh_fuzz::fixture_account(), request).expect("seed request is one");
    let mut codes = seeds::for_target("contact_card_qr").into_iter().map(|s| String::from_utf8(s).unwrap());
    mesh_crypto::decode_qr(&codes.next().unwrap()).expect("seed card verifies");
    mesh_crypto::decode_text(&codes.next().unwrap()).expect("seed message has a card");
}

use mesh_proto::Message as _;
