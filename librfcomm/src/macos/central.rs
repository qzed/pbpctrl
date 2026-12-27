//! Permission to use Bluetooth, and whether it is turned on.
//!
//! IOBluetooth would ask the user for permission on its own on first use, but blocks
//! the main thread until they have answered. It also does not report when Bluetooth is
//! turned on or off. CoreBluetooth needs the same permission, but does neither block
//! nor require the main thread. So use that instead, and before using IOBluetooth.

use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_bluetooth::{
    CBCentralManager, CBCentralManagerDelegate, CBManager, CBManagerAuthorization, CBManagerState,
};
use objc2_foundation::{NSObject, NSObjectProtocol};

use tokio::sync::watch;

use crate::{Error, Result};


/// Check whether we are allowed to use Bluetooth, without asking the user.
pub fn check_permission() -> Result<()> {
    match authorization() {
        CBManagerAuthorization::AllowedAlways => Ok(()),
        _ => Err(Error::PermissionDenied),
    }
}

fn authorization() -> CBManagerAuthorization {
    // SAFETY: This does not have any requirements and can be called anywhere.
    unsafe { CBManager::authorization_class() }
}


/// Watches the state of Bluetooth. Creating this asks the user for permission, if they
/// have not decided yet.
pub struct Central {
    state: watch::Receiver<CBManagerState>,
    manager: Option<Manager>,

    /// Serial queue used for the manager.
    queue: DispatchRetained<DispatchQueue>,
}

impl Central {
    pub fn new() -> Self {
        let queue = DispatchQueue::new("rfcomm-central", DispatchQueueAttr::SERIAL);

        let (tx, rx) = watch::channel(CBManagerState::Unknown);
        let delegate = CentralDelegate::new(tx);

        // SAFETY: The delegate implements the correct protocol, can be called on any
        // thread, and is not released before the manager.
        let manager = unsafe {
            let delegate = ProtocolObject::from_ref(&*delegate);
            CBCentralManager::initWithDelegate_queue(CBCentralManager::alloc(), Some(delegate), Some(&queue))
        };

        Self { state: rx, manager: Some(Manager { _manager: manager, _delegate: delegate }), queue }
    }

    /// Whether Bluetooth is turned on. Waits until the user has decided whether we are
    /// allowed to use it, and fails if we are not.
    pub async fn is_powered_on(&mut self) -> Result<bool> {
        loop {
            let state = *self.state.borrow_and_update();

            match state {
                CBManagerState::PoweredOn => return Ok(true),
                CBManagerState::PoweredOff => return Ok(false),
                CBManagerState::Unsupported => return Err(Error::Other("Bluetooth is not supported".into())),
                CBManagerState::Unauthorized if authorization() != CBManagerAuthorization::NotDetermined => {
                    return Err(Error::PermissionDenied);
                }
                // Not known yet, or about to change.
                _ => self.changed().await?,
            }
        }
    }

    /// Wait until Bluetooth is turned on or off.
    pub async fn wait_powered(&mut self, on: bool) -> Result<()> {
        while self.is_powered_on().await? != on {
            self.changed().await?;
        }

        Ok(())
    }

    async fn changed(&mut self) -> Result<()> {
        self.state.changed().await.map_err(|err| Error::Other(err.into()))
    }
}

impl Drop for Central {
    fn drop(&mut self) {
        // Do not release the manager while it is calling the delegate.
        let manager = self.manager.take();
        self.queue.exec_async(move || drop(manager));
    }
}

/// The manager and its delegate, as it does not retain that.
struct Manager {
    _manager: Retained<CBCentralManager>,
    _delegate: Retained<CentralDelegate>,
}

// SAFETY: After creating these, they are only used by the system on their queue, and are
// released there.
unsafe impl Send for Manager {}


define_class!(
    // SAFETY: NSObject does not have any requirements for subclasses.
    #[unsafe(super(NSObject))]
    #[ivars = watch::Sender<CBManagerState>]
    struct CentralDelegate;

    // SAFETY: NSObjectProtocol does not have any requirements.
    unsafe impl NSObjectProtocol for CentralDelegate {}

    // SAFETY: The signatures match the ones of the protocol.
    unsafe impl CBCentralManagerDelegate for CentralDelegate {
        #[unsafe(method(centralManagerDidUpdateState:))]
        fn did_update_state(&self, manager: &CBCentralManager) {
            // SAFETY: We are on the queue of the manager.
            let state = unsafe { manager.state() };
            tracing::debug!(?state, "Bluetooth state changed");

            self.ivars().send_replace(state);
        }
    }
);

impl CentralDelegate {
    fn new(state: watch::Sender<CBManagerState>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(state);

        // SAFETY: This is the initializer of NSObject.
        unsafe { msg_send![super(this), init] }
    }
}
