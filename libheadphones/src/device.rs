//! Access to a connected device.

use std::any::Any;
use std::pin::pin;
use std::sync::Arc;

use futures::StreamExt;

use tokio::sync::{mpsc, oneshot, OnceCell};

use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::action::{check_params, Record};
use crate::backend::{ChangeStream, DeviceOps, RecordStream};
use crate::change::Change;
use crate::description::Description;
use crate::info::Battery;
use crate::condition::Requirement;
use crate::property::PropertyInfo;
use crate::task::{complete, complete_or_stop, join};
use crate::value::Value;
use crate::{ActionId, Error, MonitorId, PropertyId};


/// A connected device. Cheap to clone, all clones access the same
/// connection. Has to be used from a Tokio runtime.
///
/// Anything that changes the device is completed in the background if its
/// future is dropped, so that the device is not left in between. This requires
/// that the driver of the connection continues to run, see
/// [`Self::shut_down`].
#[derive(Clone)]
pub struct Device {
    inner: Arc<Inner>,
}

struct Inner {
    backend: &'static str,
    ops: Box<dyn DeviceOps>,
    description: OnceCell<Arc<Description>>,

    /// Everything that changes the device, until it has completed.
    tasks: TaskTracker,

    /// Cancelled to stop all actions and monitors.
    shut_down: CancellationToken,
}

impl Device {
    /// Create a device, for backends.
    pub fn new(backend: &'static str, ops: impl DeviceOps + 'static) -> Self {
        let inner = Inner {
            backend,
            ops: Box::new(ops),
            description: OnceCell::new(),
            tasks: TaskTracker::new(),
            shut_down: CancellationToken::new(),
        };

        Self { inner: Arc::new(inner) }
    }

