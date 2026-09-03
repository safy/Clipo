//! One async runtime for the process.
//!
//! Everything on the Linux side talks to D-Bus, and D-Bus here means zbus,
//! which keeps a cached session connection with a background task driving it.
//! That task belongs to whichever runtime was current when the connection was
//! first opened.
//!
//! A runtime per call therefore does not merely waste work — it breaks. The
//! first call opens the cached connection on its own runtime, returns, and
//! drops that runtime; the task driving the connection dies with it, but the
//! cache still holds the connection. The *next* call finds a connection nobody
//! is driving and waits on it forever. That is not a hypothesis: capture and
//! notify each built their own runtime, and calling notify first made the
//! following capture hang until it was killed, with no error anywhere.
//!
//! A `static` runtime also never gets dropped, which sidesteps the other half
//! of the problem: dropping a Tokio runtime blocks until its tasks finish, and
//! a connection task that never finishes is a hang at shutdown.

use std::sync::OnceLock;

/// The process-wide runtime, built on first use.
///
/// `Option` inside because building one can fail and `get_or_init` cannot carry
/// a `Result`; a failure is logged once and then reported to every caller.
static RUNTIME: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();

/// The shared runtime, or `None` if it could not be built.
///
/// Two worker threads, which is a deliberate minimum rather than a default.
/// One would do for capture alone — a handful of D-Bus round trips, no
/// throughput to speak of — but the daemon also holds a global-shortcut
/// listener open forever. On a `current_thread` runtime that listener's
/// `block_on` would own the runtime and every capture would wait behind it, so
/// the listener is `spawn`ed onto a pool and `block_on` stays free for the
/// calls that need an answer.
pub fn shared() -> Option<&'static tokio::runtime::Runtime> {
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_io()
                .enable_time()
                .thread_name("clipo-dbus")
                .build()
                .map_err(|e| tracing::error!(error = %e, "build the shared async runtime"))
                .ok()
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtime_is_the_same_one_every_time() {
        // The whole point: two calls must not produce two runtimes, because
        // zbus caches a connection against whichever one opened it.
        let a = shared().expect("a runtime");
        let b = shared().expect("a runtime");
        assert!(std::ptr::eq(a, b));
    }

    #[test]
    fn it_can_actually_run_something() {
        let rt = shared().expect("a runtime");
        assert_eq!(rt.block_on(async { 1 + 1 }), 2);
        // And again, on the same runtime, which is the sequence that used to
        // hang when each caller built its own.
        assert_eq!(rt.block_on(async { 2 + 2 }), 4);
    }
}
