//! Subscriptions shared by all users of a [`Service`](crate::Service).
//!
//! The buds allow only one subscription to each stream at a time:
//! subscribing again ends the previous subscription. So reading the runtime
//! information while listening for events would end the event stream. Each
//! stream is therefore subscribed to once, and its items are passed to all
//! users.

use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};

use futures::{Stream, StreamExt};
use maestro::pwrpc::client::StreamResponse;
use maestro::pwrpc::Status;
use tokio::sync::broadcast;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::service::Error;


/// Items not yet received by the slowest user before older ones are dropped.
const CAPACITY: usize = 64;

/// Items of a shared subscription, see [`Shared::subscribe`].
pub type Subscription<T> = Pin<Box<dyn Stream<Item = Result<T, Error>> + Send>>;


/// Item of a shared subscription, or that some have been missed.
#[derive(Debug, Clone, PartialEq)]
pub enum Update<T> {
    Item(T),

    /// Items have been dropped, as they were not received in time.
    Missed,
}

/// Like [`Subscription`], but also tells when items have been missed.
pub type Updates<T> = Pin<Box<dyn Stream<Item = Result<Update<T>, Error>> + Send>>;


/// A stream of the buds, subscribed to once while anyone uses it.
pub struct Shared<T> {
    hub: Mutex<Weak<Hub<T>>>,

    /// Whether new users start with the last item, for streams of states,
    /// which the buds send right after subscribing.
    replay: bool,
}

/// An open subscription, kept while anyone uses it.
struct Hub<T> {
    sender: broadcast::Sender<Item<T>>,
    latest: Arc<Mutex<Option<T>>>,

    /// Set once the subscription has ended.
    done: Arc<CancellationToken>,

    /// Ends the subscription once the last user is gone.
    _stop: DropGuard,
}

#[derive(Debug, Clone)]
enum Item<T> {
    Value(T),
    Error(Status, String),
    End,
}

impl<T> Shared<T>
where
    T: prost::Message + Default + Clone + Send + Sync + 'static,
{
    /// A shared stream. If `replay` is set, new users start with the last
    /// item, e.g. the current state.
    pub fn new(replay: bool) -> Self {
        Self { hub: Mutex::new(Weak::new()), replay }
    }

    /// Subscribe to the stream, using `open` to subscribe at the buds if
    /// nobody else has.
    pub fn subscribe(
        &self,
        open: impl FnOnce() -> Result<StreamResponse<T>, maestro::pwrpc::Error>,
    ) -> Result<Subscription<T>, Error> {
        let items = self.updates(open)?.filter_map(|update| async {
            match update {
                Ok(Update::Item(item)) => Some(Ok(item)),
                Ok(Update::Missed) => None,
                Err(err) => Some(Err(err)),
            }
        });

        Ok(Box::pin(items))
    }

    /// Like [`Self::subscribe`], but also tells when items have been missed.
    pub fn updates(
        &self,
        open: impl FnOnce() -> Result<StreamResponse<T>, maestro::pwrpc::Error>,
    ) -> Result<Updates<T>, Error> {
        let mut current = self.hub.lock().unwrap();

        if let Some(hub) = current.upgrade().filter(|hub| !hub.done.is_cancelled()) {
            // Items are sent while holding the last one, so that none is
            // missed or received twice.
            let (receiver, latest) = {
                let latest = hub.latest.lock().unwrap();
                (hub.sender.subscribe(), latest.clone().filter(|_| self.replay))
            };
            return Ok(updates(hub, receiver, latest));
        }

        let call = open()?;

        let (sender, receiver) = broadcast::channel(CAPACITY);
        let latest = Arc::new(Mutex::new(None));
        let done = Arc::new(CancellationToken::new());
        let stop = CancellationToken::new();

        tokio::spawn(forward(call, sender.clone(), latest.clone(), done.clone(), stop.clone()));

        let hub = Arc::new(Hub { sender, latest, done, _stop: stop.drop_guard() });
        *current = Arc::downgrade(&hub);

        Ok(updates(hub, receiver, None))
    }
}

/// Pass the items of the subscription to all users until it ends or the last
/// user is gone.
async fn forward<T>(
    mut call: StreamResponse<T>,
    sender: broadcast::Sender<Item<T>>,
    latest: Arc<Mutex<Option<T>>>,
    done: Arc<CancellationToken>,
    stop: CancellationToken,
) where
    T: prost::Message + Default + Clone,
{
    let mut stream = call.stream();

    loop {
        let item = tokio::select! {
            item = stream.next() => item,
            _ = stop.cancelled() => break,
        };

        match item {
            Some(Ok(value)) => {
                let mut latest = latest.lock().unwrap();
                *latest = Some(value.clone());
                let _ = sender.send(Item::Value(value));
            },
            Some(Err(err)) => {
                done.cancel();
                let _ = sender.send(Item::Error(err.code(), err.message().into()));
                break;
            },
            None => {
                done.cancel();
                let _ = sender.send(Item::End);
                break;
            },
        }
    }

    done.cancel();
}

/// Items for one user, starting with `latest` if given.
fn updates<T>(hub: Arc<Hub<T>>, receiver: broadcast::Receiver<Item<T>>, latest: Option<T>) -> Updates<T>
where
    T: Clone + Send + Sync + 'static,
{
    let first = futures::stream::iter(latest.map(|item| Ok(Update::Item(item))));

    let rest = futures::stream::unfold(Some((hub, receiver)), |state| async move {
        let (hub, mut receiver) = state?;

        let update = match receiver.recv().await {
            Ok(Item::Value(value)) => Update::Item(value),
            Ok(Item::Error(code, message)) => {
                let err = Error::Rpc(maestro::pwrpc::Error::new(code, message));
                return Some((Err(err), None));
            },
            Ok(Item::End) | Err(broadcast::error::RecvError::Closed) => return None,
            Err(broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!("missed {n} items of a subscription");
                Update::Missed
            },
        };

        Some((Ok(update), Some((hub, receiver))))
    });

    Box::pin(first.chain(rest))
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_send() {
        fn check<T: Send + Sync>() {}
        check::<Shared<maestro::protocol::types::RuntimeInfo>>();
    }

    #[tokio::test]
    async fn test_missed() {
        let (sender, receiver) = broadcast::channel(2);
        let hub = Arc::new(Hub {
            sender: sender.clone(),
            latest: Arc::default(),
            done: Arc::default(),
            _stop: CancellationToken::new().drop_guard(),
        });

        for i in 0..3 {
            let _ = sender.send(Item::Value(i));
        }
        let _ = sender.send(Item::End);

        // Continues with what is left.
        let updates: Vec<_> = updates(hub, receiver, None).map(Result::unwrap).collect().await;
        assert_eq!(updates, [Update::Missed, Update::Item(2)]);
    }
}
