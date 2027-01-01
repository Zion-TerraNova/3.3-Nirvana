//! Independent scheduling of several GPUs on one stream.
//!
//! Every card works on its own nonce slice and is re-armed as soon as it
//! finishes; nobody waits for the slowest one. The previous scheme split each
//! batch by measured hashrate and joined all cards. A card with a fixed delay
//! per batch (it also runs another stream) then looked slow, got a smaller
//! slice, looked even slower, and ended at 0 H/s for good.

use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A card is switched off after this many allocation failures in a row.
const MAX_OOM_FAILURES: u32 = 3;
/// Pause after a failed batch, so a broken card cannot spin.
const ERROR_PAUSE: Duration = Duration::from_secs(1);
/// Driver-side kernel compilers (NVVM) need far more than the 2 MiB default.
const CARD_STACK_BYTES: usize = 32 * 1024 * 1024;

/// One finished batch of one card.
pub struct Done<K, T> {
    pub(crate) card: usize,
    key: K,
    pub(crate) start: u64,
    pub(crate) count: u64,
    pub(crate) elapsed: Duration,
    pub(crate) result: anyhow::Result<T>,
}

struct Card<M> {
    miner: Arc<Mutex<M>>,
    name: String,
    busy: bool,
    enabled: bool,
    not_before: Option<Instant>,
    oom_failures: u32,
    hashrate: f64,
}

pub struct CardPool<M, K, T> {
    cards: Vec<Card<M>>,
    ready: VecDeque<Done<K, T>>,
    tx: Sender<Done<K, T>>,
    rx: Receiver<Done<K, T>>,
}

/// Lock that survives a panicked batch (the panic is reported as an error).
pub(crate) fn lock_card<M>(miner: &Mutex<M>) -> MutexGuard<'_, M> {
    miner.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn is_out_of_memory(msg: &str) -> bool {
    let msg = msg.to_ascii_lowercase();
    msg.contains("mem_object_allocation") || msg.contains("(-4)") || msg.contains("out of memory")
}

