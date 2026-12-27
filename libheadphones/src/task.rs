//! Running something to completion in the background.

use tokio::task::JoinHandle;

use tokio_util::sync::CancellationToken;

use crate::Error;


/// Run a future in a separate task and wait for it. It still completes if
/// this is dropped. Has to be called from a Tokio runtime.
pub async fn complete<T: Send + 'static>(
    task: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> Result<T, Error> {
    join(tokio::spawn(task)).await?
}

/// Same as [`complete`], for something that can be stopped. Gets a token that
/// is cancelled when `stop` is, or when this is dropped.
pub async fn complete_or_stop<T, F>(
    stop: &CancellationToken,
    task: impl FnOnce(CancellationToken) -> F,
) -> Result<T, Error>
where
    T: Send + 'static,
    F: Future<Output = Result<T, Error>> + Send + 'static,
{
    // Does not affect the one of the caller.
    let stop = stop.child_token();
    let _guard = stop.clone().drop_guard();

    complete(task(stop)).await
}

/// Wait for a task and pass on its panic, if there is one. Only fails if the
/// runtime is shutting down, with [`Error::Cancelled`].
pub async fn join<T>(task: JoinHandle<T>) -> Result<T, Error> {
    task.await.map_err(|err| match err.try_into_panic() {
        Ok(panic) => std::panic::resume_unwind(panic),
        Err(_) => Error::Cancelled,
    })
}


#[cfg(test)]
mod test {
    use super::*;

    #[tokio::test]
    #[should_panic(expected = "failed")]
    async fn test_panic() {
        let _ = complete::<()>(async { panic!("failed") }).await;
    }
}