    /// Whether both access the same connection.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// ID of the backend used for this device, see
    /// [`Backend::id`](crate::Backend::id).
    pub fn backend(&self) -> &'static str {
        self.inner.backend
    }

    /// The service of the vendor crate, for features not covered here.
    /// Downcast it to the service type of the backend, e.g.
    /// `googlepixel::Service`.
    pub fn vendor(&self) -> &dyn Any {
        self.inner.ops.vendor()
    }

    /// What the device is and which properties it has. Determined once, which
    /// may take a moment, e.g. to check which settings the device supports.
    pub async fn describe(&self) -> Result<Arc<Description>, Error> {
        let description = self.inner.description
            .get_or_try_init(|| async { self.inner.ops.describe().await.map(Arc::new) })
            .await?;

        Ok(description.clone())
    }

    /// Description of the property with the given ID.
    pub async fn property(&self, id: &PropertyId) -> Result<PropertyInfo, Error> {
        let description = self.describe().await?;
        property(&description, id).cloned()
    }

    /// Read a property. Fails with [`Error::NotReadable`] if its changes are
    /// only reported, see [`Access::read`](crate::Access::read).
    pub async fn get(&self, id: &PropertyId) -> Result<Value, Error> {
        let description = self.describe().await?;
        let property = property(&description, id)?;

        if !property.access.read {
            return Err(Error::NotReadable(property.id.clone()));
        }

        self.inner.ops.get(property).await
    }

    /// Read several properties, e.g. all of them, and return their values in
    /// the given order. Faster than reading them one by one if the device
    /// stores some of them together. Each value fails on its own, e.g. with
    /// [`Error::UnknownProperty`].
    pub async fn get_many(&self, ids: &[PropertyId]) -> Result<Vec<Result<Value, Error>>, Error> {
        let description = self.describe().await?;

        let checked: Vec<_> = ids.iter()
            .map(|id| {
                let property = property(&description, id)?;

                if property.access.read {
                    Ok(property)
                } else {
                    Err(Error::NotReadable(property.id.clone()))
                }
            })
            .collect();

        let readable: Vec<_> = checked.iter().filter_map(|p| p.as_ref().ok().copied()).collect();
        let values = self.inner.ops.get_many(&readable).await;

        Ok(merge(checked, values))
    }

    /// Change a setting. Only accepts the values offered by the vendor, see
    /// [`PropertyInfo::kind`], except read-only choices. Fails with
    /// [`Error::InvalidValue`] otherwise, and with [`Error::ReadOnly`] for
    /// states.
    ///
    /// Fails with [`Error::Blocked`] if the setting cannot be changed right
    /// now, see [`PropertyInfo::writable_when`]. If that depends on something,
    /// this reads it first. [`Store::set`](crate::Store::set) uses the values
    /// it holds instead.
    pub async fn set(&self, id: &PropertyId, value: Value) -> Result<(), Error> {
        let description = self.describe().await?;
        let property = accepting(&description, id, &value)?;

        self.check_blocked(property, property.writable_when.as_ref()).await?;
        self.write(property, value).await
    }

    /// Same as [`Self::set`], without checking whether the setting can be
    /// changed right now.
    pub(crate) async fn set_unblocked(&self, id: &PropertyId, value: Value) -> Result<(), Error> {
        let description = self.describe().await?;
        let property = accepting(&description, id, &value)?;
        self.write(property, value).await
    }

    async fn write(&self, property: &PropertyInfo, value: Value) -> Result<(), Error> {
        let (device, property) = (self.clone(), property.clone());

        complete(self.inner.tasks.track_future(async move {
            device.inner.ops.set(&property, value).await
        })).await
    }

    /// Fail with [`Error::Blocked`] if the requirements are not met, given the
    /// current state of the device. Leaves it to the device if that cannot be
    /// told.
    async fn check_blocked(
        &self,
        property: &PropertyInfo,
        requirements: impl IntoIterator<Item = &Requirement>,
    ) -> Result<(), Error> {
        let requirements: Vec<_> = requirements.into_iter().collect();

        let ids: Vec<_> = requirements.iter()
            .flat_map(|required| required.condition.properties())
            .cloned()
            .collect();

        let values = if ids.is_empty() { Vec::new() } else { self.get_many(&ids).await? };
        let values = values.into_iter()
            .map(Error::if_known)
            .collect::<Result<Vec<_>, _>>()?;

        let battery = if requirements.iter().any(|required| required.condition.depends_on_battery()) {
            Error::if_known(self.battery().await)?
        } else {
            None
        };

        let current = |id: &PropertyId| values[ids.iter().position(|i| i == id)?].clone();

        match requirements.iter().find_map(|required| required.unmet(&current, battery.as_ref())) {
            Some(reason) => Err(Error::Blocked { id: property.id.clone(), reason: reason.into() }),
            None => Ok(()),
        }
    }

    /// Current battery levels. Fails with [`Error::Unsupported`] if the
    /// device does not report them.
    pub async fn battery(&self) -> Result<Battery, Error> {
        self.inner.ops.battery().await
    }

    /// Details about the device, e.g. firmware versions and serial numbers,
    /// with the fields of [`Description::details`] the device provides.
    /// Fails with [`Error::Unsupported`] if it has none.
    pub async fn details(&self) -> Result<Record, Error> {
        if self.describe().await?.details.is_empty() {
            return Err(Error::Unsupported);
        }

        self.inner.ops.details().await
    }

    /// Apply a value without storing it, e.g. gains of the custom EQ while the
    /// user moves a slider. Fails with [`Error::Unsupported`] if the property
    /// does not support this, see [`Access::preview`](crate::Access::preview),
    /// and with [`Error::Blocked`] if it would not have any effect right now,
    /// see [`PropertyInfo::previewable_when`]. Otherwise, works as
    /// [`Device::set`].
    ///
    /// The value may be lost when changing other settings, so store it with
    /// [`Device::set`] in the end, or set the previous value to go back. Do not
    /// call this again before it has completed, or use
    /// [`Store::preview`](crate::Store::preview), which takes care of that.
    pub async fn preview(&self, id: &PropertyId, value: Value) -> Result<(), Error> {
        let description = self.describe().await?;
        let property = previewable(&description, id, &value)?;

        let requirements = property.writable_when.iter().chain(&property.previewable_when);
        self.check_blocked(property, requirements).await?;
        self.preview_unblocked(id, value).await
    }

    /// Same as [`Self::preview`], without checking whether this has an effect
    /// right now.
    pub(crate) async fn preview_unblocked(&self, id: &PropertyId, value: Value) -> Result<(), Error> {
        let description = self.describe().await?;
        let (device, property) = (self.clone(), previewable(&description, id, &value)?.clone());

        complete(self.inner.tasks.track_future(async move {
            device.inner.ops.preview(&property, value).await
        })).await
    }

    /// Changes reported by the device, e.g. of properties with
    /// [`Access::notify`](crate::Access::notify) and battery levels. Ends
    /// with an error when the device stops reporting, usually
    /// [`Error::ConnectionLost`]. Each call creates a separate stream. Fails
    /// with [`Error::Unsupported`] if the device does not report any changes.
    pub async fn changes(&self) -> Result<ChangeStream, Error> {
        let description = self.describe().await?;
        let changes = self.inner.ops.changes().await?;

        // Vendor crates report everything the device sends.
        let is_described = move |change: &Result<Change, Error>| match change {
            Ok(Change::Property { id, .. }) => description.property(id).is_some(),
            _ => true,
        };

        Ok(changes.filter(move |change| std::future::ready(is_described(change))).boxed())
    }

    /// Change a setting to a value that is not necessarily offered by the
    /// vendor, e.g. a level the app does not offer. The value must still
    /// have the right type, and the vendor crate may still reject it. Also
    /// does not check whether the setting can be changed right now. States
    /// cannot be changed this way either.
    pub async fn set_unchecked(&self, id: &PropertyId, value: Value) -> Result<(), Error> {
        let description = self.describe().await?;
        let property = writable(&description, id)?;
        self.write(property, value).await
    }

    /// Run an action, e.g. skip to the next track or test the fit of the
    /// eartips, and return its result, which is empty if the action has none.
    ///
    /// Parameters not given take their default. Fails with
    /// [`Error::InvalidParam`] if a parameter is unknown, missing, or its
    /// value is not offered.
    ///
    /// Cancelling `stop` or dropping the future stops the action: it then
    /// restores the normal operation of the device and fails with
    /// [`Error::Cancelled`]. If the device could not be reached for that, it
    /// fails with the respective error instead, see [`Error::is_unreachable`].
    /// Run [`ActionInfo::recovery`](crate::ActionInfo::recovery) in that case,
    /// after connecting again.
    pub async fn run(&self, id: &ActionId, params: Record, stop: CancellationToken) -> Result<Record, Error> {
        let description = self.describe().await?;
        let action = description.action(id).ok_or_else(|| Error::UnknownAction(id.clone()))?.clone();
        let params = check_params(&action.params, params)?;
        self.check_running(&stop)?;

        let device = self.clone();
        complete_or_stop(&stop, |stop| self.stoppable(stop.clone(), async move {
            device.inner.ops.run(&action, params, stop).await
        })).await
    }

    /// Start monitoring, e.g. head gestures, and return the reported records.
    ///
    /// Parameters work as for [`Device::run`]. Cancelling `stop` stops
    /// monitoring: the stream then ends once the normal operation of the
    /// device has been restored, or with an error if that failed. It also
    /// ends with an error if the device stops reporting, e.g. because the
    /// connection has been lost. Dropping the stream also stops monitoring, in
    /// the background.
    pub async fn monitor(&self, id: &MonitorId, params: Record, stop: CancellationToken) -> Result<RecordStream, Error> {
        let description = self.describe().await?;
        let monitor = description.monitor(id).ok_or_else(|| Error::UnknownMonitor(id.clone()))?.clone();
        let params = check_params(&monitor.params, params)?;
        self.check_running(&stop)?;

        let stop = stop.child_token();
        let guard = stop.clone().drop_guard();

        let (started, start) = oneshot::channel();
        let (sender, receiver) = mpsc::unbounded_channel();
        let device = self.clone();

        // The stream has to be polled until it ends, to restore the normal
        // operation of the device. So do that here, also if nobody receives the
        // records any more.
        let task = tokio::spawn(self.stoppable(stop.clone(), async move {
            let mut records = match device.inner.ops.monitor(&monitor, params, stop).await {
                Ok(records) => records,
                Err(err) => {
                    let _ = started.send(Err(err));
                    return;
                },
            };

            let _ = started.send(Ok(()));

            while let Some(record) = records.next().await {
                let _ = sender.send(record);
            }
        }));

        match start.await {
            Ok(result) => result?,
            Err(_) => return Err(join(task).await.err().unwrap_or(Error::Cancelled)),
        }

        // Stops monitoring when the stream is dropped, or once it has ended.
        let state = Some((receiver, task, guard));
        let records = futures::stream::unfold(state, |state| async move {
            let (mut receiver, task, guard) = state?;

            match receiver.recv().await {
                Some(record) => Some((record, Some((receiver, task, guard)))),
                // Only fails if it did not end by itself.
                None => Some((Err(join(task).await.err()?), None)),
            }
        });

        Ok(records.boxed())
    }

    /// Stop all actions and monitors, and wait until these have restored the
    /// normal operation of the device, and until settings that are being
    /// changed have been sent. No action or monitor can be started after that,
    /// they fail with [`Error::Cancelled`].
    ///
    /// Call this before closing the connection, i.e. dropping its driver, which
    /// has to run in the meantime.
    pub async fn shut_down(&self) {
        self.inner.shut_down.cancel();
        self.inner.tasks.close();
        self.inner.tasks.wait().await;
    }

    /// Fail if an action or monitor would be stopped right away.
    fn check_running(&self, stop: &CancellationToken) -> Result<(), Error> {
        if stop.is_cancelled() || self.inner.shut_down.is_cancelled() {
            return Err(Error::Cancelled);
        }

        Ok(())
    }

    /// A task that [`Self::shut_down`] waits for after cancelling `stop`.
    fn stoppable<F: Future>(&self, stop: CancellationToken, task: F) -> impl Future<Output = F::Output> + use<F> {
        let shut_down = self.inner.shut_down.clone();

        self.inner.tasks.track_future(async move {
            let mut task = pin!(task);

            tokio::select! {
                result = &mut task => result,
                () = shut_down.cancelled() => {
                    stop.cancel();
                    task.await
                },
            }
        })
    }
}


