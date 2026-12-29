//! Two phones over the real Tor network (docs/TOR_PLAN.md, T5; PROTOCOL.md
//! §6.6 and §6.7). It needs the internet and takes minutes, so it only runs
//! by hand:
//!
//! ```bash
//! cargo test -p mesh-net --features tor --test tor_network -- --ignored --nocapture
//! ```

#![cfg(feature = "tor")]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mesh_net::{
    LetterAnswer, Letterbox, Multiaddr, NetConfig, NetEvent, ONION_NAME, OnionGate, Pass, Protocol, TorConfig, TorState,
    is_onion, spawn,
};
use mesh_proto::{Envelope, MsgAck};
use tokio::time::{sleep, timeout};

/// For one step. Most take a minute or two; a bad circuit, far more.
const PATIENCE: Duration = Duration::from_secs(10 * 60);
const PASS: Pass = [53; 16];

/// A phone with nothing but Tor, its keys kept in `dir`.
fn phone(dir: &Path, onion_port: Option<u16>) -> NetConfig {
    let mut cfg = NetConfig::client();
    cfg.listen = Vec::new();
    cfg.mdns = false;
    cfg.autonat = false;
    cfg.tor =
        Some(TorConfig { dir: dir.into(), onion_port, onion_name: ONION_NAME.into(), on_demand: onion_port.is_none() });
    cfg
}

/// A stranger who knows only Alice's onion address can't get in at the door,
/// but leaves a letter, and gets in once she has accepted. Her address is
/// still the same after a restart.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the real Tor network"]
async fn leaves_a_letter_and_gets_in_once_accepted() {
    let dir = std::env::temp_dir().join(format!("mesh-tor-network-{}", std::process::id()));
    let accepted = Arc::new(AtomicBool::new(false));
    let alices = || {
        let accepted = accepted.clone();
        let mut cfg = phone(&dir.join("alice"), Some(4001));
        cfg.onion_gate = Some(OnionGate::new(move |_| accepted.load(Ordering::Relaxed)));
        cfg.letterbox = Some(Letterbox::new(
            |pass| Some(*pass == PASS),
            |_, letter| if letter == [7; 5_000] { LetterAnswer::Taken } else { LetterAnswer::No },
        ));
        cfg
    };

    let started = Instant::now();
    let (alice, mut events) = spawn(&[51; 32], alices()).unwrap();
    let answering = tokio::spawn(async move {
        while let Some(ev) = events.recv().await {
            if let NetEvent::Envelope { reply, .. } = ev {
                reply.send(MsgAck::default());
            }
        }
    });
    let onion = alice.addresses().await.unwrap().onion.expect("an onion address");
    timeout(PATIENCE, async {
        loop {
            let tor = alice.addresses().await.unwrap().tor.expect("a Tor status");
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

    let (bob, _bobs_events) = spawn(&[52; 32], phone(&dir.join("bob"), None)).unwrap();
    // As in a contact card, without the peer.
    let address: Multiaddr = onion.iter().filter(|p| !matches!(p, Protocol::P2p(_))).collect();
    let post = async |pass: Pass, letter: Vec<u8>| {
        let started = Instant::now();
        let answer = timeout(PATIENCE, async {
            loop {
                match bob.post_letter(&address, pass, letter.clone()).await {
                    Ok(answer) => break answer,
                    Err(e) => println!("no answer from the letterbox, trying again: {e}"),
                }
                sleep(Duration::from_secs(5)).await;
            }
        });
        let answer = answer.await.expect("no answer from the letterbox");
        println!("the letterbox said {answer:?} after {:.1} s", started.elapsed().as_secs_f32());
        answer
    };
    assert_eq!(post([54; 16], vec![7; 30_000]).await, LetterAnswer::No, "a wrong pass");
    assert_eq!(post(PASS, vec![8; 100]).await, LetterAnswer::No, "a wrong letter");
    assert_eq!(post(PASS, vec![7; 5_000]).await, LetterAnswer::Taken);

    // Tor works, as we have just seen: it is the door that keeps Bob out.
    let refused = timeout(PATIENCE, bob.send_envelope(alice.peer_id(), vec![onion.clone()], Envelope::default())).await;
    println!("before she accepts: {:?}", refused.expect("an answer").expect_err("a stranger got in"));

    accepted.store(true, Ordering::Relaxed);
    let started = Instant::now();
    timeout(PATIENCE, async {
        while let Err(e) = bob.send_envelope(alice.peer_id(), vec![onion.clone()], Envelope::default()).await {
            println!("could not connect, trying again: {e}");
            sleep(Duration::from_secs(5)).await;
        }
    })
    .await
    .expect("no connection through Tor");
    println!("let in after {:.1} s", started.elapsed().as_secs_f32());
    let conns = bob.connections(alice.peer_id()).await.unwrap();
    assert!(conns.iter().any(|c| is_onion(&c.remote) && !c.relayed), "{conns:?}");
    let used = alice.addresses().await.unwrap().tor.unwrap().bytes;
    println!("Alice used {} KB", used / 1000);
    assert!(used > 0);

    // The restart also has to wait for the old service to let go of its files.
    drop(alice);
    answering.await.unwrap();
    let (again, _again_events) = spawn(&[51; 32], alices()).unwrap();
    assert_eq!(again.addresses().await.unwrap().onion, Some(onion), "the address survives a restart");

    let _ = std::fs::remove_dir_all(&dir);
}
