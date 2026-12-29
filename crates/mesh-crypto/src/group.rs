//! Group chats (PROTOCOL.md §5.5): Megolm sessions, group cards, signed
//! membership commits and the group state hash.
//!
//! The Megolm types are thin wrappers over vodozemac, like [`crate::olm`].
//! Everything else is Mesh framing: what is signed, under which context, and
//! how the state hash is laid out (§5.5.2–5.5.3).

use mesh_proto::{ContactCard, GroupCommit, GroupSnapshot, Message, SignedGroupCard};
use vodozemac::megolm::{
    GroupSession, GroupSessionPickle, InboundGroupSession, InboundGroupSessionPickle, MegolmMessage, SessionConfig,
    SessionKey,
};

use crate::card::validate_group_card;
use crate::identity::{IdentityKey, verify};
use crate::util::array;
use crate::{CryptoError, Result};

/// Signature context of a [`SignedGroupCard`].
pub const GROUP_CARD_CONTEXT: &[u8] = b"mesh/gcard/v1";
/// Signature context of a [`GroupCommit`].
pub const GROUP_COMMIT_CONTEXT: &[u8] = b"mesh/gcommit/v1";
/// Domain separator of the group state hash.
pub const GROUP_STATE_CONTEXT: &[u8] = b"mesh/gstate/v1";
/// `group_id` length.
pub const GROUP_ID_LEN: usize = 16;
/// Longest group name, in bytes.
pub const MAX_GROUP_NAME: usize = 64;

fn lp(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn group_card_message(group_id: &[u8], card: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(group_id.len() + card.len());
    m.extend_from_slice(group_id);
    m.extend_from_slice(card);
    m
}

/// Sign `card` as our card for one group. The card must carry no locator
/// secret: group members who aren't contacts can't locate each other (D10).
pub fn sign_group_card(ik: &IdentityKey, group_id: &[u8], card: &ContactCard) -> Result<SignedGroupCard> {
    if group_id.len() != GROUP_ID_LEN {
        return Err(CryptoError::Malformed("group_id"));
    }
    validate_group_card(card)?;
    if card.identity_key != ik.public() {
        return Err(CryptoError::InvalidKey);
    }
    let bytes = card.encode_to_vec();
    let signature = ik.sign(GROUP_CARD_CONTEXT, &group_card_message(group_id, &bytes)).to_vec();
    Ok(SignedGroupCard { card: bytes, group_id: group_id.to_vec(), signature })
}

/// Check a group card's signature, that it is for `group_id`, and its fields.
pub fn verify_group_card(signed: &SignedGroupCard, group_id: &[u8]) -> Result<ContactCard> {
    if signed.group_id != group_id {
        return Err(CryptoError::Malformed("group card is for another group"));
    }
    let card = ContactCard::decode(signed.card.as_slice())?;
    verify(&card.identity_key, GROUP_CARD_CONTEXT, &group_card_message(group_id, &signed.card), &signed.signature)?;
    validate_group_card(&card)?;
    Ok(card)
}

/// `BLAKE3` of a commit with its signature left empty (§5.5.3).
pub fn commit_hash(commit: &GroupCommit) -> [u8; 32] {
    let mut c = commit.clone();
    c.signature.clear();
    blake3::hash(&c.encode_to_vec()).into()
}

/// Sign a commit in place; `author` is set to our IK.
pub fn sign_commit(ik: &IdentityKey, commit: &mut GroupCommit) {
    commit.author = ik.public().to_vec();
    commit.signature = ik.sign(GROUP_COMMIT_CONTEXT, &commit_hash(commit)).to_vec();
}

/// Check a commit's signature by its author. Returns the commit hash.
pub fn verify_commit(commit: &GroupCommit) -> Result<[u8; 32]> {
    let hash = commit_hash(commit);
    verify(&commit.author, GROUP_COMMIT_CONTEXT, &hash, &commit.signature)?;
    Ok(hash)
}

/// The state hash of §5.5.2 over a snapshot. Members must already be sorted
/// by identity key; the caller sorts before hashing.
pub fn state_hash(s: &GroupSnapshot) -> [u8; 32] {
    let mut m = Vec::with_capacity(256 + s.members.len() * 80);
    m.extend_from_slice(GROUP_STATE_CONTEXT);
    m.extend_from_slice(&s.group_id);
    m.extend_from_slice(&s.epoch.to_be_bytes());
    lp(&mut m, s.name.as_bytes());
    lp(&mut m, &s.avatar.as_ref().map(Message::encode_to_vec).unwrap_or_default());
    m.extend_from_slice(&(s.members.len() as u32).to_be_bytes());
    for member in &s.members {
        m.extend_from_slice(&member.identity_key);
        m.push(member.role as u8);
        let card = member.card.as_ref().map(Message::encode_to_vec).unwrap_or_default();
        m.extend_from_slice(blake3::hash(&card).as_bytes());
        m.extend_from_slice(&member.joined_epoch.to_be_bytes());
    }
    m.extend_from_slice(&s.parent_hash);
    blake3::hash(&m).into()
}

fn config() -> SessionConfig {
    SessionConfig::version_1()
}

/// Our sending Megolm session in one group (§5.5.5).
pub struct MegolmOutbound {
    inner: GroupSession,
}

impl Default for MegolmOutbound {
    fn default() -> Self {
        Self::new()
    }
}

impl MegolmOutbound {
    pub fn new() -> Self {
        Self { inner: GroupSession::new(config()) }
    }

    /// Session ID (the base64 public signing key), as sent on the wire.
    pub fn session_id(&self) -> String {
        self.inner.session_id()
    }

    /// Messages encrypted so far; also the index the next key share starts at.
    pub fn message_index(&self) -> u32 {
        self.inner.message_index()
    }

    /// Encrypt one padded payload.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Vec<u8> {
        self.inner.encrypt(plaintext).to_bytes()
    }

    /// The signed session key at the current index, for a `GroupKey`.
    pub fn session_key(&self) -> Vec<u8> {
        self.inner.session_key().to_bytes()
    }

    pub fn pickle(&self, pickle_key: &[u8; 32]) -> String {
        self.inner.pickle().encrypt(pickle_key)
    }

    pub fn from_pickle(pickle: &str, pickle_key: &[u8; 32]) -> Result<Self> {
        let p =
            GroupSessionPickle::from_encrypted(pickle, pickle_key).map_err(|e| CryptoError::Pickle(e.to_string()))?;
        Ok(Self { inner: GroupSession::from_pickle(p) })
    }
}

