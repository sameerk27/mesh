//! Requests to other people's mailboxes (PROTOCOL.md §7.2): leaving mail or
//! media, reading a group's media, claiming a one-time key. Their node has to
//! serve them, but it is not to learn whose phone they come from, and the
//! Noise handshake would tell it our PeerId. So each such node gets a
//! connection of its own, under a key made for it and thrown away with it.
//! These swarms only dial: they listen nowhere, and tell nobody anything.

use std::collections::HashMap;

use futures::StreamExt;
use libp2p::request_response::{self, OutboundRequestId};
use libp2p::swarm::{self, SwarmEvent};
use libp2p::{Multiaddr, PeerId, Swarm, identity};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::behaviour::{GuestBehaviour, GuestBehaviourEvent};
use crate::config::NetConfig;
use crate::net::{Inbound, Kind, Outbound};
use crate::tor;
use crate::{NetError, Result};

type Reply = oneshot::Sender<Result<Inbound>>;

/// One request, and who waits for the answer.
pub(crate) struct Errand {
    pub addrs: Vec<Multiaddr>,
    pub req: Outbound,
    pub reply: Reply,
}

/// The connections as a stranger that are open now, by node. Dropping this
/// ends them.
pub(crate) struct Guests {
    cfg: NetConfig,
    tor: Option<tor::Guests>,
    open: HashMap<PeerId, mpsc::UnboundedSender<Errand>>,
    tasks: JoinSet<()>,
}

impl Guests {
    pub(crate) fn new(cfg: NetConfig, tor: Option<tor::Guests>) -> Self {
        Self { cfg, tor, open: HashMap::new(), tasks: JoinSet::new() }
    }

    /// Send `errand` to `node`, on the connection we have there or a new one.
    pub(crate) fn send(&mut self, node: PeerId, errand: Errand) {
        while self.tasks.try_join_next().is_some() {}
        self.open.retain(|_, guest| !guest.is_closed());
        let errand = match self.open.get(&node) {
            Some(guest) => match guest.send(errand) {
                Ok(()) => return,
                Err(closed) => closed.0,
            },
            None => errand,
        };
        self.start(node, errand);
    }

    fn start(&mut self, node: PeerId, errand: Errand) {
        let swarm = match self.swarm() {
            Ok(swarm) => swarm,
            Err(e) => {
                let _ = errand.reply.send(Err(NetError::Transport(e.to_string())));
                return;
            }
        };
        let (guest, errands) = mpsc::unbounded_channel();
        let _ = guest.send(errand);
        self.open.insert(node, guest);
        self.tasks.spawn(run(swarm, node, errands));
    }

    fn swarm(&self) -> std::result::Result<Swarm<GuestBehaviour>, Box<dyn std::error::Error + Send + Sync>> {
        let key = identity::Keypair::generate_ed25519();
        let tor = match &self.tor {
            Some(tor) => tor(&key)?,
            None => tor::Optional::none(),
        };
        let (transport, relay_client) = crate::transport::build(&key, tor)?;
        let config = swarm::Config::with_tokio_executor().with_idle_connection_timeout(self.cfg.idle_timeout);
        Ok(Swarm::new(transport, GuestBehaviour::new(relay_client, &self.cfg), key.public().to_peer_id(), config))
    }
}

/// Serve the errands to one node until its connection is gone and nobody
/// waits for anything. The next one starts anew, as somebody else.
async fn run(mut swarm: Swarm<GuestBehaviour>, node: PeerId, mut errands: mpsc::UnboundedReceiver<Errand>) {
    let mut pending: HashMap<(Kind, OutboundRequestId), Reply> = HashMap::new();
    let mut more = true;
    loop {
        tokio::select! {
            errand = errands.recv(), if more => match errand {
                Some(Errand { addrs, req, reply }) => {
                    let b = swarm.behaviour_mut();
                    let id = match req {
                        Outbound::Mailbox(r) => (Kind::Mailbox, b.mailbox.send_request_with_addresses(&node, r, addrs)),
                        Outbound::Keys(r) => (Kind::Keys, b.keys.send_request_with_addresses(&node, r, addrs)),
                        _ => {
                            let _ = reply.send(Err(NetError::Protocol("not a request for a stranger to make")));
                            continue;
                        }
                    };
                    pending.insert(id, reply);
                }
                None => more = false,
            },
            ev = swarm.select_next_some() => {
                let answered = match ev {
                    SwarmEvent::Behaviour(GuestBehaviourEvent::Mailbox(e)) => outcome(Kind::Mailbox, e, Inbound::Mailbox),
                    SwarmEvent::Behaviour(GuestBehaviourEvent::Keys(e)) => outcome(Kind::Keys, e, Inbound::Keys),
                    _ => None,
                };
                if let Some((id, answer)) = answered
                    && let Some(reply) = pending.remove(&id)
                {
                    let _ = reply.send(answer);
                }
            }
        }
        if pending.is_empty() {
            if !more {
                return;
            }
            if swarm.connected_peers().next().is_none() {
                // What was sent before this still comes.
                errands.close();
            }
        }
    }
}

