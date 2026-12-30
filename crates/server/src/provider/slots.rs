//! Sharing a provider that can only generate a few replies at once between the sessions that want it.
//!
//! A server like `llama-server` keeps a cache of the prompt in each of its slots, so a request carrying on a conversation already in a slot only processes what's new.
//! With more sessions than slots, letting every session's request through as it comes makes them take turns, each evicting another's cache, so every reply processes its whole conversation again.
//! So a session keeps the slot it's given for as long as it keeps running, through its tool calls and the replies after them, and only gives it up once it goes idle, or once it has held it for [`Slots::share_after`] while another session waits.
//! Once a tool has run for [`AWAITING_AFTER`], it gives it up sooner to a session waiting to answer a message from it, since the tool may well be waiting for that answer, such as by sleeping, which it would otherwise wait out while keeping the only slot that could produce it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use fools_bar_protocol::SessionId;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::Instant;

/// How long a tool runs before the session holding a slot is taken to be waiting, in it, for the answer of a session waiting for the slot, rather than running a command that's soon done, such as the one that sent the message being answered.
pub(crate) const AWAITING_AFTER: Duration = Duration::from_secs(10);

/// A provider's slots, handed out to sessions first come, first served.
pub struct Slots {
    semaphore: Arc<Semaphore>,
    waiting: watch::Sender<Waiting>,
    share_after: Duration,
}

/// The sessions waiting for a slot.
#[derive(Default)]
struct Waiting {
    /// How many count towards a slot being [wanted](Slot::wanted) for having been held long enough.
    count: usize,
    /// For each session, how many of those waiting are to answer messages from it, however long they've waited.
    owed: HashMap<SessionId, usize>,
}

impl Waiting {
    fn owes(&self, session: &SessionId) -> bool {
        self.owed.contains_key(session)
    }
}

impl Slots {
    /// `count` slots, each held by a session until it goes idle, or until it has had it for `share_after` while another waits.
    pub fn new(count: usize, share_after: Duration) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(count)),
            waiting: watch::Sender::new(Waiting::default()),
            share_after,
        }
    }

    /// How long a session may keep a slot while another session waits for one.
    pub fn share_after(&self) -> Duration {
        self.share_after
    }

    /// Waits for a slot for the session `holder`, behind every session that started waiting earlier.
    ///
    /// A session waiting counts towards a slot being [wanted](Slot::wanted), unless it's `requeued`, having just given its own up, until it has waited [`Slots::share_after`] too.
    /// Otherwise giving a slot up to one session would make the next holder give its up to the one that gave way, and so on through every slot, evicting every cache for one newcomer.
    pub(crate) async fn acquire(&self, holder: &SessionId, requeued: bool) -> Slot<'_> {
        let permit = match self.semaphore.clone().try_acquire_owned() {
            Ok(permit) => Ok(permit),
            Err(_) => {
                let acquire = self.semaphore.clone().acquire_owned();
                tokio::pin!(acquire);
                // Counted out again however the wait ends, including by being dropped.
                let mut _waiting = None;
                if requeued {
                    tokio::select! {
                        permit = &mut acquire => return self.slot(holder, permit),
                        () = tokio::time::sleep(self.share_after) => {}
                    }
                }
                self.waiting.send_modify(|w| w.count += 1);
                _waiting = Some(scopeguard(|| self.waiting.send_modify(|w| w.count -= 1)));
                acquire.await
            }
        };
        self.slot(holder, permit)
    }

    /// Records a session waiting for a slot to answer messages from `sessions`, until the guard returned is dropped, making their slots [wanted while a tool runs](Slot::until_wanted).
    pub(crate) fn owe(&self, sessions: Vec<SessionId>) -> impl Drop + '_ {
        self.waiting.send_modify(|w| {
            for session in &sessions {
                *w.owed.entry(session.clone()).or_default() += 1;
            }
        });
        scopeguard(move || {
            self.waiting.send_modify(|w| {
                for session in &sessions {
                    if let Some(n) = w.owed.get_mut(session) {
                        *n -= 1;
                        if *n == 0 {
                            w.owed.remove(session);
                        }
                    }
                }
            })
        })
    }

    fn slot(
        &self,
        holder: &SessionId,
        permit: Result<OwnedSemaphorePermit, tokio::sync::AcquireError>,
    ) -> Slot<'_> {
        let permit = permit.expect("the semaphore is never closed");
        Slot {
            slots: self,
            holder: holder.clone(),
            _permit: permit,
            since: Instant::now(),
        }
    }
}

/// A slot held by a session, given back when dropped.
pub(crate) struct Slot<'a> {
    slots: &'a Slots,
    /// The session holding it.
    holder: SessionId,
    _permit: OwnedSemaphorePermit,
    since: Instant,
}

