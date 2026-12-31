//! The letterbox (PROTOCOL.md §6.7): a port of a phone's onion service where
//! somebody who isn't a contact may leave one contact request. The invite
//! pass from the owner's code lets it in. Callers here never reach libp2p, so
//! nothing that a contact may do is open to them.

use std::io;
use std::sync::Arc;

use futures::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The letterbox's port at an onion service. The door has every other one.
pub const LETTERBOX_PORT: u16 = 4002;
/// The longest letter: many times what a contact request takes.
pub const MAX_LETTER: usize = 32 * 1024;
/// An invite pass, as in a contact card.
pub type Pass = [u8; mesh_crypto::PASS_LEN];

/// The first byte a caller sends.
const VERSION: u8 = 1;

/// What the letterbox says to a letter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LetterAnswer {
    /// The pass is unknown, over or used, or the letter is not a contact request.
    No = 0,
    Taken = 1,
    /// Something is wrong at the phone; the pass is still good.
    Later = 2,
}

impl LetterAnswer {
    fn from_byte(b: u8) -> io::Result<Self> {
        match b {
            0 => Ok(Self::No),
            1 => Ok(Self::Taken),
            2 => Ok(Self::Later),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "unknown answer from a letterbox")),
        }
    }
}

/// Leave `letter` with `pass`, and wait for the answer. Everything goes out
/// at once, as each round trip through Tor takes a second or more.
#[cfg_attr(not(feature = "tor"), allow(dead_code))]
pub(crate) async fn post<S: AsyncRead + AsyncWrite + Unpin>(io: &mut S, pass: &Pass, letter: &[u8]) -> io::Result<LetterAnswer> {
    if letter.len() > MAX_LETTER {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "letter too large"));
    }
    let mut out = Vec::with_capacity(1 + pass.len() + 3 + letter.len());
    out.push(VERSION);
    out.extend_from_slice(pass);
    crate::codec::push_len(&mut out, letter.len());
    out.extend_from_slice(letter);
    let sent = async {
        io.write_all(&out).await?;
        io.flush().await
    }
    .await;
    // Refused for its pass, a letter isn't read to the end: look for the
    // answer also when we couldn't send all of it.
    let mut answer = [0];
    match io.read_exact(&mut answer).await {
        Ok(()) => LetterAnswer::from_byte(answer[0]),
        Err(e) => Err(sent.err().unwrap_or(e)),
    }
}

type Knows = dyn Fn(&Pass) -> Option<bool> + Send + Sync;
type Take = dyn Fn(&Pass, &[u8]) -> LetterAnswer + Send + Sync;

/// What stands behind the letterbox. Both parts may block.
#[derive(Clone)]
#[cfg_attr(not(feature = "tor"), allow(dead_code))]
pub struct Letterbox {
    knows: Arc<Knows>,
    take: Arc<Take>,
}

impl Letterbox {
    /// `knows`: whether a pass is ours and not over, or `None` if that can't
    /// be told now. It may be used: the answer to its letter can have got
    /// lost. `take`: the letter that came with such a pass, or an empty one
    /// in place of one that is too long.
    pub fn new(
        knows: impl Fn(&Pass) -> Option<bool> + Send + Sync + 'static,
        take: impl Fn(&Pass, &[u8]) -> LetterAnswer + Send + Sync + 'static,
    ) -> Self {
        Self { knows: Arc::new(knows), take: Arc::new(take) }
    }
}

impl std::fmt::Debug for Letterbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Letterbox")
    }
}

#[cfg(any(feature = "tor", test))]
#[cfg_attr(not(feature = "tor"), allow(unused_imports))]
pub(crate) use host::Host;