/// Combine properties that may have failed a check with the values read for the
/// others, in the same order.
pub(crate) fn merge<T>(
    checked: impl IntoIterator<Item = Result<T, Error>>,
    values: impl IntoIterator<Item = Result<Value, Error>>,
) -> Vec<Result<Value, Error>> {
    let mut values = values.into_iter();

    checked.into_iter()
        .map(|property| property.and_then(|_| values.next().unwrap_or(Err(Error::Unavailable))))
        .collect()
}


/// The property with the given ID.
fn property<'a>(description: &'a Description, id: &PropertyId) -> Result<&'a PropertyInfo, Error> {
    description.property(id).ok_or_else(|| Error::UnknownProperty(id.clone()))
}

/// The property with the given ID, if it can be changed.
fn writable<'a>(description: &'a Description, id: &PropertyId) -> Result<&'a PropertyInfo, Error> {
    let property = property(description, id)?;

    if property.access.write {
        Ok(property)
    } else {
        Err(Error::ReadOnly(property.id.clone()))
    }
}

/// The property with the given ID, if it can be changed to the given value.
pub(crate) fn accepting<'a>(description: &'a Description, id: &PropertyId, value: &Value) -> Result<&'a PropertyInfo, Error> {
    let property = writable(description, id)?;

    if property.kind.accepts(value) {
        Ok(property)
    } else {
        Err(Error::InvalidValue)
    }
}

