//! Sharing a provider that can only generate a few replies at once between the sessions that want it.
//!
//! A server like `llama-server` keeps a cache of the prompt in each of its slots, so a request carrying on a conversation already in a slot only processes what's new.
//! With more sessions than slots, letting every session's request through as it comes makes them take turns, each evicting another's cache, so every reply processes its whole conversation again.
//! So a session keeps the slot it's given for as long as it keeps running, through its tool calls and the replies after them, and only gives it up once it goes idle, or once it has held it for [`Slots::share_after`] while another session waits.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::Instant;

/// A provider's slots, handed out to sessions first come, first served.
pub struct Slots {
    semaphore: Arc<Semaphore>,
    /// How many sessions are waiting for a slot.
    waiting: watch::Sender<usize>,
    share_after: Duration,
}

impl Slots {
    /// `count` slots, each held by a session until it goes idle, or until it has had it for `share_after` while another waits.
    pub fn new(count: usize, share_after: Duration) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(count)),
            waiting: watch::Sender::new(0),
            share_after,
        }
    }

    /// How long a session may keep a slot while another session waits for one.
    pub fn share_after(&self) -> Duration {
        self.share_after
    }

    /// How many slots are free right now.
    pub(crate) fn free(&self) -> usize {
        self.semaphore.available_permits()
    }

    /// Waits for a slot, behind every session that started waiting earlier.
    ///
    /// A session waiting counts towards a slot being [wanted](Slot::wanted), unless it's `requeued`, having just given its own up, until it has waited [`Slots::share_after`] too.
    /// Otherwise giving a slot up to one session would make the next holder give its up to the one that gave way, and so on through every slot, evicting every cache for one newcomer.
    pub(crate) async fn acquire(&self, requeued: bool) -> Slot<'_> {
        let permit = match self.semaphore.clone().try_acquire_owned() {
            Ok(permit) => Ok(permit),
            Err(_) => {
                let acquire = self.semaphore.clone().acquire_owned();
                tokio::pin!(acquire);
                // Counted out again however the wait ends, including by being dropped.
                let mut _waiting = None;
                if requeued {
                    tokio::select! {
                        permit = &mut acquire => return self.slot(permit),
                        () = tokio::time::sleep(self.share_after) => {}
                    }
                }
                self.waiting.send_modify(|n| *n += 1);
                _waiting = Some(scopeguard(|| self.waiting.send_modify(|n| *n -= 1)));
                acquire.await
            }
        };
        self.slot(permit)
    }

    fn slot(&self, permit: Result<OwnedSemaphorePermit, tokio::sync::AcquireError>) -> Slot<'_> {
        let permit = permit.expect("the semaphore is never closed");
        Slot {
            slots: self,
            _permit: permit,
            since: Instant::now(),
        }
    }
}

/// A slot held by a session, given back when dropped.
pub(crate) struct Slot<'a> {
    slots: &'a Slots,
    _permit: OwnedSemaphorePermit,
    since: Instant,
}

impl Slot<'_> {
    /// Whether the session should give the slot up now, having held it for long enough while another session waits.
    pub(crate) fn wanted(&self) -> bool {
        *self.slots.waiting.borrow() > 0 && self.since.elapsed() >= self.slots.share_after
    }

    /// Waits until the slot is [wanted](Slot::wanted).
    pub(crate) async fn until_wanted(&self) {
        match self.since.checked_add(self.slots.share_after) {
            Some(at) => tokio::time::sleep_until(at).await,
            // So long it never comes.
            None => std::future::pending().await,
        }
        let mut waiting = self.slots.waiting.subscribe();
        let _ = waiting.wait_for(|n| *n > 0).await;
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

    #[tokio::test(start_paused = true)]
    async fn hands_slots_out_in_order() {
        let slots = Slots::new(1, Duration::from_secs(10));
        let first = slots.acquire(false).await;
        let mut second = std::pin::pin!(slots.acquire(false));
        let mut third = std::pin::pin!(slots.acquire(false));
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
        let held = slots.acquire(false).await;
        assert!(!held.wanted());
        tokio::time::sleep(Duration::from_secs(20)).await;
        // Nobody's waiting, so it's kept however long it's held.
        assert!(!held.wanted());
        let mut waiter = std::pin::pin!(slots.acquire(false));
        assert!(futures::poll!(waiter.as_mut()).is_pending());
        assert!(held.wanted());
        held.until_wanted().await;
    }

    #[tokio::test(start_paused = true)]
    async fn stops_counting_a_waiter_that_gives_up() {
        let slots = Slots::new(1, Duration::ZERO);
        let held = slots.acquire(false).await;
        {
            let mut waiter = std::pin::pin!(slots.acquire(false));
            assert!(futures::poll!(waiter.as_mut()).is_pending());
            assert!(held.wanted());
        }
        assert!(!held.wanted());
    }

    #[tokio::test(start_paused = true)]
    async fn counts_a_requeued_waiter_only_once_it_has_waited_its_turn() {
        let slots = Slots::new(1, Duration::from_secs(10));
        let held = slots.acquire(false).await;
        tokio::time::sleep(Duration::from_secs(20)).await;
        let mut waiter = std::pin::pin!(slots.acquire(true));
        assert!(futures::poll!(waiter.as_mut()).is_pending());
        assert!(!held.wanted());
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(futures::poll!(waiter.as_mut()).is_pending());
        assert!(held.wanted());
    }

    #[tokio::test(start_paused = true)]
    async fn waits_forever_to_share_a_slot_held_for_ever() {
        let slots = Slots::new(1, Duration::MAX);
        let held = slots.acquire(false).await;
        let mut waiter = std::pin::pin!(slots.acquire(false));
        assert!(futures::poll!(waiter.as_mut()).is_pending());
        let wanted = tokio::time::timeout(Duration::from_secs(3600), held.until_wanted()).await;
        assert!(wanted.is_err());
    }
}