#[cfg(any(feature = "tor", test))]
mod host {
    use std::collections::{HashMap, VecDeque};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, PoisonError};
    use std::time::Duration;

    use tokio::sync::{Semaphore, oneshot};
    use tokio::task::{AbortHandle, JoinSet, spawn_blocking};
    use tokio::time::timeout;

    use super::*;

    /// Callers at one time, all together: Tor doesn't tell them apart.
    pub(super) const MAX_CALLERS: usize = 8;
    /// For the pass. Ours sends it together with the call.
    pub(super) const PASS_TIME: Duration = Duration::from_secs(30);
    /// For the letter, once the pass is good.
    pub(super) const LETTER_TIME: Duration = Duration::from_secs(60);
    const ANSWER_TIME: Duration = Duration::from_secs(30);

    /// Serves the callers of a [`Letterbox`]. They are cut off when it is dropped.
    pub(crate) struct Host {
        letterbox: Letterbox,
        callers: JoinSet<()>,
        /// Oldest first.
        places: VecDeque<Place>,
        reading: Reading,
        /// Whoever is cut off while we look up their pass leaves that behind:
        /// it can't be stopped. So these are counted by themselves.
        lookups: Arc<Semaphore>,
    }

    /// The passes whose letter we are reading now. Dropping the sender ends that.
    type Reading = Arc<Mutex<HashMap<Pass, oneshot::Sender<()>>>>;

    struct Place {
        /// Whoever is here showed a good pass.
        passed: Arc<AtomicBool>,
        caller: AbortHandle,
    }

    impl Host {
        pub(crate) fn new(letterbox: Letterbox) -> Self {
            Self {
                letterbox,
                callers: JoinSet::new(),
                places: VecDeque::new(),
                reading: Arc::default(),
                lookups: Arc::new(Semaphore::new(MAX_CALLERS)),
            }
        }

        /// Serve a caller. With every place taken, they get that of the one
        /// who has been there longest without a good pass: ours show theirs
        /// at once, so it is the others who are waiting.
        pub(crate) fn serve<S, E>(&mut self, accept: impl Future<Output = Result<S, E>> + Send + 'static)
        where
            S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
            E: std::fmt::Display + Send + 'static,
        {
            while self.callers.try_join_next().is_some() {}
            self.places.retain(|p| !p.caller.is_finished());
            if self.places.len() >= MAX_CALLERS {
                let Some(i) = self.places.iter().position(|p| !p.passed.load(Ordering::Relaxed)) else { return };
                if let Some(p) = self.places.remove(i) {
                    p.caller.abort();
                }
            }
            let passed = Arc::new(AtomicBool::new(false));
            let (letterbox, reading, shown) = (self.letterbox.clone(), self.reading.clone(), passed.clone());
            let lookups = self.lookups.clone();
            let caller = self.callers.spawn(async move {
                let served = async {
                    let mut io = timeout(PASS_TIME, accept).await?.map_err(|e| io::Error::other(e.to_string()))?;
                    let answer = answer(&letterbox, &reading, &lookups, &shown, &mut io).await?;
                    timeout(ANSWER_TIME, async {
                        io.write_all(&[answer as u8]).await?;
                        io.close().await
                    })
                    .await??;
                    Ok::<_, io::Error>(answer)
                };
                match served.await {
                    Ok(LetterAnswer::No) => tracing::debug!("turned a letter away"),
                    Ok(answer) => tracing::info!(?answer, "a letter came"),
                    Err(e) => tracing::debug!(error = %e, "a caller left no letter"),
                }
            });
            self.places.push_back(Place { passed, caller });
        }

        #[cfg(test)]
        pub(super) fn callers(&mut self) -> usize {
            while self.callers.try_join_next().is_some() {}
            self.callers.len()
        }
    }

    /// Read the pass, and the letter only if the pass is good.
    async fn answer<S: AsyncRead + Unpin>(
        letterbox: &Letterbox,
        reading: &Reading,
        lookups: &Arc<Semaphore>,
        passed: &AtomicBool,
        io: &mut S,
    ) -> io::Result<LetterAnswer> {
        let mut head = [0; 1 + mesh_crypto::PASS_LEN];
        timeout(PASS_TIME, io.read_exact(&mut head)).await??;
        let [version, pass @ ..] = head;
        if version != VERSION {
            return Ok(LetterAnswer::No);
        }
        let Ok(place) = lookups.clone().try_acquire_owned() else { return Ok(LetterAnswer::Later) };
        let knows = letterbox.knows.clone();
        let known = spawn_blocking(move || {
            let _place = place;
            knows(&pass)
        });
        match known.await? {
            Some(true) => passed.store(true, Ordering::Relaxed),
            Some(false) => return Ok(LetterAnswer::No),
            None => return Ok(LetterAnswer::Later),
        }
        // One caller for each pass, so that nobody takes every place with
        // one. The last to come: whoever only holds the place open doesn't
        // keep the pass from the one it was meant for.
        let (here, replaced) = oneshot::channel();
        {
            let mut reading = reading.lock().unwrap_or_else(PoisonError::into_inner);
            reading.retain(|_, caller| !caller.is_closed());
            reading.insert(pass, here);
        }
        let letter = tokio::select! {
            letter = timeout(LETTER_TIME, crate::codec::read_frame(io, MAX_LETTER)) => match letter? {
                // Longer than any contact request. An empty letter stands in
                // for it: that isn't one either, so the pass is over (§6.7).
                Err(e) if e.kind() == io::ErrorKind::InvalidData => Vec::new(),
                letter => letter?,
            },
            _ = replaced => return Err(io::Error::other("somebody else came with the same pass")),
        };
        let take = letterbox.take.clone();
        Ok(spawn_blocking(move || take(&pass, &letter)).await?)
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::Mutex;
    use std::time::Duration;

    use tokio::io::DuplexStream;
    use tokio::time::sleep;
    use tokio_util::compat::{Compat, TokioAsyncReadCompatExt};

    use super::host::{LETTER_TIME, MAX_CALLERS, PASS_TIME};
    use super::*;

    const GOOD: Pass = [7; 16];
    const ALSO_GOOD: Pass = [8; 16];
    const WRONG: Pass = [9; 16];
    /// The phone can't look this one up.
    const ASLEEP: Pass = [10; 16];
    const NOTHING: [u8; 0] = [];

    type Letters = Arc<Mutex<Vec<(Pass, Vec<u8>)>>>;

    /// A letterbox that knows two passes, and the letters it got.
    fn letterbox() -> (Host, Letters) {
        let taken = Letters::default();
        let letters = taken.clone();
        let host = Host::new(Letterbox::new(
            |pass| (*pass != ASLEEP).then(|| [GOOD, ALSO_GOOD].contains(pass)),
            move |pass, letter| {
                letters.lock().unwrap().push((*pass, letter.to_vec()));
                if letter.is_empty() { LetterAnswer::No } else { LetterAnswer::Taken }
            },
        ));
        (host, taken)
    }

    fn call(host: &mut Host) -> Compat<DuplexStream> {
        let (caller, phone) = tokio::io::duplex(1024);
        host.serve(async move { Ok::<_, Infallible>(phone.compat()) });
        caller.compat()
    }

    /// Different bytes for each seed, the same on every run.
    fn fill(seed: u8, out: &mut [u8]) {
        let mut x = u64::from(seed).wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for b in out {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            *b = x as u8;
        }
    }

    /// How the phone ends a call, with what it said before.
    async fn end(mut call: Compat<DuplexStream>) -> Vec<u8> {
        let mut said = Vec::new();
        let _ = call.read_to_end(&mut said).await;
        said
    }

    #[tokio::test]
    async fn takes_a_letter_with_a_good_pass() {
        let (mut host, taken) = letterbox();
        for letter in [vec![1; 700], vec![2; MAX_LETTER]] {
            assert_eq!(post(&mut call(&mut host), &GOOD, &letter).await.unwrap(), LetterAnswer::Taken);
            assert_eq!(taken.lock().unwrap().pop(), Some((GOOD, letter)));
        }
    }

    /// The letter of somebody with a wrong pass isn't even read, however
    /// much of it is on its way.
    #[tokio::test]
    async fn a_wrong_pass_is_turned_away() {
        let (mut host, taken) = letterbox();
        assert_eq!(post(&mut call(&mut host), &WRONG, &vec![1; MAX_LETTER]).await.unwrap(), LetterAnswer::No);
        // Nor is anything in a version we don't know.
        let mut other = call(&mut host);
        other.write_all(&[2]).await.unwrap();
        other.write_all(&GOOD).await.unwrap();
        assert_eq!(end(other).await, [0]);
        // A phone that can't tell right now doesn't say no.
        assert_eq!(post(&mut call(&mut host), &ASLEEP, b"hello").await.unwrap(), LetterAnswer::Later);
        assert!(taken.lock().unwrap().is_empty());
    }

    /// Whatever comes in, nobody gets further than the pass without one.
    #[tokio::test]
    async fn junk_gets_nowhere() {
        let (mut host, taken) = letterbox();
        for i in 0..200u8 {
            let mut junk = [0; 64];
            fill(i, &mut junk);
            junk[0] = i % 3;
            let mut caller = call(&mut host);
            caller.write_all(&junk[..usize::from(i) % 65]).await.unwrap();
            caller.close().await.unwrap();
            assert!([&[][..], &[0]].contains(&end(caller).await.as_slice()));
        }
        assert!(taken.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_letter_has_a_size_limit() {
        let (mut host, taken) = letterbox();
        assert!(post(&mut call(&mut host), &GOOD, &vec![1; MAX_LETTER + 1]).await.is_err(), "we don't send it");
        // Somebody else says that 4 GB follow, or a length without an end.
        for len in [&[0xff, 0xff, 0xff, 0xff, 0x0f][..], &[0xff; 11]] {
            let mut other = call(&mut host);
            other.write_all(&[&[VERSION][..], &GOOD, len].concat()).await.unwrap();
            assert_eq!(end(other).await, [0], "turned away at once");
            assert_eq!(taken.lock().unwrap().pop(), Some((GOOD, Vec::new())), "and the phone hears of it, to end the pass");
        }
        // Whoever is cut off on the way may come again.
        let mut other = call(&mut host);
        other.write_all(&[&[VERSION][..], &GOOD, &[9, b'h']].concat()).await.unwrap();
        other.close().await.unwrap();
        assert_eq!(end(other).await, NOTHING);
        assert!(taken.lock().unwrap().is_empty());
        assert_eq!(post(&mut call(&mut host), &GOOD, b"hello").await.unwrap(), LetterAnswer::Taken);
    }

    /// Callers who say nothing neither stay nor keep others out.
    #[tokio::test(start_paused = true)]
    async fn silent_callers_make_room() {
        let (mut host, _taken) = letterbox();
        let silent: Vec<_> = (0..MAX_CALLERS * 3).map(|_| call(&mut host)).collect();
        sleep(Duration::from_millis(1)).await;
        assert_eq!(host.callers(), MAX_CALLERS);
        assert_eq!(post(&mut call(&mut host), &GOOD, b"hello").await.unwrap(), LetterAnswer::Taken);
        sleep(PASS_TIME + Duration::from_secs(1)).await;
        assert_eq!(host.callers(), 0);
        for call in silent {
            assert_eq!(end(call).await, NOTHING);
        }
    }

    /// One pass holds one place, so its owner can't fill the box, and nor
    /// can they keep somebody else with the same pass out.
    #[tokio::test(start_paused = true)]
    async fn a_pass_is_good_for_one_caller_at_a_time() {
        let (mut host, taken) = letterbox();
        let show = [&[VERSION][..], &GOOD].concat();
        let mut slow = call(&mut host);
        slow.write_all(&show).await.unwrap();
        sleep(Duration::from_millis(1)).await;
        // Those who come after don't take the place of somebody with a pass.
        let silent: Vec<_> = (0..MAX_CALLERS * 2).map(|_| call(&mut host)).collect();
        assert_eq!(post(&mut call(&mut host), &ALSO_GOOD, b"hello").await.unwrap(), LetterAnswer::Taken);
        slow.write_all(&[2, b'h', b'i']).await.unwrap();
        assert_eq!(end(slow).await, [1]);
        assert_eq!(*taken.lock().unwrap(), [(ALSO_GOOD, b"hello".to_vec()), (GOOD, b"hi".to_vec())]);

        drop(silent);
        let mut held_open = Vec::new();
        for _ in 0..MAX_CALLERS * 2 {
            let mut caller = call(&mut host);
            caller.write_all(&show).await.unwrap();
            held_open.push(caller);
            sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(host.callers(), 1, "only the last one is left");
        assert_eq!(post(&mut call(&mut host), &GOOD, b"hello").await.unwrap(), LetterAnswer::Taken);
        sleep(Duration::from_millis(1)).await;
        assert_eq!(host.callers(), 0);

        let mut slow = call(&mut host);
        slow.write_all(&[&show[..], &[2, b'h']].concat()).await.unwrap();
        sleep(LETTER_TIME + Duration::from_secs(1)).await;
        assert_eq!(end(slow).await, NOTHING);
    }

    /// While the phone is slow to look passes up, callers can't pile up such
    /// work by taking each other's places.
    #[tokio::test]
    async fn only_so_many_lookups_at_once() {
        let (busy, most) = (Arc::new(Mutex::new((0, 0))), MAX_CALLERS);
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (seen, wait) = (busy.clone(), Mutex::new(wait));
        let mut host = Host::new(Letterbox::new(
            move |_| {
                {
                    let mut seen = seen.lock().unwrap();
                    seen.0 += 1;
                    seen.1 = seen.1.max(seen.0);
                }
                let _ = wait.lock().unwrap().recv(); // until the test lets it go
                seen.lock().unwrap().0 -= 1;
                Some(false)
            },
            |_, _| LetterAnswer::Taken,
        ));
        let mut calls = Vec::new();
        for _ in 0..most * 3 {
            let mut caller = call(&mut host);
            caller.write_all(&[&[VERSION][..], &GOOD].concat()).await.unwrap();
            calls.push(caller);
            sleep(Duration::from_millis(2)).await;
        }
        assert_eq!(end(calls.pop().unwrap()).await, [LetterAnswer::Later as u8], "no room for the last one");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while busy.lock().unwrap().0 < most {
            assert!(tokio::time::Instant::now() < deadline);
            sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(*busy.lock().unwrap(), (most, most));
        drop(go); // all of them go on
        while busy.lock().unwrap().0 > 0 {
            assert!(tokio::time::Instant::now() < deadline);
            sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(post(&mut call(&mut host), &GOOD, b"hello").await.unwrap(), LetterAnswer::No, "there is room again");
    }

    /// Callers are cut off with the network.
    #[tokio::test]
    async fn ends_with_its_host() {
        let (mut host, _taken) = letterbox();
        let caller = call(&mut host);
        drop(host);
        assert_eq!(end(caller).await, NOTHING);
    }
}