/// The property with the given ID, if the given value can be previewed.
pub(crate) fn previewable<'a>(description: &'a Description, id: &PropertyId, value: &Value) -> Result<&'a PropertyInfo, Error> {
    let property = accepting(description, id, value)?;

    if property.access.preview {
        Ok(property)
    } else {
        Err(Error::Unsupported)
    }
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Device")
            .field("backend", &self.inner.backend)
            .finish_non_exhaustive()
    }
}


#[cfg(test)]
mod test {
    use std::time::Duration;

    use futures::future::{BoxFuture, FutureExt};

    use tokio::sync::watch;

    use crate::action::{ActionInfo, MonitorInfo};
    use crate::condition::{Condition, Requirement};
    use crate::info::Info;
    use crate::property::Access;
    use crate::value::ValueKind;
    use crate::{Description, Model};

    use super::*;

    #[test]
    fn test_send() {
        fn check<T: Send + Sync>() {}
        check::<Device>();
    }

    /// Device with switches that are on, failing for `broken`. Contains whether
    /// an action or monitor is running.
    #[derive(Default)]
    struct Fake(watch::Sender<bool>);

    const ACTION: ActionId = ActionId::from_static("action");
    const MONITOR: MonitorId = MonitorId::from_static("monitor");

    /// Monitor that panics after the first record.
    const PANIC: MonitorId = MonitorId::from_static("panic");

