//! What the targets share.

use std::cell::RefCell;
use std::future::Future;
use std::time::Duration;

thread_local! {
    static RUNTIME: RefCell<tokio::runtime::Runtime> = RefCell::new(
        tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().expect("runtime"),
    );
}

/// Runs a future on a clock that jumps ahead, so that a `delay:` costs nothing.
pub fn run(future: impl Future<Output = ()>) {
    RUNTIME.with_borrow(|runtime| runtime.block_on(future));
}

/// For what may rightly take forever, such as an endless delay.
pub async fn briefly<T>(future: impl Future<Output = T>) -> Option<T> {
    tokio::time::timeout(Duration::from_secs(3600), future)
        .await
        .ok()
}