impl Slot<'_> {
    /// Whether the session should give the slot up before its next reply, having held it for long enough while another session waits.
    ///
    /// A session waiting to answer the holder doesn't make it wanted here, as the holder replying is likely to be it saying what it's sent, or ending the run that left that session waiting, not waiting for the answer.
    pub(crate) fn wanted(&self) -> bool {
        let waiting = self.slots.waiting.borrow();
        waiting.count > 0 && self.since.elapsed() >= self.slots.share_after
    }

    /// Waits until the session should give the slot up while a tool that started `running` runs: once it's [wanted](Slot::wanted), or once a session waiting is to answer it and the tool has run for [`AWAITING_AFTER`], as it may be waiting for that answer.
    pub(crate) async fn until_wanted(&self, running: Instant) {
        let owed = async {
            tokio::time::sleep_until(running + AWAITING_AFTER).await;
            let mut owed = self.slots.waiting.subscribe();
            let _ = owed.wait_for(|w| w.owes(&self.holder)).await;
        };
        let shared = async {
            match self.since.checked_add(self.slots.share_after) {
                Some(at) => tokio::time::sleep_until(at).await,
                // So long it never comes.
                None => std::future::pending().await,
            }
            let mut waiting = self.slots.waiting.subscribe();
            let _ = waiting.wait_for(|w| w.count > 0).await;
        };
        tokio::select! {
            () = owed => {}
            () = shared => {}
        }
    }
}

/// Runs `f` when dropped.
fn scopeguard(f: impl FnOnce()) -> impl Drop {
    struct Guard<F: FnOnce()>(Option<F>);
    impl<F: FnOnce()> Drop for Guard<F> {
        fn drop(&mut self) {
            if let Some(f) = self.0.take() {
                f();
            }
        }
    }
    Guard(Some(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(n: u8) -> SessionId {
        SessionId::from_bytes([n; 8])
    }

    #[tokio::test(start_paused = true)]
    async fn hands_slots_out_in_order() {
        let slots = Slots::new(1, Duration::from_secs(10));
        let id = session(9);
        let first = slots.acquire(&id, false).await;
        let mut second = std::pin::pin!(slots.acquire(&id, false));
        let mut third = std::pin::pin!(slots.acquire(&id, false));
        assert!(futures::poll!(second.as_mut()).is_pending());
        assert!(futures::poll!(third.as_mut()).is_pending());
        drop(first);
        let second = second.await;
        assert!(futures::poll!(third.as_mut()).is_pending());
        drop(second);
        third.await;
    }

    #[tokio::test(start_paused = true)]
    async fn is_wanted_once_held_long_enough_while_another_waits() {
        let slots = Slots::new(1, Duration::from_secs(10));
        let id = session(9);
        let held = slots.acquire(&id, false).await;
        assert!(!held.wanted());
        tokio::time::sleep(Duration::from_secs(20)).await;
        // Nobody's waiting, so it's kept however long it's held.
        assert!(!held.wanted());
        let mut waiter = std::pin::pin!(slots.acquire(&id, false));
        assert!(futures::poll!(waiter.as_mut()).is_pending());
        assert!(held.wanted());
        held.until_wanted(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn stops_counting_a_waiter_that_gives_up() {
        let slots = Slots::new(1, Duration::ZERO);
        let id = session(9);
        let held = slots.acquire(&id, false).await;
        {
            let mut waiter = std::pin::pin!(slots.acquire(&id, false));
            assert!(futures::poll!(waiter.as_mut()).is_pending());
            assert!(held.wanted());
        }
        assert!(!held.wanted());
    }

    #[tokio::test(start_paused = true)]
    async fn counts_a_requeued_waiter_only_once_it_has_waited_its_turn() {
        let slots = Slots::new(1, Duration::from_secs(10));
        let id = session(9);
        let held = slots.acquire(&id, false).await;
        tokio::time::sleep(Duration::from_secs(20)).await;
        let mut waiter = std::pin::pin!(slots.acquire(&id, true));
        assert!(futures::poll!(waiter.as_mut()).is_pending());
        assert!(!held.wanted());
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(futures::poll!(waiter.as_mut()).is_pending());
        assert!(held.wanted());
    }

    #[tokio::test(start_paused = true)]
    async fn waits_forever_to_share_a_slot_held_for_ever() {
        let slots = Slots::new(1, Duration::MAX);
        let id = session(9);
        let held = slots.acquire(&id, false).await;
        let mut waiter = std::pin::pin!(slots.acquire(&id, false));
        assert!(futures::poll!(waiter.as_mut()).is_pending());
        let wanted =
            tokio::time::timeout(Duration::from_secs(3600), held.until_wanted(Instant::now()))
                .await;
        assert!(wanted.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn is_wanted_while_a_tool_runs_by_a_session_waiting_to_answer_its_holder() {
        let slots = Slots::new(1, Duration::MAX);
        let [s1, s2, s3] = [1, 2, 3].map(session);
        let held = slots.acquire(&s1, false).await;
        let mut waiting = std::pin::pin!(slots.acquire(&s2, true));
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        let running = Instant::now();
        {
            // Answering another session doesn't make this one's slot wanted.
            let _other = slots.owe(vec![s3.clone()]);
            let wanted =
                tokio::time::timeout(Duration::from_secs(3600), held.until_wanted(running)).await;
            assert!(wanted.is_err());
            let _answering = slots.owe(vec![s1.clone()]);
            // Only while a tool runs, not before the holder's next reply.
            assert!(!held.wanted());
            // A tool that's soon done isn't taken to be waiting for the answer.
            let running = Instant::now();
            let soon = tokio::time::timeout(AWAITING_AFTER / 2, held.until_wanted(running)).await;
            assert!(soon.is_err());
            held.until_wanted(running).await;
            assert_eq!(running.elapsed(), AWAITING_AFTER);
        }
        let gone =
            tokio::time::timeout(Duration::from_secs(3600), held.until_wanted(running)).await;
        assert!(gone.is_err());
    }
}