fn outcome<Req, Resp>(
    kind: Kind,
    ev: request_response::Event<Req, Resp>,
    wrap: fn(Resp) -> Inbound,
) -> Option<((Kind, OutboundRequestId), Result<Inbound>)> {
    use request_response::{Event, Message};
    match ev {
        Event::Message { message: Message::Response { request_id, response }, .. } => Some(((kind, request_id), Ok(wrap(response)))),
        Event::OutboundFailure { request_id, error, .. } => {
            Some(((kind, request_id), Err(NetError::Request(error.to_string()))))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use mesh_proto::{KeysRequest, KeysResponse, MailboxAuth, MailboxRequest, MailboxResponse};
    use tokio::sync::mpsc::Receiver;
    use tokio::time::{sleep, timeout};

    use crate::{Multiaddr, NetConfig, NetEvent, NetHandle, PeerId, spawn};

    fn local(mut cfg: NetConfig) -> NetConfig {
        cfg.mdns = false;
        cfg.autonat = false;
        cfg.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
        cfg
    }

    /// A node that answers everything, and who asked it, in order.
    async fn node(seed: u8) -> (NetHandle, Vec<Multiaddr>, Receiver<PeerId>) {
        let (node, mut events) = spawn(&[seed; 32], local(NetConfig::node(0))).unwrap();
        let (callers, seen) = tokio::sync::mpsc::channel(100);
        tokio::spawn(async move {
            while let Some(ev) = events.recv().await {
                match ev {
                    NetEvent::Mailbox { peer, reply, .. } => {
                        reply.send(MailboxResponse::default());
                        callers.send(peer).await.unwrap();
                    }
                    NetEvent::Keys { peer, reply, .. } => {
                        reply.send(KeysResponse::default());
                        callers.send(peer).await.unwrap();
                    }
                    _ => {}
                }
            }
        });
        for _ in 0..200 {
            let listen = node.addresses().await.unwrap().listen;
            if !listen.is_empty() {
                return (node, listen, seen);
            }
            sleep(Duration::from_millis(20)).await;
        }
        panic!("never listened");
    }

    /// §5.4: whoever keeps a mailbox doesn't learn whose phone leaves mail
    /// there. Only requests that we sign ourselves come from our own.
    #[tokio::test(flavor = "multi_thread")]
    async fn mailboxes_dont_see_whose_phone_it_is() {
        let ((one, at_one, mut seen_one), (two, at_two, mut seen_two)) = (node(61).await, node(62).await);
        let mut cfg = local(NetConfig::client());
        cfg.idle_timeout = Duration::from_millis(300);
        let (phone, _events) = spawn(&[63; 32], cfg).unwrap();
        // Also while we are connected there as ourselves, as for our own mail.
        phone.dial(one.peer_id(), at_one.clone()).await.unwrap();
        // What we sign with our mailbox key is about our own mailbox.
        let ours = MailboxRequest { auth: Some(MailboxAuth::default()), op: None };
        phone.mailbox(one.peer_id(), at_one.clone(), ours).await.unwrap();
        assert_eq!(seen_one.recv().await.unwrap(), phone.peer_id());

        let deposit = MailboxRequest::default;
        phone.mailbox(one.peer_id(), at_one.clone(), deposit()).await.unwrap();
        let first = seen_one.recv().await.unwrap();
        assert_ne!(first, phone.peer_id());
        phone.keys(one.peer_id(), at_one.clone(), KeysRequest::default()).await.unwrap();
        assert_eq!(seen_one.recv().await.unwrap(), first, "the same connection serves both");

        // Another node can't tell that it is the same person.
        phone.mailbox(two.peer_id(), at_two, deposit()).await.unwrap();
        let elsewhere = seen_two.recv().await.unwrap();
        assert!(elsewhere != phone.peer_id() && elsewhere != first);

        // Nor can the same one, once that connection is gone.
        timeout(Duration::from_secs(10), async {
            while !one.connections(first).await.unwrap().is_empty() {
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("an unused connection closes");
        phone.mailbox(one.peer_id(), at_one, deposit()).await.unwrap();
        let later = seen_one.recv().await.unwrap();
        assert!(later != phone.peer_id() && later != first);
    }

    /// A node we are connected to is reached where we are connected, also if
    /// the address in the contact's card doesn't work from here. An address
    /// that is no good fails, and doesn't stand in the way of the next one.
    #[tokio::test(flavor = "multi_thread")]
    async fn takes_the_way_we_know() {
        let (node, listen, mut seen) = node(64).await;
        let (phone, _events) = spawn(&[65; 32], local(NetConfig::client())).unwrap();
        let nowhere: Vec<Multiaddr> = vec!["/ip4/127.0.0.1/tcp/9".parse().unwrap()];
        let ask = |addrs| phone.mailbox(node.peer_id(), addrs, MailboxRequest::default());
        assert!(ask(nowhere.clone()).await.is_err());
        ask(listen.clone()).await.unwrap();
        assert_ne!(seen.recv().await.unwrap(), phone.peer_id());

        let (other, _events) = spawn(&[66; 32], local(NetConfig::client())).unwrap();
        other.dial(node.peer_id(), listen).await.unwrap();
        other.mailbox(node.peer_id(), nowhere, MailboxRequest::default()).await.unwrap();
        assert_ne!(seen.recv().await.unwrap(), other.peer_id());
    }
}