impl<M, K, T> CardPool<M, K, T>
where
    M: Send + 'static,
    K: Clone + PartialEq + Send + 'static,
    T: Send + 'static,
{
    pub(crate) fn new(miners: Vec<(String, M)>) -> Self {
        let (tx, rx) = channel();
        let cards = miners
            .into_iter()
            .map(|(name, miner)| Card {
                miner: Arc::new(Mutex::new(miner)),
                name,
                busy: false,
                enabled: true,
                not_before: None,
                oom_failures: 0,
                hashrate: 0.0,
            })
            .collect();
        Self {
            cards,
            ready: VecDeque::new(),
            tx,
            rx,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.cards.len()
    }

    pub(crate) fn name(&self, card: usize) -> &str {
        &self.cards[card].name
    }

    pub(crate) fn names(&self) -> String {
        let names: Vec<&str> = self.cards.iter().map(|c| c.name.as_str()).collect();
        names.join(" + ")
    }

    pub(crate) fn miners(&self) -> impl Iterator<Item = &Arc<Mutex<M>>> {
        self.cards.iter().map(|c| &c.miner)
    }

    pub(crate) fn hashrates(&self) -> Vec<(String, f64)> {
        self.cards
            .iter()
            .map(|c| (c.name.clone(), c.hashrate))
            .collect()
    }

    /// Returns the next finished batch for `key`; idle cards are re-armed first.
    ///
    /// `[base, base + total)` is cut into one lane per card and each lane is
    /// handed out at most once per call, so nonces never repeat as long as the
    /// caller moves `base` by `total`. Batches of an older job are dropped.
    /// `None` means every card is switched off.
    pub(crate) fn next<F>(&mut self, key: &K, base: u64, total: u64, work: F) -> Option<Done<K, T>>
    where
        F: Fn(&mut M, &K, u64, u64) -> anyhow::Result<T> + Clone + Send + 'static,
    {
        let lane = (total / self.cards.len().max(1) as u64).max(1);
        let mut used = vec![false; self.cards.len()];
        loop {
            while let Ok(done) = self.rx.try_recv() {
                self.take_back(done);
            }

            let now = Instant::now();
            let mut wake: Option<Instant> = None;
            for i in 0..self.cards.len() {
                let card = &self.cards[i];
                if card.busy || !card.enabled || used[i] {
                    continue;
                }
                match card.not_before {
                    Some(t) if t > now => wake = Some(wake.map_or(t, |w| w.min(t))),
                    _ => {
                        used[i] = true;
                        let start = base.wrapping_add(lane.wrapping_mul(i as u64));
                        self.launch(i, key.clone(), start, lane, work.clone());
                    }
                }
            }

            while let Some(done) = self.ready.pop_front() {
                if done.key == *key {
                    return Some(done);
                }
            }

            let busy = self.cards.iter().any(|c| c.busy);
            match wake {
                Some(t) if busy => match self.rx.recv_timeout(t.saturating_duration_since(now)) {
                    Ok(done) => self.take_back(done),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return None,
                },
                Some(t) => std::thread::sleep(t.saturating_duration_since(now)),
                None if busy => match self.rx.recv() {
                    Ok(done) => self.take_back(done),
                    Err(_) => return None,
                },
                None => return None,
            }
        }
    }

    /// Books a successful batch: `tested` nonces, then leave the card idle for `rest`.
    pub(crate) fn succeeded(&mut self, done: &Done<K, T>, tested: u64, rest: Duration) {
        let card = &mut self.cards[done.card];
        card.oom_failures = 0;
        // The rest counts too: this is what the card delivers, not its peak.
        let secs = (done.elapsed + rest).as_secs_f64();
        if secs > 0.0 && tested > 0 {
            let hps = tested as f64 / secs;
            card.hashrate = if card.hashrate > 0.0 {
                card.hashrate * 0.7 + hps * 0.3
            } else {
                hps
            };
        }
        if !rest.is_zero() {
            card.not_before = Some(Instant::now() + rest);
        }
    }

    /// Books a failed batch. Returns `true` when it switched the card off.
    pub(crate) fn failed(&mut self, card: usize, error: &anyhow::Error) -> bool {
        let card = &mut self.cards[card];
        card.not_before = Some(Instant::now() + ERROR_PAUSE);
        if !is_out_of_memory(&format!("{error:#}")) {
            return false;
        }
        card.oom_failures += 1;
        if card.oom_failures < MAX_OOM_FAILURES {
            return false;
        }
        card.enabled = false;
        card.hashrate = 0.0;
        true
    }

    fn take_back(&mut self, done: Done<K, T>) {
        self.cards[done.card].busy = false;
        self.ready.push_back(done);
    }

    fn launch<F>(&mut self, card: usize, key: K, start: u64, count: u64, work: F)
    where
        F: Fn(&mut M, &K, u64, u64) -> anyhow::Result<T> + Send + 'static,
    {
        let miner = Arc::clone(&self.cards[card].miner);
        let tx = self.tx.clone();
        let job_key = key.clone();
        self.cards[card].busy = true;
        let spawned = std::thread::Builder::new()
            .name(format!("gpu-card-{card}"))
            .stack_size(CARD_STACK_BYTES)
            .spawn(move || {
                let t0 = Instant::now();
                let run = std::panic::AssertUnwindSafe(|| {
                    work(&mut lock_card(&miner), &job_key, start, count)
                });
                let result = std::panic::catch_unwind(run)
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("GPU batch panicked")));
                // The receiver is gone only when the pool was dropped.
                let _ = tx.send(Done {
                    card,
                    key: job_key,
                    start,
                    count,
                    elapsed: t0.elapsed(),
                    result,
                });
            });
        if let Err(e) = spawned {
            self.take_back(Done {
                card,
                key,
                start,
                count,
                elapsed: Duration::ZERO,
                result: Err(anyhow::anyhow!("cannot start GPU thread: {e}")),
            });
        }
    }
}