    impl DeviceOps for Fake {
        fn vendor(&self) -> &dyn Any {
            &()
        }

        fn describe(&self) -> BoxFuture<'_, Result<Description, Error>> {
            let property = |id, access| {
                PropertyInfo::new(PropertyId::from_static(id), Info::new(id), ValueKind::Switch, access)
            };

            // Can only be changed while the other property has the given value.
            let requires = |id, other, value| PropertyInfo {
                writable_when: Some(Requirement {
                    condition: Condition::is(PropertyId::from_static(other), Value::Bool(value)),
                    reason: "Not right now.".into(),
                }),
                ..property(id, Access::SETTING.preview(true))
            };

            let description = Description {
                vendor: "test".into(),
                model: Model::Known("test".into()),
                form_factor: None,
                properties: vec![
                    property("on", Access::SETTING),
                    property("broken", Access::SETTING),
                    property("reported", Access { read: false, ..Access::STATE.notify(true) }),
                    PropertyInfo {
                        previewable_when: Some(Requirement {
                            condition: Condition::is(PropertyId::from_static("on"), Value::Bool(false)),
                            reason: "No effect.".into(),
                        }),
                        ..requires("while-on", "on", true)
                    },
                    requires("while-off", "on", false),
                    requires("unclear", "broken", false),
                ],
                actions: vec![ActionInfo {
                    id: ACTION,
                    info: Info::new("Action"),
                    params: Vec::new(),
                    result: Vec::new(),
                    duration: None,
                    recovery: None,
                }],
                monitors: [MONITOR, PANIC].map(|id| MonitorInfo {
                    id,
                    info: Info::new("Monitor"),
                    params: Vec::new(),
                    fields: Vec::new(),
                    recovery: None,
                }).into(),
                details: Vec::new(),
                groups: Vec::new(),
            };

            Box::pin(async { Ok(description) })
        }

        fn get<'a>(&'a self, property: &'a PropertyInfo) -> BoxFuture<'a, Result<Value, Error>> {
            Box::pin(async move {
                match property.id.as_str() {
                    "broken" => Err(Error::NoResponse),
                    _ => Ok(Value::Bool(true)),
                }
            })
        }

        /// Takes a while if there is something running.
        fn set<'a>(&'a self, _property: &'a PropertyInfo, _value: Value) -> BoxFuture<'a, Result<(), Error>> {
            Box::pin(async {
                if *self.0.borrow() {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    self.0.send_replace(false);
                }
                Ok(())
            })
        }

        fn changes(&self) -> BoxFuture<'_, Result<ChangeStream, Error>> {
            let changes = ["other", "on"].map(|id| {
                Ok(Change::Property { id: PropertyId::from_static(id), value: Some(Value::Bool(true)) })
            });
            let changes = futures::stream::iter(changes).chain(futures::stream::iter([Err(Error::NoResponse)]));

