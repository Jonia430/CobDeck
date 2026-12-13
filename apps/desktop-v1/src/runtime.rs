//! One Tokio runtime for all SSH work in the 1.0 shell.
//!
//! GPUI futures run on GPUI's own executor, which has no Tokio reactor, so
//! every SSH connect, SFTP call and remote Git exec is spawned here and its
//! result comes back through an `async_channel`. The runtime lives for the
//! whole process so the per-session channel tasks keep running after
//! `connect_session` returns.

use std::sync::OnceLock;
use std::thread::available_parallelism;

use tokio::runtime::Runtime;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        // Workers service every SSH pane's channel, SFTP operations and exec
        // probes at once. CPU-heavy work stays on the blocking pool, so this
        // only has to cover concurrency.
        let workers = available_parallelism()
            .map(|count| count.get())
            .unwrap_or(2)
            .clamp(2, 8);
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .enable_all()
            .thread_name(format!("{}-v1-ssh", cob_brand::SLUG))
            .build()
            .expect("failed to create the 1.0 SSH runtime")
    })
}