impl<M, K, T> Drop for CardPool<M, K, T> {
    /// Let running kernels finish before the driver objects go away.
    fn drop(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut running = self.cards.iter().filter(|c| c.busy).count();
        while running > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if self.rx.recv_timeout(left).is_err() {
                return;
            }
            running -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Card with a fixed delay per batch plus a per-nonce cost.
    struct FakeCard {
        delay: Duration,
        nonces_per_ms: u64,
    }

    type Pool = CardPool<FakeCard, u32, (u64, u64)>;

    fn pool(cards: &[(u64, u64)]) -> Pool {
        CardPool::new(
            cards
                .iter()
                .enumerate()
                .map(|(i, &(delay_ms, nonces_per_ms))| {
                    let card = FakeCard {
                        delay: Duration::from_millis(delay_ms),
                        nonces_per_ms,
                    };
                    (format!("card{i}"), card)
                })
                .collect(),
        )
    }

    fn work(m: &mut FakeCard, _key: &u32, start: u64, count: u64) -> anyhow::Result<(u64, u64)> {
        std::thread::sleep(m.delay + Duration::from_millis(count / m.nonces_per_ms));
        Ok((start, count))
    }

    /// Regression: a card delayed by another stream used to starve to 0 H/s.
    #[test]
    fn delayed_card_keeps_mining() {
        let mut p = pool(&[(0, 100), (15, 100)]);
        let mut batches = [0u32; 2];
        let mut ranges = Vec::new();
        let mut base = 0u64;
        for _ in 0..60 {
            let done = p.next(&1, base, 2_000, work).expect("cards are enabled");
            base += 2_000;
            batches[done.card] += 1;
            ranges.push((done.start, done.start + done.count));
            p.succeeded(&done, done.count, Duration::ZERO);
        }
        assert!(batches[1] >= 10, "delayed card starved: {batches:?}");
        assert!(batches[0] > batches[1], "fast card waited: {batches:?}");
        assert!(p.hashrates().iter().all(|(_, hps)| *hps > 1_000.0));
        ranges.sort_unstable();
        assert!(ranges.windows(2).all(|w| w[0].1 <= w[1].0), "nonces repeat");
    }

    #[test]
    fn batches_of_an_old_job_are_dropped() {
        let mut p = pool(&[(0, 1_000), (40, 1_000)]);
        let first = p.next(&1, 0, 2_000, work).unwrap();
        assert_eq!(first.card, 0);
        for round in 0..30u64 {
            let done = p.next(&2, 10_000 + round * 2_000, 2_000, work).unwrap();
            assert_eq!(done.key, 2);
            assert!(done.start >= 10_000);
        }
    }

    #[test]
    fn card_without_memory_is_switched_off_and_the_rest_continue() {
        let mut p = pool(&[(0, 1_000), (0, 1_000)]);
        let oom = anyhow::anyhow!("CL_MEM_OBJECT_ALLOCATION_FAILURE (-4)");
        assert!(!p.failed(1, &oom));
        assert!(!p.failed(1, &oom));
        assert!(p.failed(1, &oom));
        for round in 0..5u64 {
            let done = p.next(&1, round * 2_000, 2_000, work).unwrap();
            assert_eq!(done.card, 0);
        }
        for _ in 0..3 {
            p.failed(0, &oom);
        }
        assert!(p.next(&1, 0, 2_000, work).is_none());
    }

    #[test]
    fn panicking_batch_is_reported_not_lost() {
        let mut p = pool(&[(0, 1_000)]);
        let done = p.next(&1, 0, 10, |_, _, _, _| panic!("driver")).unwrap();
        assert!(done.result.is_err());
        p.failed(done.card, &anyhow::anyhow!("driver"));
        assert!(p.next(&1, 10, 10, work).unwrap().result.is_ok());
    }

    #[test]
    fn resting_card_is_not_used_early() {
        let mut p = pool(&[(0, 1_000)]);
        let done = p.next(&1, 0, 1_000, work).unwrap();
        p.succeeded(&done, 1_000, Duration::from_millis(60));
        let t0 = Instant::now();
        p.next(&1, 1_000, 1_000, work).unwrap();
        assert!(t0.elapsed() >= Duration::from_millis(55));
    }
}
