//! Running something to completion in the background.

use futures::StreamExt;
use futures::stream::BoxStream;

use tokio::sync::{mpsc, oneshot};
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

/// Same as [`complete`], but starts right away instead of when polled. Gets a
/// token that is cancelled when the future is dropped.
pub fn start<T, F, S>(task: S) -> impl Future<Output = Result<T, Error>> + Send + use<T, F, S>
where
    T: Send + 'static,
    F: Future<Output = Result<T, Error>> + Send + 'static,
    S: FnOnce(CancellationToken) -> F,
{
    let dropped = CancellationToken::new();
    let guard = dropped.clone().drop_guard();
    let task = tokio::spawn(task(dropped));

    async move {
        let _guard = guard;
        join(task).await?
    }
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

/// Same as [`complete_or_stop`], for something that reports items until it ends.
/// Waits until it has started, and fails if it does not. The stream ends with an
/// error if this fails later on. Dropping the stream stops this as well.
pub async fn complete_stream<T, F>(
    stop: &CancellationToken,
    task: impl FnOnce(CancellationToken, Reporter<T>) -> F,
) -> Result<BoxStream<'static, Result<T, Error>>, Error>
where
    T: Send + 'static,
    F: Future<Output = Result<(), Error>> + Send + 'static,
{
    let stop = stop.child_token();
    let guard = stop.clone().drop_guard();

    let (started, start) = oneshot::channel();
    let (sender, receiver) = mpsc::unbounded_channel();
    let task = tokio::spawn(task(stop, Reporter { started: Some(started), sender }));

    // Without having started, it has completed.
    if start.await.is_err() {
        return Err(join(task).await.flatten().err().unwrap_or(Error::Cancelled));
    }

    let state = Some((receiver, task, guard));
    let items = futures::stream::unfold(state, |state| async move {
        let (mut receiver, task, guard) = state?;

        match receiver.recv().await {
            Some(item) => Some((Ok(item), Some((receiver, task, guard)))),
            None => Some((Err(join(task).await.flatten().err()?), None)),
        }
    });

    Ok(items.boxed())
}

/// Reports the items of [`complete_stream`].
pub struct Reporter<T> {
    started: Option<oneshot::Sender<()>>,
    sender: mpsc::UnboundedSender<T>,
}

impl<T> Reporter<T> {
    /// Tell that this has started. Only makes a difference the first time.
    pub fn started(&mut self) {
        if let Some(started) = self.started.take() {
            let _ = started.send(());
        }
    }

    pub fn is_started(&self) -> bool {
        self.started.is_none()
    }

    /// Report an item, which is discarded if the stream has been dropped.
    pub fn report(&self, item: T) {
        let _ = self.sender.send(item);
    }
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
