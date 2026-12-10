//! The thread a program of Shaman's runs on: its own, with a stack of a size
//! Shaman chose.
//!
//! A process's main thread has whatever stack its platform gives it — 1 MiB on
//! Windows, 8 MiB as a rule elsewhere, and less where whoever launched it says
//! so — and a debug build spends it fast: every local of every branch has a
//! place of its own, so each route and subcommand added takes more. A thread
//! Shaman starts has the stack it is started with wherever it runs, so what
//! fits on one machine fits on all of them.

use std::{future::Future, pin::Pin};

/// The stack the program's thread and each of its runtime's workers have.
/// Only what is touched of it is ever taken, so what is never used costs
/// address space alone. The workers have it too: a debug build's route
/// handler, the Broker call it answers and the handshake of a Pairing each
/// take hundreds of kilobytes, on top of one another.
const STACK_BYTES: usize = 8 * 1024 * 1024;

/// Runs what `program` makes to its end, on a thread of its own with a runtime
/// of its own, as `#[tokio::main]` would run it on the main thread; `before`
/// is run on that thread first, outside the runtime, and what it answers is
/// handed on. A panic there ends this thread as it would have ended the
/// program, having said so once. The main thread only waits: signals, console
/// events, `exec` and exiting are the process's, whichever thread asks.
pub fn run<A, F>(
    before: impl FnOnce() -> A + Send + 'static,
    program: impl FnOnce(A) -> F + Send + 'static,
) -> F::Output
where
    F: Future,
    F::Output: Send + 'static,
{
    let running = std::thread::Builder::new()
        // What a panic there is said to have happened in, as ever.
        .name("main".to_owned())
        .stack_size(STACK_BYTES)
        .spawn(move || {
            let prepared = before();
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_stack_size(STACK_BYTES)
                .build()
                .expect("build the program's runtime")
                .block_on(on_the_heap(|| program(prepared)))
        })
        .expect("start the program's thread");
    match running.join() {
        Ok(ended) => ended,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// What `make` makes, on the heap from the start: a future the size of all it
/// holds across every await is never a local of whoever awaits it, whose own
/// stack and size would otherwise grow with it.
#[inline(never)]
pub fn on_the_heap<F: Future>(make: impl FnOnce() -> F) -> Pin<Box<F>> {
    Box::pin(make())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Calls itself until it has taken `bytes` of stack past `top`.
    fn deep(top: usize, bytes: usize) -> usize {
        let taken = std::hint::black_box([0_u8; 512]);
        let here = taken.as_ptr() as usize;
        if top.abs_diff(here) >= bytes {
            return 1;
        }
        deep(top, bytes) + usize::from(std::hint::black_box(taken[0]))
    }

    /// Takes half the stack a program is given, more than any platform gives
    /// a thread of itself, and answers for having lived.
    fn taken() -> usize {
        let top = std::hint::black_box(0_u8);
        deep(&raw const top as usize, STACK_BYTES / 2)
    }

    #[test]
    fn a_program_and_its_workers_have_the_stack_they_were_given() {
        let lived = run(taken, |before| async move {
            let worker = tokio::spawn(async { taken() }).await.unwrap();
            before + taken() + worker
        });
        assert_eq!(lived, 3);
    }

    #[test]
    fn what_a_program_panics_with_reaches_whoever_ran_it() {
        let panic = std::panic::catch_unwind(|| {
            run(|| (), |()| async { std::panic::panic_any("gone") });
        })
        .unwrap_err();
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"gone"));
    }
}
