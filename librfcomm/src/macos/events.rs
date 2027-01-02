//! Notifications about devices being connected and disconnected.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll, ready};

use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObject, NSString, ns_string};
use objc2_io_bluetooth::{IOBluetoothDevice, IOBluetoothUserNotification};

use tokio::sync::mpsc;

use crate::{Address, Error, Event, Result};

use super::central::Central;
use super::{address, dispatch, on_main, paired_devices};


/// Posted by IOBluetooth within each program, whenever a device has been paired or
/// unpaired. Does not tell which one.
///
/// This is not documented (as of macOS 27.3), but there is no other way to get notified
/// about this. If it is missing, we just never report [`Event::PairedChanged`].
fn paired_notification() -> &'static NSString {
    ns_string!("com.apple.bluetooth.devicePaired")
}


thread_local! {
    /// All observers, by their key. Only used on the main thread.
    static OBSERVERS: RefCell<HashMap<u64, Retained<Observer>>> = RefCell::new(HashMap::new());
}


/// Receives the events of an [`Observer`] and removes that on drop. In contrast to
/// the observer itself, this can be used on any thread.
pub struct Events {
    key: u64,
    events: mpsc::UnboundedReceiver<Event>,

    /// Devices reported as connected.
    connected: HashSet<Address>,

    /// Completes once Bluetooth has been turned off, or cannot be used any more.
    powered_off: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl Events {
    pub async fn new() -> Result<Self> {
        static NEXT_KEY: AtomicU64 = AtomicU64::new(0);

        // This may have changed since the session has been created.
        let mut central = Central::new();
        if !central.is_powered_on().await? {
            return Err(Error::PoweredOff);
        }

        let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel();

        // Create this first, so that the observer is removed if we get dropped while
        // waiting.
        let events = Self {
            key,
            events: rx,
            connected: HashSet::new(),
            powered_off: Box::pin(async move { let _ = central.wait_powered(false).await; }),
        };

        on_main(move || Observer::register(key, tx)).await??;

        Ok(events)
    }

    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Event>> {
        if let Poll::Ready(Some(event)) = self.events.poll_recv(cx) {
            match event {
                Event::Connected(address) => self.connected.insert(address),
                Event::Disconnected(address) => self.connected.remove(&address),
                Event::PairedChanged => false,
            };

            return Poll::Ready(Some(event));
        }

        if !self.events.is_closed() {
            ready!(self.powered_off.as_mut().poll(cx));

            // Continue with what has been sent until now.
            self.events.close();
            return self.poll_next(cx);
        }

        // Report the remaining devices ourselves, as the system may not do this in time.
        let address = self.connected.iter().next().copied();
        Poll::Ready(address.map(|address| {
            self.connected.remove(&address);
            Event::Disconnected(address)
        }))
    }
}

impl std::fmt::Debug for Events {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Events").field("connected", &self.connected).finish_non_exhaustive()
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        let key = self.key;
        dispatch(move || Observer::unregister(key));
    }
}


struct ObserverState {
    events: mpsc::UnboundedSender<Event>,

    /// Registration for new connections of any device.
    connects: RefCell<Option<Retained<IOBluetoothUserNotification>>>,

    /// Connected devices, with the registration for when they disconnect.
    ///
    /// Note: Do not call any functions of the system while borrowing this, as they
    /// may call the observer.
    connected: RefCell<HashMap<Address, Option<Retained<IOBluetoothUserNotification>>>>,
}

define_class!(
    // SAFETY: NSObject does not have any requirements for subclasses.
    #[unsafe(super(NSObject))]
    #[ivars = ObserverState]
    struct Observer;

    impl Observer {
        #[unsafe(method(deviceConnected:device:))]
        fn device_connected(
            &self,
            _notification: Option<&IOBluetoothUserNotification>,
            device: Option<&IOBluetoothDevice>,
        ) {
            if let Some(device) = device {
                self.connected(device);
            }
        }

        #[unsafe(method(deviceDisconnected:device:))]
        fn device_disconnected(
            &self,
            _notification: Option<&IOBluetoothUserNotification>,
            device: Option<&IOBluetoothDevice>,
        ) {
            if let Some(address) = device.and_then(address) {
                self.disconnected(address);
            }
        }

        // Note: In contrast to the other ones, this is called on any thread. So this
        // must not access anything but the sender.
        #[unsafe(method(pairedChanged:))]
        fn paired_changed(&self, _notification: Option<&NSNotification>) {
            let _ = self.ivars().events.send(Event::PairedChanged);
        }
    }
);

