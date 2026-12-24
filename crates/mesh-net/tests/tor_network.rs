//! Our onion service over the real Tor network (docs/TOR_PLAN.md, T5). It
//! needs the internet and takes minutes, so it only runs by hand:
//!
//! ```bash
//! cargo test -p mesh-net --features tor --test tor_network -- --ignored --nocapture
//! ```

#![cfg(feature = "tor")]

use std::path::Path;
use std::time::{Duration, Instant};

use mesh_net::{NetConfig, NetEvent, ONION_NAME, TorConfig, TorState, is_onion, spawn};
use mesh_proto::{MailboxRequest, MailboxResponse};
use tokio::time::{sleep, timeout};

/// For one step. Most take a minute or two; a bad circuit, far more.
const PATIENCE: Duration = Duration::from_secs(10 * 60);

/// A helper with an onion service, its keys kept in `dir`.
fn helper(dir: &Path) -> NetConfig {
    let mut cfg = NetConfig::phone_node(0);
    cfg.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    cfg.upnp = false;
    cfg.tor = Some(TorConfig {
        dir: dir.join("helper"),
        onion_port: Some(4001),
        onion_name: ONION_NAME.into(),
        on_demand: false,
    });
    cfg
}

/// A phone that knows only the helper's onion address reaches it, and the
/// address is still the same after the helper restarts.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the real Tor network"]
async fn reaches_a_helper_through_its_onion_address() {
    let dir = std::env::temp_dir().join(format!("mesh-tor-network-{}", std::process::id()));

    let started = Instant::now();
    let (host, mut events) = spawn(&[51; 32], helper(&dir)).unwrap();
    let answering = tokio::spawn(async move {
        while let Some(ev) = events.recv().await {
            if let NetEvent::Mailbox { reply, .. } = ev {
                reply.send(MailboxResponse::default());
            }
        }
    });
    let onion = host.addresses().await.unwrap().onion.expect("an onion address");
    timeout(PATIENCE, async {
        loop {
            let tor = host.addresses().await.unwrap().tor.expect("a Tor status");
            assert_ne!(tor.state, TorState::Failed);
            if tor.state == TorState::Reachable {
                break;
            }
            sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .expect("the onion service was not published");
    println!("published after {} s", started.elapsed().as_secs());

    let mut cfg = NetConfig::client();
    cfg.listen = Vec::new();
    cfg.mdns = false;
    cfg.autonat = false;
    cfg.tor = Some(TorConfig { dir: dir.join("phone"), onion_port: None, onion_name: ONION_NAME.into(), on_demand: true });
    let (phone, _phone_events) = spawn(&[52; 32], cfg).unwrap();
    let started = Instant::now();
    timeout(PATIENCE, async {
        while let Err(e) = phone.dial(host.peer_id(), vec![onion.clone()]).await {
            println!("could not connect, trying again: {e}");
            sleep(Duration::from_secs(5)).await;
        }
    })
    .await
    .expect("no connection through Tor");
    println!("connected after {} s, starting Tor included", started.elapsed().as_secs());

    let conns = phone.connections(host.peer_id()).await.unwrap();
    assert!(conns.iter().any(|c| is_onion(&c.remote) && !c.relayed), "{conns:?}");
    timeout(PATIENCE, phone.mailbox(host.peer_id(), Vec::new(), MailboxRequest::default()))
        .await
        .expect("no answer through Tor")
        .unwrap();
    let used = host.addresses().await.unwrap().tor.unwrap().bytes;
    println!("the helper used {} KB", used / 1000);
    assert!(used > 0);

    // The restart also has to wait for the old service to let go of its files.
    drop(host);
    answering.await.unwrap();
    let (again, _again_events) = spawn(&[51; 32], helper(&dir)).unwrap();
    assert_eq!(again.addresses().await.unwrap().onion, Some(onion), "the address survives a restart");

    let _ = std::fs::remove_dir_all(&dir);
}
