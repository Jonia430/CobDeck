//! One Tokio runtime for all SSH work. It lives for the whole process so the
//! per-session channel tasks keep running after `connect` returns.

use std::sync::OnceLock;
use std::thread::available_parallelism;

use tokio::runtime::Runtime;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        // These workers service every SSH pane's channel, SFTP operations and
        // exec probes at once; two workers starved the channels as soon as a
        // pane produced output while another did SFTP work. CPU-heavy work
        // (decode/hash) runs on the blocking pool instead (see
        // `cob_remote::RemoteFs::read_file`), so this only has to cover
        // concurrency, not compute.
        let workers = available_parallelism()
            .map(|count| count.get())
            .unwrap_or(2)
            .clamp(2, 8);
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .enable_all()
            .thread_name(format!("{}-ssh", cob_brand::SLUG))
            .build()
            .expect("failed to create the SSH runtime")
    })
}
