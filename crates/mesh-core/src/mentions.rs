//! Whom a group message means with "@" (PROTOCOL.md §5.5.13).
//!
//! The name is in the text like any other word, so an older app shows it. The
//! payload says besides which piece of the text stands for which member. That
//! piece is the sender's choice: it is shown as they wrote it, and who is
//! behind it goes by the identity key alone.

use mesh_proto::{MAX_GROUP_MEMBERS, Mention, Mentions, Message};
use mesh_store::{ContactId, Db, GroupRef, MessageRow, US};

use crate::{CoreError, Result};

/// The longest piece: "@", a name (§4.2), and what tells two members of the
/// same name apart.
const MAX_PIECE: usize = 128;

/// A member our message means: bytes `start` until `end` of its text or caption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMention {
    pub identity_key: [u8; 32],
    pub start: usize,
    pub end: usize,
}

/// Somebody a message means, with the bytes of its text or caption that say so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionView {
    pub identity_key: [u8; 32],
    /// Their contact or group-peer row; 0 for us.
    pub contact: ContactId,
    pub start: usize,
    pub end: usize,
}

/// The bytes of `text` that `m` is about, if it is as it should be.
fn piece(m: &Mention, text: &str) -> Option<(usize, usize)> {
    let start = m.start as usize;
    let end = start.checked_add(m.length as usize)?;
    let s = text.get(start..end)?;
    let fits = s.starts_with('@') && (2..=MAX_PIECE).contains(&s.len()) && !s.chars().any(char::is_control);
    (fits && m.identity_key.len() == 32).then_some((start, end))
}

/// What of `m` holds for `text`. One that doesn't is left out, and the
/// message stays: it still says in words who is meant.
pub(crate) fn checked(m: Option<&Mentions>, text: &str) -> Mentions {
    let mut after = 0;
    let holds = |x: &&Mention| match piece(x, text) {
        Some((start, end)) if start >= after => {
            after = end;
            true
        }
        _ => false,
    };
    Mentions { members: m.iter().flat_map(|m| &m.members).take(MAX_GROUP_MEMBERS).filter(holds).cloned().collect() }
}

/// What to send with our `text`: the members of `g` in `wanted`, in order.
/// Who left meanwhile is only named, and so are we.
pub(crate) fn ours(db: &Db<'_>, me: &[u8; 32], g: GroupRef, text: &str, wanted: &[NewMention]) -> Result<Option<Mentions>> {
    if wanted.is_empty() {
        return Ok(None);
    }
    let roster = db.group_members(g)?;
    let number = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let mut members: Vec<Mention> = wanted
        .iter()
        .filter(|w| &w.identity_key != me && roster.iter().any(|m| m.identity_key == w.identity_key))
        .map(|w| Mention {
            identity_key: w.identity_key.to_vec(),
            start: number(w.start),
            length: number(w.end.saturating_sub(w.start)),
        })
        .collect();
    members.sort_by_key(|m| m.start);
    let m = checked(Some(&Mentions { members }), text);
    Ok((!m.members.is_empty()).then_some(m))
}

/// As the store keeps it: nothing if nobody is meant.
pub(crate) fn stored(m: Option<&Mentions>) -> Vec<u8> {
    m.map(Message::encode_to_vec).unwrap_or_default()
}

/// What a message of ours was sent with, to send it again.
pub(crate) fn sent_with(m: &MessageRow) -> Result<Option<Mentions>> {
    Ok(if m.mentions.is_empty() { None } else { Some(Mentions::decode(m.mentions.as_slice())?) })
}

/// Whom a stored message means. Whoever we don't know (any more) is only a
/// word in it.
pub(crate) fn view(db: &Db<'_>, stored: &[u8]) -> Result<Vec<MentionView>> {
    if stored.is_empty() {
        return Ok(Vec::new());
    }
    let mut me = None;
    let mut out = Vec::new();
    for m in Mentions::decode(stored)?.members {
        let Ok(identity_key) = <[u8; 32]>::try_from(m.identity_key.as_slice()) else { continue };
        let contact = match db.contact_id_by_identity(&identity_key)? {
            Some(c) => c,
            None => {
                if me.is_none() {
                    let row = db.identity()?.ok_or(CoreError::NoIdentity)?;
                    me = Some(mesh_crypto::IdentityKey::from_secret_bytes(&row.ik_secret).public());
                }
                if me != Some(identity_key) {
                    continue;
                }
                US
            }
        };
        let start = m.start as usize;
        out.push(MentionView { identity_key, contact, start, end: start + m.length as usize });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mention(start: u32, length: u32) -> Mention {
        Mention { identity_key: vec![7; 32], start, length }
    }

    fn kept(text: &str, members: Vec<Mention>) -> Vec<(u32, u32)> {
        checked(Some(&Mentions { members }), text).members.iter().map(|m| (m.start, m.length)).collect()
    }

    /// Whatever a message says about its own text, only what fits it counts,
    /// and nothing of it can make reading the message fail.
    #[test]
    fn only_what_fits_the_text() {
        let text = "@Zoë and @Bob\n@Al";
        assert_eq!(kept(text, vec![mention(0, 5), mention(10, 4), mention(15, 3)]), [(0, 5), (10, 4), (15, 3)]);
        // Half a letter, past the end, no "@", nothing after it, over a line.
        for (start, length) in [(0, 4), (15, 4), (99, 2), (u32::MAX, u32::MAX), (1, 4), (0, 1), (0, 0), (10, 8)] {
            assert_eq!(kept(text, vec![mention(start, length)]), [], "{start} {length}");
        }
        // Not one inside another, nor backwards.
        assert_eq!(kept(text, vec![mention(0, 5), mention(0, 5), mention(10, 4)]), [(0, 5), (10, 4)]);
        assert_eq!(kept(text, vec![mention(10, 4), mention(0, 5)]), [(10, 4)]);
        assert_eq!(kept(text, vec![Mention { identity_key: vec![7; 31], ..mention(0, 5) }]), []);
        assert_eq!(kept(&format!("@{}", "a".repeat(200)), vec![mention(0, 128), mention(0, 129)]), [(0, 128)]);
        let many: Vec<_> = (0..80).map(|i| mention(3 * i, 2)).collect();
        assert_eq!(kept(&"@a ".repeat(80), many).len(), MAX_GROUP_MEMBERS);
    }
}