/// Another member's Megolm session, from a `GroupKey`.
pub struct MegolmInbound {
    inner: InboundGroupSession,
}

impl MegolmInbound {
    /// Import a session key received over Olm. The key is signed by the
    /// session's own signing key, which is also its ID; `session_id` must match.
    pub fn from_session_key(session_key: &[u8], session_id: &str) -> Result<Self> {
        let key = SessionKey::from_bytes(session_key).map_err(|_| CryptoError::Malformed("megolm session key"))?;
        let inner = InboundGroupSession::new(&key, config());
        if inner.session_id() != session_id {
            return Err(CryptoError::Malformed("megolm session id does not match its key"));
        }
        Ok(Self { inner })
    }

    pub fn session_id(&self) -> String {
        self.inner.session_id()
    }

    /// The first index this session can decrypt.
    pub fn first_index(&self) -> u32 {
        self.inner.first_known_index()
    }

    /// Decrypt one message. Returns the plaintext and its message index.
    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<(Vec<u8>, u32)> {
        let msg = MegolmMessage::from_bytes(ciphertext).map_err(|_| CryptoError::Malformed("megolm message"))?;
        let d = self.inner.decrypt(&msg).map_err(|_| CryptoError::Decrypt)?;
        Ok((d.plaintext, d.message_index))
    }

    pub fn pickle(&self, pickle_key: &[u8; 32]) -> String {
        self.inner.pickle().encrypt(pickle_key)
    }

    pub fn from_pickle(pickle: &str, pickle_key: &[u8; 32]) -> Result<Self> {
        let p = InboundGroupSessionPickle::from_encrypted(pickle, pickle_key)
            .map_err(|e| CryptoError::Pickle(e.to_string()))?;
        Ok(Self { inner: InboundGroupSession::from_pickle(p) })
    }
}

/// A random group ID.
pub fn new_group_id() -> [u8; GROUP_ID_LEN] {
    crate::util::random()
}

/// A 16-byte group ID from the wire.
pub fn group_id_of(bytes: &[u8]) -> Result<[u8; GROUP_ID_LEN]> {
    array(bytes, "group_id")
}

#[cfg(test)]
mod tests {
    use mesh_proto::{GroupMember, GroupRole, MailboxRef, PROTOCOL_VERSION};

    use super::*;

    const PK: [u8; 32] = [9; 32];

    fn card(ik: &IdentityKey) -> ContactCard {
        ContactCard {
            version: PROTOCOL_VERSION,
            identity_key: ik.public().to_vec(),
            display_name: "Bob".into(),
            device_key: vec![1; 32],
            olm_curve25519: vec![2; 32],
            olm_ed25519: vec![3; 32],
            fallback_key: vec![4; 32],
            locator_secret: vec![],
            mailboxes: vec![MailboxRef {
                node_addrs: vec!["/ip4/1.2.3.4/tcp/1".into()],
                inbox_id: vec![6; 32],
                availability: 1,
            }],
            issued_at: 1,
            features: 1,
            device_addrs: vec![],
            invite_pass: vec![],
        }
    }

