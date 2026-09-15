//! Work-stealing scheduler for directory jobs, in the style of dua-core.
//!
//! Each thread has a LIFO deque (depth-first locality, few pending jobs);
//! idle threads steal half of another thread's oldest jobs, which are the
//! ones nearest the root and so usually the biggest. Idle threads sleep on a
//! condvar. A push onto a local queue wakes one sleeper, and a steal that
//! brings back more than one job wakes another, so the number of busy threads
//! ramps up only while there's work.

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::Duration;

use crossbeam_deque::{Injector, Steal, Stealer, Worker};

/// Yields before an idle thread goes to sleep. Most gaps between jobs are short.
const SPINS: u32 = 16;
/// Backstop against a lost wakeup; never the normal path.
const SLEEP_TIMEOUT: Duration = Duration::from_millis(10);

pub(crate) struct Pool<T> {
    injector: Injector<T>,
    stealers: Box<[Stealer<T>]>,
    /// Jobs queued or running. The scan is over when this reaches 0.
    pending: AtomicUsize,
    sleepers: AtomicUsize,
    lock: Mutex<()>,
    wake: Condvar,
}

impl<T: Send> Pool<T> {
    pub fn new(threads: usize) -> (Pool<T>, Vec<Worker<T>>) {
        let locals: Vec<_> = (0..threads).map(|_| Worker::new_lifo()).collect();
        let pool = Pool {
            injector: Injector::new(),
            stealers: locals.iter().map(Worker::stealer).collect(),
            pending: AtomicUsize::new(0),
            sleepers: AtomicUsize::new(0),
            lock: Mutex::new(()),
            wake: Condvar::new(),
        };
        (pool, locals)
    }

    /// Queues a job from outside the pool's threads.
    pub fn inject(&self, job: T) {
        self.pending.fetch_add(1, SeqCst);
        self.injector.push(job);
        self.notify_one();
    }

    /// Queues a job from inside a running job, on that thread's own deque.
    #[inline]
    pub fn push(&self, local: &Worker<T>, job: T) {
        self.pending.fetch_add(1, SeqCst);
        local.push(job);
    }

    /// Runs jobs on the calling thread until every job, on every thread, is done.
    pub fn run(&self, me: usize, local: &Worker<T>, mut work: impl FnMut(T)) {
        loop {
            if let Some(job) = self.find(me, local) {
                let _done = JobDone(self);
                work(job);
                if !local.is_empty() {
                    self.notify_one();
                }
            } else if !self.idle(me) {
                return;
            }
        }
    }

    fn find(&self, me: usize, local: &Worker<T>) -> Option<T> {
        if let Some(job) = local.pop() {
            return Some(job);
        }
        loop {
            let mut retry = false;
            let sources = std::iter::once(self.injector.steal_batch_and_pop(local)).chain(
                (1..self.stealers.len())
                    .map(|k| &self.stealers[(me + k) % self.stealers.len()])
                    .map(|s| s.steal_batch_and_pop(local)),
            );
            for steal in sources {
                match steal {
                    Steal::Success(job) => {
                        if !local.is_empty() {
                            self.notify_one();
                        }
                        return Some(job);
                    }
                    Steal::Retry => retry = true,
                    Steal::Empty => {}
                }
            }
            if !retry {
                return None;
            }
        }
    }

    /// Waits for work to appear. Returns false once all jobs are done.
    fn idle(&self, me: usize) -> bool {
        for _ in 0..SPINS {
            if self.pending.load(SeqCst) == 0 {
                return false;
            }
            if self.work_visible(me) {
                return true;
            }
            thread::yield_now();
        }
        let guard = self.lock.lock().unwrap();
        // Register as a sleeper *before* the final check, so a concurrent push
        // either is visible to that check or sees `sleepers > 0` and notifies.
        self.sleepers.fetch_add(1, SeqCst);
        let keep_going = if self.pending.load(SeqCst) == 0 {
            false
        } else if self.work_visible(me) {
            true
        } else {
            drop(self.wake.wait_timeout(guard, SLEEP_TIMEOUT).unwrap());
            self.pending.load(SeqCst) != 0
        };
        self.sleepers.fetch_sub(1, SeqCst);
        keep_going
    }

    fn work_visible(&self, me: usize) -> bool {
        !self.injector.is_empty()
            || self
                .stealers
                .iter()
                .enumerate()
                .any(|(i, s)| i != me && !s.is_empty())
    }

    #[inline]
    fn notify_one(&self) {
        if self.sleepers.load(SeqCst) > 0 {
            let _guard = self.lock.lock().unwrap();
            self.wake.notify_one();
        }
    }
}

/// Marks a job finished even if it panics, so the other threads still terminate.
struct JobDone<'a, T>(&'a Pool<T>);

impl<T> Drop for JobDone<'_, T> {
    fn drop(&mut self) {
        if self.0.pending.fetch_sub(1, SeqCst) == 1 {
            let _guard = self.0.lock.lock().unwrap();
            self.0.wake.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    /// Each job n spawns jobs n-1 and n-2 (a Fibonacci tree), stressing
    /// wakeups and termination with many tiny jobs.
    #[test]
    fn runs_every_spawned_job_exactly_once() {
        for threads in [1, 2, 8, 32] {
            let (pool, locals) = Pool::new(threads);
            let count = AtomicU64::new(0);
            pool.inject(22u32);
            thread::scope(|s| {
                for (me, local) in locals.into_iter().enumerate() {
                    let (pool, count) = (&pool, &count);
                    s.spawn(move || {
                        pool.run(me, &local, |n| {
                            count.fetch_add(1, SeqCst);
                            if n >= 2 {
                                pool.push(&local, n - 1);
                                pool.push(&local, n - 2);
                            }
                        })
                    });
                }
            });
            // Nodes in a call tree of fib(22): 2*fib(23) - 1.
            assert_eq!(count.load(SeqCst), 2 * 28657 - 1, "threads={threads}");
        }
    }
}