            Box::pin(async { Ok(changes.boxed()) })
        }

        fn preview<'a>(&'a self, _property: &'a PropertyInfo, _value: Value) -> BoxFuture<'a, Result<(), Error>> {
            Box::pin(async { Ok(()) })
        }

        fn run<'a>(
            &'a self,
            _action: &'a ActionInfo,
            _params: Record,
            stop: CancellationToken,
        ) -> BoxFuture<'a, Result<Record, Error>> {
            Box::pin(async move {
                self.0.send_replace(true);
                stop.cancelled().await;

                // Restoring the device takes a while.
                tokio::time::sleep(Duration::from_secs(1)).await;
                self.0.send_replace(false);
                Err(Error::Cancelled)
            })
        }

        fn monitor<'a>(
            &'a self,
            monitor: &'a MonitorInfo,
            _params: Record,
            stop: CancellationToken,
        ) -> BoxFuture<'a, Result<RecordStream, Error>> {
            if monitor.id == PANIC {
                let records = futures::stream::iter([true, false])
                    .map(|ok| if ok { Ok(Record::new()) } else { panic!("monitor failed") });
                return Box::pin(async { Ok(records.boxed()) });
            }

            let running = self.0.clone();
            running.send_replace(true);

            let start = futures::stream::iter([Ok(Record::new()), Ok(Record::new())]);
            let end = futures::stream::once(async move {
                stop.cancelled().await;
                tokio::time::sleep(Duration::from_secs(1)).await;
                running.send_replace(false);
            }).filter_map(|()| async { None });

            Box::pin(async { Ok(start.chain(end).boxed()) })
        }
    }

    /// Dropping an action or monitor stops it, and still restores the device.
    #[tokio::test(start_paused = true)]
    async fn test_stop() {
        let fake = Fake::default();
        let mut running = fake.0.subscribe();
        let device = Device::new("test", fake);
        let action = ACTION;

        // Does not affect the token of the caller when dropped.
        let stop = CancellationToken::new();
        tokio::select! {
            _ = device.run(&action, Record::new(), stop.clone()) => panic!("completed"),
            _ = async { running.wait_for(|r| *r).await.map(drop) } => {},
        }
        running.wait_for(|r| !*r).await.unwrap();
        assert!(!stop.is_cancelled());

        // Completes only after the device has been restored.
        let stopped = async {
            running.wait_for(|r| *r).await.unwrap();
            stop.cancel();
        };
        let (result, ()) = tokio::join!(device.run(&action, Record::new(), stop.clone()), stopped);
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(!*running.borrow());

        let mut records = device.monitor(&MONITOR, Record::new(), CancellationToken::new()).await.unwrap();
        assert!(records.next().await.unwrap().is_ok());
        assert!(*running.borrow());
        drop(records);
        running.wait_for(|r| !*r).await.unwrap();

        let stop = CancellationToken::new();
        let mut records = device.monitor(&MONITOR, Record::new(), stop.clone()).await.unwrap();
        stop.cancel();
        while let Some(record) = records.next().await {
            record.unwrap();
        }
        assert!(!*running.borrow());
    }

    /// Shutting down does the same for everything that is running.
    #[tokio::test(start_paused = true)]
    async fn test_shut_down() {
        let fake = Fake::default();
        let mut running = fake.0.subscribe();
        let device = Device::new("test", fake);

        let action = tokio::spawn({
            let device = device.clone();
            async move { device.run(&ACTION, Record::new(), CancellationToken::new()).await }
        });
        running.wait_for(|r| *r).await.unwrap();
        device.shut_down().await;
        assert!(!*running.borrow_and_update());
        assert!(matches!(action.await.unwrap(), Err(Error::Cancelled)));

        // Nothing is started after that.
        let stop = CancellationToken::new();
        assert!(matches!(device.run(&ACTION, Record::new(), stop.clone()).await, Err(Error::Cancelled)));
        assert!(matches!(device.monitor(&MONITOR, Record::new(), stop).await.map(drop), Err(Error::Cancelled)));
        assert!(!running.has_changed().unwrap());

        let fake = Fake::default();
        let running = fake.0.subscribe();
        let device = Device::new("test", fake);
        let mut records = device.monitor(&MONITOR, Record::new(), CancellationToken::new()).await.unwrap();
        device.shut_down().await;
        assert!(!*running.borrow());
        while let Some(record) = records.next().await {
            record.unwrap();
        }
    }

    /// Settings are changed completely even if the future is dropped, which
    /// shutting down waits for.
    #[tokio::test(start_paused = true)]
    async fn test_set_dropped() {
        let running = watch::Sender::new(true);
        let device = Device::new("test", Fake(running.clone()));
        let on = PropertyId::from_static("on");

        let set = device.set(&on, Value::Bool(true));
        assert!(tokio::time::timeout(Duration::from_millis(100), set).await.is_err());
        assert!(*running.borrow());
        device.shut_down().await;
        assert!(!*running.borrow());
    }

    /// Dropping a monitor while it is being started stops it as well, and does
    /// not cancel the token of the caller.
    #[tokio::test(start_paused = true)]
    async fn test_monitor_dropped() {
        let fake = Fake::default();
        let mut running = fake.0.subscribe();
        let device = Device::new("test", fake);
        let stop = CancellationToken::new();

        device.describe().await.unwrap();
        assert!(device.monitor(&MONITOR, Record::new(), stop.clone()).now_or_never().is_none());
        running.wait_for(|r| *r).await.unwrap();
        running.wait_for(|r| !*r).await.unwrap();
        assert!(!stop.is_cancelled());

        drop(device.monitor(&MONITOR, Record::new(), stop.clone()).await.unwrap());
        running.wait_for(|r| !*r).await.unwrap();
        assert!(!stop.is_cancelled());

        // Not started at all if stopped already.
        stop.cancel();
        assert!(matches!(device.monitor(&MONITOR, Record::new(), stop).await.map(drop), Err(Error::Cancelled)));
    }

    /// Panics of a backend are not hidden.
    #[tokio::test]
    #[should_panic(expected = "monitor failed")]
    async fn test_monitor_panic() {
        let device = Device::new("test", Fake::default());
        let mut records = device.monitor(&PANIC, Record::new(), CancellationToken::new()).await.unwrap();
        assert!(records.next().await.unwrap().is_ok());
        records.next().await;
    }

    /// Changes of properties that are not in the description are not reported.
    #[tokio::test]
    async fn test_changes() {
        let device = Device::new("test", Fake::default());
        let changes: Vec<_> = device.changes().await.unwrap().collect().await;

        assert!(matches!(&changes[..], [Ok(Change::Property { id, .. }), Err(Error::NoResponse)] if *id == "on"));
    }

    #[tokio::test]
    async fn test_get_many() {
        let device = Device::new("test", Fake::default());

        let ids = ["reported", "on", "unknown", "broken", "on"].map(PropertyId::from_static);
        let values = device.get_many(&ids).await.unwrap();

        // Values are in the given order, and fail on their own.
        assert!(matches!(values[0], Err(Error::NotReadable(_))));
        assert!(matches!(values[1], Ok(Value::Bool(true))));
        assert!(matches!(values[2], Err(Error::UnknownProperty(_))));
        assert!(matches!(values[3], Err(Error::NoResponse)));
        assert!(matches!(values[4], Ok(Value::Bool(true))));
        assert_eq!(values.len(), 5);

        assert!(matches!(device.get(&ids[0]).await, Err(Error::NotReadable(_))));
        assert!(matches!(device.set(&ids[0], Value::Bool(true)).await, Err(Error::ReadOnly(_))));
        assert!(matches!(device.preview(&ids[1], Value::Bool(true)).await, Err(Error::Unsupported)));
    }

    /// Settings that cannot be changed right now are refused.
    #[tokio::test]
    async fn test_blocked() {
        let device = Device::new("test", Fake::default());
        let on = || Value::Bool(true);

        device.set(&PropertyId::from_static("while-on"), on()).await.unwrap();

        let id = PropertyId::from_static("while-off");
        let err = device.set(&id, on()).await.unwrap_err();
        assert!(matches!(err, Error::Blocked { id: i, reason } if i == id && reason == "Not right now."));
        device.set_unchecked(&id, on()).await.unwrap();

        // Previews may require something else as well.
        assert!(matches!(device.preview(&id, on()).await, Err(Error::Blocked { .. })));
        let id = PropertyId::from_static("while-on");
        assert!(matches!(device.preview(&id, on()).await, Err(Error::Blocked { reason, .. }) if reason == "No effect."));
        device.set(&id, on()).await.unwrap();

        // Left to the device if this cannot be told.
        device.set(&PropertyId::from_static("unclear"), on()).await.unwrap();
    }
}
