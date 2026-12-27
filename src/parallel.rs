//! Bounded parallel work across tracks.
//!
//! Measuring and exporting used to spawn one thread per track,
//! so a big album meant dozens of full-track decodes in flight
//! at once (memory and disk thrash, and measured tracks landed
//! in the list in completion order instead of album order).
//! Work now runs on at most [`MAX_WORKERS`] workers, capped by
//! the CPU count, and results come back in input order.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

/// Upper bound on simultaneous track workers, however many
/// cores the machine has: past this, decode/export is bound
/// by memory bandwidth and disk, and each worker holds a
/// whole decoded track in RAM.
pub const MAX_WORKERS: usize = 6;

/// Worker cap for this machine: min(MAX_WORKERS, cores).
/// Falls back to 4 when the core count is unavailable.
pub fn max_workers() -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    cores.min(MAX_WORKERS).max(1)
}

/// Workers to use for `items` pieces of work on a machine
/// with `cores` cores: never more than the cap, never more
/// than there is work, and 0 when there is nothing to do.
pub fn worker_count_for(items: usize, cores: usize) -> usize {
    if items == 0 {
        0
    } else {
        items.min(cores.max(1)).min(MAX_WORKERS)
    }
}

/// Workers to use for `items` pieces of work on this machine.
pub fn worker_count(items: usize) -> usize {
    worker_count_for(items, max_workers())
}

/// Run `f(i)` for every `i` in `0..items`, at most `workers`
/// at a time. Indices are handed out in order, so earlier
/// tracks start first; completion order is up to `f`.
/// A panic in `f` kills that worker but the remaining
/// workers keep picking up indices.
pub fn run_bounded<F>(items: usize, workers: usize, f: F)
where
    F: Fn(usize) + Sync,
{
    let workers = workers.min(items);
    if workers == 0 {
        return;
    }
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers).map(|_| {
            let next = &next;
            let f = &f;
            scope.spawn(move || loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= items {
                    break;
                }
                f(i);
            })
        }).collect();
        // Join explicitly: a panicked worker must not take
        // the whole batch down with it (thread::scope would
        // re-panic). Its item simply never lands, which
        // map_ordered surfaces as a None slot.
        for h in handles {
            let _ = h.join();
        }
    });
}

/// Map `f(index, item)` over `items` with at most `workers`
/// running at once, returning results in input order
/// regardless of completion order. A slot is `None` only if
/// `f` panicked for that item.
pub fn map_ordered<T, R, F>(items: &[T], workers: usize, f: F) -> Vec<Option<R>>
where
    T: Sync,
    R: Send,
    F: Fn(usize, &T) -> R + Sync,
{
    let slots: Mutex<Vec<Option<R>>> =
        Mutex::new((0..items.len()).map(|_| None).collect());
    run_bounded(items.len(), workers, |i| {
        let r = f(i, &items[i]);
        slots.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(r);
    });
    slots.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// Counting semaphore bounding total track work across
/// overlapping batches (a second drop while the first batch
/// is still measuring, or tracks dropped during an export):
/// each batch spawns its own workers, but only `permits`
/// tracks are ever decoded/processed at the same time.
pub struct Semaphore {
    available: Mutex<usize>,
    freed: Condvar,
}

pub struct Permit<'a> {
    sem: &'a Semaphore,
}

impl Semaphore {
    pub fn new(permits: usize) -> Self {
        Self { available: Mutex::new(permits.max(1)), freed: Condvar::new() }
    }

    pub fn acquire(&self) -> Permit<'_> {
        let mut available = self.available.lock().unwrap_or_else(|e| e.into_inner());
        while *available == 0 {
            available = self.freed.wait(available).unwrap_or_else(|e| e.into_inner());
        }
        *available -= 1;
        Permit { sem: self }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut available =
            self.sem.available.lock().unwrap_or_else(|e| e.into_inner());
        *available += 1;
        self.sem.freed.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    #[test]
    fn worker_count_caps_at_six_and_cores() {
        assert_eq!(worker_count_for(0, 24), 0);
        assert_eq!(worker_count_for(1, 24), 1);
        assert_eq!(worker_count_for(3, 24), 3);
        assert_eq!(worker_count_for(20, 24), MAX_WORKERS);
        assert_eq!(worker_count_for(20, 4), 4);
        assert_eq!(worker_count_for(20, 1), 1);
        assert_eq!(worker_count_for(20, 0), 1);
        assert!(worker_count(100) <= MAX_WORKERS);
        assert!(max_workers() >= 1 && max_workers() <= MAX_WORKERS);
    }

    #[test]
    fn map_ordered_preserves_input_order() {
        // Later items finish first; results still come back
        // in input order, identical to a sequential map.
        let items: Vec<usize> = (0..12).collect();
        let out = map_ordered(&items, 4, |i, v| {
            std::thread::sleep(Duration::from_millis((12 - i) as u64));
            v * v
        });
        let got: Vec<usize> = out.into_iter().map(|r| r.unwrap()).collect();
        let want: Vec<usize> = items.iter().map(|v| v * v).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn concurrency_is_bounded_and_real() {
        let running = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let items: Vec<usize> = (0..16).collect();
        let out = map_ordered(&items, 4, |_, v| {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(10));
            running.fetch_sub(1, Ordering::SeqCst);
            *v
        });
        assert_eq!(out.len(), 16);
        let peak = peak.load(Ordering::SeqCst);
        assert!(peak <= 4, "peak {peak} exceeded 4 workers");
        assert!(peak > 1, "peak {peak}: work never overlapped");
    }

    #[test]
    fn panic_leaves_only_that_slot_empty() {
        let items: Vec<usize> = (0..6).collect();
        let out = map_ordered(&items, 3, |i, v| {
            assert!(i != 2, "boom");
            *v
        });
        assert_eq!(out[2], None);
        for (i, r) in out.iter().enumerate() {
            if i != 2 {
                assert_eq!(*r, Some(i));
            }
        }
    }

    #[test]
    fn empty_input_is_empty() {
        let items: Vec<usize> = Vec::new();
        assert!(map_ordered(&items, 4, |_, v| *v).is_empty());
        run_bounded(0, 4, |_| panic!("must not run"));
    }

    #[test]
    fn semaphore_bounds_total_permits() {
        let sem = std::sync::Arc::new(Semaphore::new(2));
        let running = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        // Two overlapping batches of 4 workers each, sharing
        // one 2-permit semaphore: never more than 2 inside.
        std::thread::scope(|scope| {
            for _ in 0..2 {
                let sem = &sem;
                let running = &running;
                let peak = &peak;
                scope.spawn(move || {
                    run_bounded(6, 4, |_| {
                        let _permit = sem.acquire();
                        let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(5));
                        running.fetch_sub(1, Ordering::SeqCst);
                    });
                });
            }
        });
        assert!(peak.load(Ordering::SeqCst) <= 2);
    }
}
