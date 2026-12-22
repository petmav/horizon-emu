//! Host threads that stay around to help with large draws and blits.
//!
//! Starting a thread takes a good part of the time a draw does (more so on
//! Windows), and a frame has many draws.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};

/// A piece of work, called by every thread that helps with it.
type Work<'a> = dyn Fn() + Sync + 'a;

#[derive(Default)]
struct State {
    /// The work at hand; it is there until `running` is back to 0.
    work: Option<&'static Work<'static>>,
    /// How many more helpers it takes.
    wanted: usize,
    /// How many are at it.
    running: usize,
    /// The panic of a helper.
    panic: Option<Box<dyn std::any::Any + Send>>,
}

struct Workers {
    count: usize,
    /// Held by the thread whose work is being done.
    turn: Mutex<()>,
    state: Mutex<State>,
    wake: Condvar,
    done: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn workers() -> &'static Workers {
    static WORKERS: OnceLock<Workers> = OnceLock::new();
    static STARTED: OnceLock<()> = OnceLock::new();
    let workers = WORKERS.get_or_init(|| Workers {
        count: std::thread::available_parallelism().map_or(1, |n| n.get()) - 1,
        turn: Mutex::new(()),
        state: Mutex::default(),
        wake: Condvar::new(),
        done: Condvar::new(),
    });
    STARTED.get_or_init(|| {
        for index in 0..workers.count {
            std::thread::Builder::new()
                .name(format!("GM20B helper {index}"))
                .spawn(|| help(workers))
                .expect("a helper thread");
        }
    });
    workers
}

fn help(workers: &'static Workers) {
    // Helpers of a channel's thread, which waits for them: their reads are
    // brought up to date as its.
    let _exempt = crate::memory::exempt();
    let mut state = lock(&workers.state);
    loop {
        let Some(work) = state.work.filter(|_| state.wanted > 0) else {
            state = workers
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        state.wanted -= 1;
        state.running += 1;
        drop(state);
        let result = catch_unwind(AssertUnwindSafe(work));
        state = lock(&workers.state);
        state.running -= 1;
        if let Err(panic) = result {
            state.panic = Some(panic);
        }
        if state.running == 0 {
            workers.done.notify_one();
        }
    }
}

/// Calls `work` on this thread and on up to `threads` - 1 others at once,
/// and returns when all of them have. `work` takes its share from something
/// they have in common until nothing is left, so that it does not matter
/// how many come, or that none does because another thread has them.
pub fn together(threads: usize, work: &Work<'_>) {
    let workers = workers();
    let helpers = threads.saturating_sub(1).min(workers.count);
    let turn = match helpers {
        0 => None,
        _ => match workers.turn.try_lock() {
            Ok(turn) => Some(turn),
            Err(std::sync::TryLockError::Poisoned(turn)) => Some(turn.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        },
    };
    if turn.is_none() {
        return work();
    }
    {
        let mut state = lock(&workers.state);
        // SAFETY: only the lifetime changes. `Finish` takes the reference
        // away again, and waits for all who have it, before this returns or
        // unwinds.
        state.work =
            Some(unsafe { std::mem::transmute::<&Work<'_>, &'static Work<'static>>(work) });
        state.wanted = helpers;
        // Of work whose caller panicked itself.
        state.panic = None;
    }
    let finish = Finish(workers);
    for _ in 0..helpers {
        workers.wake.notify_one();
    }
    work();
    drop(finish);
    let panic = lock(&workers.state).panic.take();
    if let Some(panic) = panic {
        resume_unwind(panic);
    }
}

/// Calls `work` for each of `items`, on up to `threads` threads at once;
/// they take the items in order.
pub fn each<T: Send>(threads: usize, items: impl Iterator<Item = T>, work: impl Fn(T) + Sync) {
    // Only the counter is shared; no thread waits for another's item.
    let items: Vec<Mutex<Option<T>>> = items.map(|item| Mutex::new(Some(item))).collect();
    let next = AtomicUsize::new(0);
    together(threads.min(items.len()), &|| {
        while let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
            if let Some(item) = lock(item).take() {
                work(item);
            }
        }
    });
}

struct Finish(&'static Workers);

impl Drop for Finish {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.work = None;
        state.wanted = 0;
        while state.running > 0 {
            state = self
                .0
                .done
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_work_is_done_once_from_many_threads() {
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for round in 0..500 {
                        let sum = AtomicUsize::new(0);
                        each(1 + round % 9, 0..100, |item| {
                            sum.fetch_add(item, Ordering::Relaxed);
                        });
                        assert_eq!(sum.into_inner(), 4950);
                    }
                });
            }
        });
    }

    #[test]
    fn a_panic_reaches_the_caller_and_the_helpers_live_on() {
        let result = catch_unwind(|| together(4, &|| panic!("on purpose")));
        assert!(result.is_err());
        let calls = AtomicUsize::new(0);
        together(4, &|| {
            calls.fetch_add(1, Ordering::Relaxed);
        });
        assert!(calls.into_inner() >= 1);
    }
}