/// These have to be called on the main thread.
impl Observer {
    fn new(events: mpsc::UnboundedSender<Event>) -> Retained<Self> {
        let state = ObserverState {
            events,
            connects: RefCell::new(None),
            connected: RefCell::new(HashMap::new()),
        };

        let this = Self::alloc().set_ivars(state);

        // SAFETY: This is the initializer of NSObject.
        unsafe { msg_send![super(this), init] }
    }

    fn register(key: u64, events: mpsc::UnboundedSender<Event>) -> Result<()> {
        let this = Self::new(events);

        // SAFETY: We are on the main thread. The observer implements the method and is
        // valid until it has been unregistered.
        let connects = unsafe {
            IOBluetoothDevice::registerForConnectNotifications_selector(
                Some(&this),
                Some(sel!(deviceConnected:device:)),
            )
        };

        let connects = connects
            .ok_or_else(|| Error::Other("failed to register for connection events".into()))?;

        this.ivars().connects.replace(Some(connects));
        this.observe_paired();
        OBSERVERS.with_borrow_mut(|observers| observers.insert(key, this.clone()));

        // Do this last, so that we do not miss any devices. The system may also report
        // these itself, so they are only handled once.
        for device in paired_devices() {
            // SAFETY: We are on the main thread.
            if unsafe { device.isConnected() } {
                this.connected(&device);
            }
        }

        Ok(())
    }

    fn unregister(key: u64) {
        let Some(this) = OBSERVERS.with_borrow_mut(|observers| observers.remove(&key)) else { return };

        // SAFETY: The observer is a valid object.
        unsafe { NSNotificationCenter::defaultCenter().removeObserver(&this) };

        let connects = this.ivars().connects.take();
        let disconnects = this.ivars().connected.take();

        for notification in connects.into_iter().chain(disconnects.into_values().flatten()) {
            // SAFETY: We are on the main thread and only do this once.
            unsafe { notification.unregister() };
        }
    }

    /// Get notified when the paired devices change.
    fn observe_paired(&self) {
        // SAFETY: The observer implements the method, which can be called on any thread.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                self,
                sel!(pairedChanged:),
                Some(paired_notification()),
                None,
            );
        }
    }

    fn connected(&self, device: &IOBluetoothDevice) {
        let Some(address) = address(device) else { return };
        let state = self.ivars();

        if state.connected.borrow().contains_key(&address) {
            return;
        }

        state.connected.borrow_mut().insert(address, None);
        let _ = state.events.send(Event::Connected(address));

        // SAFETY: We are on the main thread. The observer implements the method and is
        // valid until it has been unregistered.
        let notification = unsafe {
            device.registerForDisconnectNotification_selector(
                Some(self),
                Some(sel!(deviceDisconnected:device:)),
            )
        };

        let Some(notification) = notification else {
            // The device is already gone again. Otherwise, we would never notice.
            tracing::debug!(%address, "failed to register for disconnect event");
            self.disconnected(address);
            return;
        };

        let unused = match state.connected.borrow_mut().get_mut(&address) {
            Some(entry) => entry.replace(notification),
            None => Some(notification),
        };

        if let Some(notification) = unused {
            // SAFETY: We are on the main thread and only do this once.
            unsafe { notification.unregister() };
        }
    }

    fn disconnected(&self, address: Address) {
        let state = self.ivars();

        // Separate statement, to not borrow this any longer than necessary.
        let entry = state.connected.borrow_mut().remove(&address);
        let Some(notification) = entry else { return };

        if let Some(notification) = notification {
            // SAFETY: We are on the main thread and only do this once.
            unsafe { notification.unregister() };
        }

        let _ = state.events.send(Event::Disconnected(address));
    }
}


#[cfg(test)]
mod test {
    use super::*;

    /// Does not need Bluetooth, as we post the notification ourselves.
    #[test]
    fn test_paired_changed() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let observer = Observer::new(tx);
        let center = NSNotificationCenter::defaultCenter();

        // SAFETY: The name is valid and there is no object.
        let post = || unsafe { center.postNotificationName_object(paired_notification(), None) };

        observer.observe_paired();
        post();
        assert_eq!(rx.try_recv(), Ok(Event::PairedChanged));

        // SAFETY: The observer is a valid object.
        unsafe { center.removeObserver(&observer) };
        post();
        assert!(rx.try_recv().is_err());
    }
}
