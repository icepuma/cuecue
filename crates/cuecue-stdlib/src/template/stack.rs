//! Deep recursion on user input (nested actions, recursive templates) without overflowing the
//! stack: past a depth threshold, recursion continues on a fresh thread with a large stack.

use std::cell::Cell;
use std::sync::Mutex;

/// Levels run on the caller's stack before the first hop; small, because its size is unknown.
const FIRST_HOP: usize = 48;
/// Levels per helper thread.
const HOP: usize = 1024;
const STACK_SIZE: usize = 256 << 20;

thread_local! {
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Runs `f` one recursion level deeper, moving to a new stack when needed.
pub(crate) fn grow<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    let depth = DEPTH.get();
    let run = |f: Box<dyn FnOnce() -> R + Send + '_>| {
        DEPTH.set(depth + 1);
        let r = f();
        DEPTH.set(depth);
        r
    };
    if depth < FIRST_HOP || !(depth - FIRST_HOP).is_multiple_of(HOP) {
        return run(Box::new(f));
    }
    let slot = Mutex::new(Some(f));
    let take = || slot.lock().ok().and_then(|mut s| s.take());
    let hopped = std::thread::scope(|s| {
        let handle = std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn_scoped(s, || take().map(|f| run(Box::new(f))));
        match handle.map(std::thread::ScopedJoinHandle::join) {
            Ok(Ok(r)) => r,
            Ok(Err(panic)) => std::panic::resume_unwind(panic),
            Err(_) => None,
        }
    });
    match hopped {
        Some(r) => r,
        // Spawning failed: carry on here.
        None => match take() {
            Some(f) => run(Box::new(f)),
            None => unreachable_after_take(),
        },
    }
}

#[cold]
fn unreachable_after_take<R>() -> R {
    // The closure only runs once and is taken either by the helper thread or here.
    std::process::abort()
}