    #[test]
    fn group_card_is_bound_to_its_group() {
        let ik = IdentityKey::generate();
        let gid = [5u8; 16];
        let signed = sign_group_card(&ik, &gid, &card(&ik)).unwrap();
        assert_eq!(verify_group_card(&signed, &gid).unwrap(), card(&ik));
        // Replayed into another group.
        let mut other = signed.clone();
        other.group_id = vec![6; 16];
        assert!(verify_group_card(&other, &[6; 16]).is_err());
        assert!(verify_group_card(&signed, &[6; 16]).is_err());
        // A locator secret is refused.
        let mut c = card(&ik);
        c.locator_secret = vec![7; 32];
        assert!(sign_group_card(&ik, &gid, &c).is_err());
        // Someone else's key.
        assert!(sign_group_card(&IdentityKey::generate(), &gid, &card(&ik)).is_err());
        for i in 0..signed.card.len() {
            let mut bad = signed.clone();
            bad.card[i] ^= 1;
            assert!(verify_group_card(&bad, &gid).is_err(), "flip at {i}");
        }
    }

    #[test]
    fn commits_sign_and_verify() {
        let ik = IdentityKey::generate();
        let mut c = GroupCommit { group_id: vec![1; 16], epoch: 1, parent_hash: vec![0; 32], ..Default::default() };
        sign_commit(&ik, &mut c);
        let h = verify_commit(&c).unwrap();
        assert_eq!(h, commit_hash(&c));
        let mut bad = c.clone();
        bad.epoch = 2;
        assert!(verify_commit(&bad).is_err());
        let mut bad = c.clone();
        bad.author = IdentityKey::generate().public().to_vec();
        assert!(verify_commit(&bad).is_err());
    }

    #[test]
    fn state_hash_covers_every_field() {
        let ik = IdentityKey::generate();
        let gid = [5u8; 16];
        let base = GroupSnapshot {
            group_id: gid.to_vec(),
            epoch: 3,
            name: "Hikers".into(),
            avatar: None,
            members: vec![GroupMember {
                identity_key: ik.public().to_vec(),
                role: GroupRole::Admin as i32,
                card: Some(sign_group_card(&ik, &gid, &card(&ik)).unwrap()),
                joined_epoch: 0,
            }],
            parent_hash: vec![0; 32],
            state_hash: vec![],
        };
        let h = state_hash(&base);
        // state_hash itself isn't hashed.
        assert_eq!(state_hash(&GroupSnapshot { state_hash: vec![1; 32], ..base.clone() }), h);
        type M = Box<dyn Fn(&mut GroupSnapshot)>;
        let cases: Vec<M> = vec![
            Box::new(|s| s.epoch = 4),
            Box::new(|s| s.name = "Hiker".into()),
            Box::new(|s| s.parent_hash = vec![1; 32]),
            Box::new(|s| s.members[0].role = GroupRole::Member as i32),
            Box::new(|s| s.members[0].joined_epoch = 1),
            Box::new(|s| s.members.clear()),
            Box::new(|s| s.avatar = Some(mesh_proto::MediaManifest { mime: "image/webp".into(), ..Default::default() })),
        ];
        for m in cases {
            let mut s = base.clone();
            m(&mut s);
            assert_ne!(state_hash(&s), h);
        }
    }

    #[test]
    fn megolm_round_trip_index_and_rotation() {
        let mut out = MegolmOutbound::new();
        let ct0 = out.encrypt(b"before you joined");
        let key = out.session_key();
        assert_eq!(out.message_index(), 1);
        let mut inb = MegolmInbound::from_session_key(&key, &out.session_id()).unwrap();
        assert_eq!(inb.first_index(), 1);
        // Can't read what came before the key share (§5.5.4 step 5).
        assert!(inb.decrypt(&ct0).is_err());
        let ct1 = out.encrypt(b"hello group");
        assert_eq!(inb.decrypt(&ct1).unwrap(), (b"hello group".to_vec(), 1));
        // Pickles round-trip.
        let mut out = MegolmOutbound::from_pickle(&out.pickle(&PK), &PK).unwrap();
        let mut inb = MegolmInbound::from_pickle(&inb.pickle(&PK), &PK).unwrap();
        let ct2 = out.encrypt(b"two");
        assert_eq!(inb.decrypt(&ct2).unwrap().1, 2);
        // A rotated session can't be read with the old key.
        let mut rotated = MegolmOutbound::new();
        assert!(inb.decrypt(&rotated.encrypt(b"after removal")).is_err());
        // Wrong ID for the key, tampered ciphertext.
        assert!(MegolmInbound::from_session_key(&key, &rotated.session_id()).is_err());
        let mut bad = out.encrypt(b"x");
        let n = bad.len() / 2;
        bad[n] ^= 1;
        assert!(inb.decrypt(&bad).is_err());
    }
}
