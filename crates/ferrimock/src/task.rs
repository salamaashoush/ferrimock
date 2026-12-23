//! Waiting and background work, on the runtime there is: tokio, or the page's
//! own event loop in a browser.

#[cfg(not(target_family = "wasm"))]
pub use tokio::{spawn, time::sleep};

#[cfg(all(not(target_family = "wasm"), feature = "mcp"))]
pub use tokio::time::timeout;

#[cfg(target_family = "wasm")]
mod page {
    use std::time::Duration;

    use send_wrapper::SendWrapper;

    /// A page has one thread, so nothing it waits for changes hands.
    pub async fn sleep(duration: Duration) {
        SendWrapper::new(gloo_timers::future::sleep(duration)).await;
    }

    pub fn spawn(task: impl Future<Output = ()> + 'static) {
        wasm_bindgen_futures::spawn_local(task);
    }

    #[derive(Debug)]
    pub struct Elapsed;

    pub async fn timeout<F: Future>(duration: Duration, future: F) -> Result<F::Output, Elapsed> {
        tokio::select! {
            output = future => Ok(output),
            () = sleep(duration) => Err(Elapsed),
        }
    }
}

#[cfg(target_family = "wasm")]
pub use page::{sleep, spawn, timeout};
