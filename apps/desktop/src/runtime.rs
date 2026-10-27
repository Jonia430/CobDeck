//! One Tokio runtime for all SSH work. It lives for the whole process so the
//! per-session channel tasks keep running after `connect` returns.

use std::sync::OnceLock;

use tokio::runtime::Runtime;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name(format!("{}-ssh", cob_brand::SLUG))
            .build()
            .expect("failed to create the SSH runtime")
    })
}
