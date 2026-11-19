//! `/mesh/admin/1.0.0` (§7.6.5): the paired owner (and any admins they add)
//! manage a dedicated phone node from their everyday phone.
//!
//! - `Pair` needs the single-use pair secret from the node's QR and an IK
//!   signature; the IK becomes the first admin and the secret is gone.
//! - Every other op is signed by an admin IK. Timestamps must be within
//!   ±5 min and strictly increase per admin, persisted, so a captured request
//!   can't be replayed even after the node restarts.

use mesh_crypto::verify_admin_request;
use mesh_proto::{AdminRequest, AdminResponse, MbxStatus, NodeScope, NodeStats, admin_request};
use rusqlite::{OptionalExtension, params};

use super::Service;

/// Most allowlist entries one admin may push.
pub const MAX_ALLOWLIST: usize = 5000;

fn admin_resp(status: MbxStatus, error: &str) -> AdminResponse {
    AdminResponse { status: status as i32, error: error.to_owned(), ..Default::default() }
}

impl Service {
    /// The pair secret for the node's QR while nobody administers the node;
    /// created on first use. `None` once paired (§7.6.5: single use).
    pub fn pair_secret(&mut self) -> rusqlite::Result<Option<[u8; 32]>> {
        if self.admin_count()? > 0 {
            return Ok(None);
        }
        let stored: Option<[u8; 32]> = self
            .conn
            .query_row("SELECT value FROM node_settings WHERE key = 'pair_secret'", [], |r| r.get(0))
            .optional()?;
        if let Some(s) = stored {
            return Ok(Some(s));
        }
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).expect("OS random number generator failed");
        self.conn.execute("INSERT INTO node_settings (key, value) VALUES ('pair_secret', ?1)", [&secret])?;
        Ok(Some(secret))
    }

    pub fn admin_count(&self) -> rusqlite::Result<u64> {
        self.conn.query_row("SELECT count(*) FROM admins", [], |r| r.get(0))
    }

    /// Distinct IKs on the allowlist.
    pub fn allowlisted_count(&self) -> rusqlite::Result<u64> {
        self.conn.query_row("SELECT count(DISTINCT ik) FROM allowlist", [], |r| r.get(0))
    }

    /// What the service knows for `NodeStats`; the caller adds reachability,
    /// addresses and uptime.
    pub fn stats(&self) -> rusqlite::Result<NodeStats> {
        let (used, total) = self.storage();
        Ok(NodeStats {
            scope: self.scope as i32,
            accounts: self.account_count()? as u32,
            storage_used: used,
            storage_total: total,
            allowlisted: self.allowlisted_count()? as u32,
            admins: self.admin_count()? as u32,
            ..Default::default()
        })
    }

    /// Answer one `/mesh/admin` request.
    pub fn admin(&mut self, req: AdminRequest, now_ms: u64) -> AdminResponse {
        match self.admin_inner(req, now_ms) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "admin request failed");
                admin_resp(MbxStatus::MbxInternal, "internal error")
            }
        }
    }

    fn admin_inner(&mut self, req: AdminRequest, now_ms: u64) -> rusqlite::Result<AdminResponse> {
        use admin_request::Op;
        let node = self.node.to_bytes();
        let Some(op) = req.op.clone() else { return Ok(admin_resp(MbxStatus::MbxBadRequest, "no op")) };
        let unauthorized = || Ok(admin_resp(MbxStatus::MbxUnauthorized, "not an admin, bad signature or replay"));

        if let Op::Pair(_) = op {
            let Some(secret) = self.pair_secret()? else {
                return Ok(admin_resp(MbxStatus::MbxUnauthorized, "already paired; ask an admin to add you"));
            };
            let Ok(ik) = verify_admin_request(&req, &node, now_ms, Some(&secret)) else { return unauthorized() };
            let tx = self.conn.transaction()?;
            tx.execute(
                "INSERT INTO admins (ik, last_ts_ms, added_at) VALUES (?1, ?2, ?3)",
                params![ik, req.timestamp_ms as i64, (now_ms / 1000) as i64],
            )?;
            tx.execute("DELETE FROM node_settings WHERE key = 'pair_secret'", [])?;
            tx.commit()?;
            tracing::info!("paired with a new admin");
            return Ok(AdminResponse { stats: Some(self.stats()?), ..admin_resp(MbxStatus::MbxOk, "") });
        }

        let Ok(ik) = verify_admin_request(&req, &node, now_ms, None) else { return unauthorized() };
        let last: Option<i64> =
            self.conn.query_row("SELECT last_ts_ms FROM admins WHERE ik = ?1", [&ik], |r| r.get(0)).optional()?;
        match last {
            Some(last) if (req.timestamp_ms as i64) > last => {}
            _ => return unauthorized(),
        }
        self.conn.execute("UPDATE admins SET last_ts_ms = ?2 WHERE ik = ?1", params![ik, req.timestamp_ms as i64])?;

        match op {
            Op::Pair(_) => unreachable!("handled above"),
            Op::Allowlist(a) => {
                if a.contacts.len() > MAX_ALLOWLIST {
                    return Ok(admin_resp(MbxStatus::MbxQuota, "allowlist too long"));
                }
                let mut entries = Vec::with_capacity(a.contacts.len());
                for c in &a.contacts {
                    let Ok(ik) = <[u8; 32]>::try_from(c.identity_key.as_slice()) else {
                        return Ok(admin_resp(MbxStatus::MbxBadRequest, "identity key must be 32 bytes"));
                    };
                    let dk = match c.device_key.len() {
                        0 => None,
                        32 => Some(c.device_key.as_slice().try_into().expect("checked length")),
                        _ => return Ok(admin_resp(MbxStatus::MbxBadRequest, "device key must be 32 bytes")),
                    };
                    entries.push((ik, dk));
                }
                self.set_allowlist(&ik, &entries)?;
            }
            Op::Stats(_) => {}
            Op::Scope(s) => match NodeScope::try_from(s.scope) {
                Ok(scope @ (NodeScope::Friends | NodeScope::Open)) => self.set_scope(scope)?,
                _ => return Ok(admin_resp(MbxStatus::MbxBadRequest, "unknown scope")),
            },
            Op::Unpair(_) => {
                let tx = self.conn.transaction()?;
                tx.execute("DELETE FROM allowlist WHERE source = ?1", [&ik])?;
                tx.execute("DELETE FROM admins WHERE ik = ?1", [&ik])?;
                tx.commit()?;
                tracing::info!(left = self.admin_count()?, "an admin unpaired");
                // With no admins left, `pair_secret` makes a fresh QR.
            }
            Op::AddAdmin(a) => {
                let Ok(new) = <[u8; 32]>::try_from(a.identity_key.as_slice()) else {
                    return Ok(admin_resp(MbxStatus::MbxBadRequest, "identity key must be 32 bytes"));
                };
                self.conn.execute(
                    "INSERT OR IGNORE INTO admins (ik, last_ts_ms, added_at) VALUES (?1, 0, ?2)",
                    params![new, (now_ms / 1000) as i64],
                )?;
            }
        }
        Ok(AdminResponse { stats: Some(self.stats()?), ..admin_resp(MbxStatus::MbxOk, "") })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{LOCAL_SOURCE, Quotas, Service};
    use super::*;
    use libp2p::PeerId;
    use libp2p::identity::Keypair;
    use mesh_crypto::{IdentityKey, MailboxKey, sign_admin_request, sign_friend_proof};
    use mesh_net::mailbox::signed_mailbox_request;
    use mesh_proto::{
        AdmAddAdmin, AdmPair, AdmSetAllowlist, AdmSetScope, AdmStats, AdmUnpair, AllowedContact, Envelope, MailboxRequest, Message,
        MbxCreateInbox, MbxDeposit, MbxList, MbxRegister, mailbox_request,
    };

    const NOW: u64 = 1_800_000_000;
    const NOW_MS: u64 = NOW * 1000;

    fn friends_node() -> (Service, PeerId) {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let s = Service::open_in_memory(node, Quotas::helper()).unwrap().with_default_scope(NodeScope::Friends).unwrap();
        (s, node)
    }

    fn admin(s: &mut Service, node: &PeerId, ik: &IdentityKey, op: admin_request::Op, ts: u64) -> AdminResponse {
        s.admin(sign_admin_request(ik, &node.to_bytes(), op, ts, None), NOW_MS)
    }

    fn pair(s: &mut Service, node: &PeerId, ik: &IdentityKey) -> AdminResponse {
        let secret = s.pair_secret().unwrap().expect("unpaired node has a secret");
        s.admin(sign_admin_request(ik, &node.to_bytes(), admin_request::Op::Pair(AdmPair {}), NOW_MS, Some(&secret)), NOW_MS)
    }

    fn register(s: &mut Service, node: &PeerId, mok: &MailboxKey, ik: Option<&IdentityKey>, proof_at: u64) -> MbxStatus {
        let friend = ik.map(|ik| sign_friend_proof(ik, &node.to_bytes(), &mok.public(), proof_at));
        let op = mailbox_request::Op::Register(MbxRegister { push_endpoint: String::new(), friend });
        s.mailbox(signed_mailbox_request(mok, node, op, NOW), None, NOW).status()
    }

    fn allow(ik: &IdentityKey) -> AllowedContact {
        AllowedContact { identity_key: ik.public().to_vec(), device_key: vec![3; 32] }
    }

    #[test]
    fn pairing_is_single_use_and_needs_the_secret() {
        let (mut s, node) = friends_node();
        let owner = IdentityKey::generate();
        let thief = IdentityKey::generate();
        // Wrong secret.
        let bad = sign_admin_request(&thief, &node.to_bytes(), admin_request::Op::Pair(AdmPair {}), NOW_MS, Some(&[0; 32]));
        assert_eq!(s.admin(bad, NOW_MS).status(), MbxStatus::MbxUnauthorized);
        let r = pair(&mut s, &node, &owner);
        assert_eq!(r.status(), MbxStatus::MbxOk);
        assert_eq!(r.stats.unwrap().admins, 1);
        assert_eq!(s.pair_secret().unwrap(), None, "secret consumed");
        // A second pairing with the old QR fails.
        let again = sign_admin_request(&thief, &node.to_bytes(), admin_request::Op::Pair(AdmPair {}), NOW_MS, Some(&[0; 32]));
        assert_eq!(s.admin(again, NOW_MS).status(), MbxStatus::MbxUnauthorized);
        // Non-admins can't do anything.
        assert_eq!(admin(&mut s, &node, &thief, admin_request::Op::Stats(AdmStats {}), NOW_MS + 1).status(), MbxStatus::MbxUnauthorized);
    }

    #[test]
    fn admin_requests_cannot_be_replayed() {
        let (mut s, node) = friends_node();
        let owner = IdentityKey::generate();
        pair(&mut s, &node, &owner);
        let req = sign_admin_request(&owner, &node.to_bytes(), admin_request::Op::Scope(AdmSetScope { scope: NodeScope::Open as i32 }), NOW_MS + 10, None);
        assert_eq!(s.admin(req.clone(), NOW_MS).status(), MbxStatus::MbxOk);
        assert_eq!(s.scope(), NodeScope::Open);
        let back = admin_request::Op::Scope(AdmSetScope { scope: NodeScope::Friends as i32 });
        assert_eq!(admin(&mut s, &node, &owner, back, NOW_MS + 20).status(), MbxStatus::MbxOk);
        // Replaying the "open" request (same or older timestamp) is refused.
        assert_eq!(s.admin(req.clone(), NOW_MS).status(), MbxStatus::MbxUnauthorized);
        assert_eq!(s.scope(), NodeScope::Friends);
        let stats = admin_request::Op::Stats(AdmStats {});
        assert_eq!(admin(&mut s, &node, &owner, stats.clone(), NOW_MS + 20).status(), MbxStatus::MbxUnauthorized, "equal");
        // Stale (outside ±5 min).
        assert_eq!(admin(&mut s, &node, &owner, stats, NOW_MS + 400_000).status(), MbxStatus::MbxUnauthorized);
    }

    #[test]
    fn friends_scope_registers_allowlisted_iks_only() {
        let (mut s, node) = friends_node();
        let owner = IdentityKey::generate();
        let friend = IdentityKey::generate();
        let stranger = IdentityKey::generate();
        pair(&mut s, &node, &owner);
        let push = admin_request::Op::Allowlist(AdmSetAllowlist { contacts: vec![allow(&friend)] });
        assert_eq!(admin(&mut s, &node, &owner, push, NOW_MS + 1).status(), MbxStatus::MbxOk);
        assert_eq!(s.relay_allowlist().unwrap(), Some(vec![[3; 32]]));

        // No proof, an unlisted IK, a stale proof, a proof for another MOK.
        assert_eq!(register(&mut s, &node, &MailboxKey::generate(), None, NOW), MbxStatus::MbxFriendsOnly);
        assert_eq!(register(&mut s, &node, &MailboxKey::generate(), Some(&stranger), NOW), MbxStatus::MbxFriendsOnly);
        assert_eq!(register(&mut s, &node, &MailboxKey::generate(), Some(&friend), NOW - 600), MbxStatus::MbxUnauthorized);
        let mok = MailboxKey::generate();
        let other_mok = MailboxKey::generate();
        let proof = sign_friend_proof(&friend, &node.to_bytes(), &other_mok.public(), NOW);
        let op = mailbox_request::Op::Register(MbxRegister { push_endpoint: String::new(), friend: Some(proof) });
        assert_eq!(s.mailbox(signed_mailbox_request(&mok, &node, op, NOW), None, NOW).status(), MbxStatus::MbxUnauthorized);

        // The friend and the admin get in.
        assert_eq!(register(&mut s, &node, &mok, Some(&friend), NOW), MbxStatus::MbxOk);
        assert_eq!(register(&mut s, &node, &MailboxKey::generate(), Some(&owner), NOW), MbxStatus::MbxOk);

        // Deposits stay unauthenticated (sealed sender, §5.4).
        let create = mailbox_request::Op::CreateInbox(MbxCreateInbox { inbox_id: vec![4; 32] });
        assert_eq!(s.mailbox(signed_mailbox_request(&mok, &node, create, NOW), None, NOW).status(), MbxStatus::MbxOk);
        let dep = MailboxRequest {
            auth: None,
            op: Some(mailbox_request::Op::Deposit(MbxDeposit { inbox_id: vec![4; 32], envelope: Envelope { version: 1, sealed: vec![1; 10] }.encode_to_vec() })),
        };
        assert_eq!(s.mailbox(dep, None, NOW).status(), MbxStatus::MbxOk);

        // Dropped from the allowlist: the account stops working.
        let empty = admin_request::Op::Allowlist(AdmSetAllowlist { contacts: vec![] });
        assert_eq!(admin(&mut s, &node, &owner, empty, NOW_MS + 2).status(), MbxStatus::MbxOk);
        let list = mailbox_request::Op::List(MbxList::default());
        assert_eq!(s.mailbox(signed_mailbox_request(&mok, &node, list, NOW), None, NOW).status(), MbxStatus::MbxFriendsOnly);
    }

    #[test]
    fn open_scope_needs_no_proof_and_helper_allowlist_is_local() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let mut s = Service::open_in_memory(node, Quotas::helper()).unwrap();
        assert_eq!(s.scope(), NodeScope::Open, "servers default to open");
        assert_eq!(register(&mut s, &node, &MailboxKey::generate(), None, NOW), MbxStatus::MbxOk);
        assert_eq!(s.relay_allowlist().unwrap(), None);

        let (mut h, node) = friends_node();
        let friend = IdentityKey::generate();
        h.set_allowlist(LOCAL_SOURCE, &[(friend.public(), Some([5; 32]))]).unwrap();
        assert_eq!(register(&mut h, &node, &MailboxKey::generate(), Some(&friend), NOW), MbxStatus::MbxOk);
        assert_eq!(h.relay_allowlist().unwrap(), Some(vec![[5; 32]]));
    }

    #[test]
    fn helper_quota_caps_accounts() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let mut s = Service::open_in_memory(node, Quotas { max_accounts: 2, ..Quotas::helper() }).unwrap();
        let first = MailboxKey::generate();
        assert_eq!(register(&mut s, &node, &first, None, NOW), MbxStatus::MbxOk);
        assert_eq!(register(&mut s, &node, &MailboxKey::generate(), None, NOW), MbxStatus::MbxOk);
        assert_eq!(register(&mut s, &node, &MailboxKey::generate(), None, NOW), MbxStatus::MbxQuota);
        assert_eq!(register(&mut s, &node, &first, None, NOW), MbxStatus::MbxOk, "re-register is fine");
    }

    #[test]
    fn unpair_and_add_admin() {
        let (mut s, node) = friends_node();
        let owner = IdentityKey::generate();
        let partner = IdentityKey::generate();
        pair(&mut s, &node, &owner);
        let add = admin_request::Op::AddAdmin(AdmAddAdmin { identity_key: partner.public().to_vec() });
        assert_eq!(admin(&mut s, &node, &owner, add, NOW_MS + 1).unwrap_stats().admins, 2);
        let push = admin_request::Op::Allowlist(AdmSetAllowlist { contacts: vec![allow(&partner)] });
        assert_eq!(admin(&mut s, &node, &partner, push, NOW_MS + 1).status(), MbxStatus::MbxOk);
        assert_eq!(admin(&mut s, &node, &partner, admin_request::Op::Unpair(AdmUnpair {}), NOW_MS + 2).status(), MbxStatus::MbxOk);
        assert_eq!(s.allowlisted_count().unwrap(), 0, "the leaving admin's entries go too");
        assert_eq!(s.pair_secret().unwrap(), None, "still one admin");
        assert_eq!(admin(&mut s, &node, &owner, admin_request::Op::Unpair(AdmUnpair {}), NOW_MS + 3).status(), MbxStatus::MbxOk);
        assert!(s.pair_secret().unwrap().is_some(), "no admins: a fresh QR");
    }

    trait UnwrapStats {
        fn unwrap_stats(self) -> NodeStats;
    }
    impl UnwrapStats for AdminResponse {
        fn unwrap_stats(self) -> NodeStats {
            assert_eq!(self.status(), MbxStatus::MbxOk, "{}", self.error);
            self.stats.unwrap()
        }
    }
}
