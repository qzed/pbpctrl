//! Service discovery.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::NSObject;
use objc2_io_bluetooth::{IOBluetoothDevice, IOBluetoothSDPDataElement, IOBluetoothSDPServiceRecord};

use tokio::sync::oneshot;
use tokio::time::timeout;

use uuid::Uuid;

use crate::{Address, Error, Result};

use super::{IOReturn, check, find_device, on_main};


/// Time limit for connecting to the device, and for asking it for its services.
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);


pub struct Record {
    /// Types of the service, starting with the most specific one.
    pub services: Vec<Uuid>,

    /// RFCOMM channel of the service.
    pub channel: Option<u8>,
}

/// Get the last known services of a device. Has to be called on the main thread.
pub fn records(device: &IOBluetoothDevice) -> Vec<Record> {
    // SAFETY: We are on the main thread.
    let records = unsafe { device.services() };

    records.iter()
        .flat_map(|records| records.iter())
        .filter_map(|record| record.downcast::<IOBluetoothSDPServiceRecord>().ok())
        .map(|record| Record { services: services(&record), channel: channel(&record) })
        .collect()
}

fn services(record: &IOBluetoothSDPServiceRecord) -> Vec<Uuid> {
    const SERVICE_CLASS_ID_LIST: u16 = 0x0001;

    // SAFETY: We are on the main thread.
    let Some(element) = (unsafe { record.getAttributeDataElement(SERVICE_CLASS_ID_LIST) }) else {
        return Vec::new();
    };

    // Lists with a single entry are replaced by that entry.
    //
    // SAFETY: We are on the main thread.
    let Some(list) = (unsafe { element.getArrayValue() }) else {
        return uuid(&element).into_iter().collect();
    };

    list.iter()
        .filter_map(|element| element.downcast::<IOBluetoothSDPDataElement>().ok())
        .filter_map(|element| uuid(&element))
        .collect()
}

fn uuid(element: &IOBluetoothSDPDataElement) -> Option<Uuid> {
    // SAFETY: We are on the main thread. This also converts short UUIDs to full
    // ones.
    let uuid = unsafe { element.getUUIDValue()?.getUUIDWithLength(16)? };

    Uuid::from_slice(&uuid.to_vec()).ok()
}

fn channel(record: &IOBluetoothSDPServiceRecord) -> Option<u8> {
    let mut channel = 0;

    // SAFETY: We are on the main thread and the pointer is valid during the call.
    let status = unsafe { record.getRFCOMMChannelID(&mut channel) };

    (status == 0).then_some(channel)
}


/// Ask the device for its services, to update its [`records()`].
pub async fn update(address: Address) -> Result<()> {
    request(address, Request::Query).await
}

/// Ask the device for the RFCOMM channel of a service.
pub async fn find_channel(address: Address, uuid: Uuid) -> Result<u8> {
    // The channel can change between connections, so do not rely on what is
    // already known to the system.
    let result = update(address).await;

    if let Err(err) = &result {
        tracing::debug!(%address, error=%err, "failed to query services, using last known ones");
    }

    let channel = on_main(move || {
        let records = records(&*find_device(address)?);

        let channel = records.into_iter()
            .find(|record| record.channel.is_some() && record.services.contains(&uuid))
            .and_then(|record| record.channel);

        Ok(channel)
    }).await??;

    match channel {
        Some(channel) => Ok(channel),
        None => Err(result.err().unwrap_or(Error::ServiceNotFound(uuid))),
    }
}

/// Connect to the device, if it is not connected yet. Has to be done before
/// [`find_channel()`] and [`update()`].
pub async fn connect(address: Address) -> Result<()> {
    request(address, Request::Connect).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    /// Connect to the device, if it is not connected yet.
    Connect,

    /// Query its services.
    Query,
}

async fn request(address: Address, request: Request) -> Result<()> {
    let message = match request {
        Request::Connect => "failed to connect to device",
        Request::Query => "failed to query services",
    };

    let (tx, rx) = oneshot::channel();

    let started = on_main(move || {
        let device = find_device(address)?;

        // SAFETY: We are on the main thread.
        let connected = unsafe { device.isConnected() };

        match request {
            Request::Connect if connected => return Ok(false),
            // This would connect to the device, but never report that it is complete.
            Request::Query if !connected => return Err(Error::Other("the device is not connected".into())),
            _ => {}
        }

        let delegate = QueryDelegate::new(tx);

        // SAFETY: We are on the main thread. The delegate implements the required
        // method and is valid until that has been called.
        let status = unsafe {
            match request {
                Request::Connect => device.openConnection_(Some(&delegate)),
                Request::Query => device.performSDPQuery(Some(&delegate)),
            }
        };

        if status != 0 {
            delegate.finish();
        }

        check(status, message).map(|()| true)
    }).await??;

    if !started {
        return Ok(());
    }

    let status = timeout(QUERY_TIMEOUT, rx).await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::NotRunning)?;

    check(status, message)
}


struct QueryState {
    result: Cell<Option<oneshot::Sender<IOReturn>>>,

    /// Keeps the delegate alive until the request is complete, as we cannot cancel
    /// that and do not know whether the system does this for us.
    this: RefCell<Option<Retained<QueryDelegate>>>,
}

define_class!(
    // SAFETY: NSObject does not have any requirements for subclasses.
    #[unsafe(super(NSObject))]
    #[ivars = QueryState]
    struct QueryDelegate;

    impl QueryDelegate {
        #[unsafe(method(connectionComplete:status:))]
        fn connection_complete(&self, _device: Option<&IOBluetoothDevice>, status: IOReturn) {
            self.complete(status);
        }

        #[unsafe(method(sdpQueryComplete:status:))]
        fn query_complete(&self, _device: Option<&IOBluetoothDevice>, status: IOReturn) {
            self.complete(status);
        }
    }
);

impl QueryDelegate {
    fn new(result: oneshot::Sender<IOReturn>) -> Retained<Self> {
        let state = QueryState { result: Cell::new(Some(result)), this: RefCell::new(None) };
        let this = Self::alloc().set_ivars(state);

        // SAFETY: This is the initializer of NSObject.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };

        this.ivars().this.replace(Some(this.clone()));
        this
    }

    fn complete(&self, status: IOReturn) {
        if let Some(result) = self.ivars().result.take() {
            let _ = result.send(status);
        }

        self.finish();
    }

    /// Release the delegate.
    fn finish(&self) {
        // Released by the surrounding pool, as we may be holding the last
        // reference to ourselves.
        if let Some(this) = self.ivars().this.take() {
            let _ = Retained::autorelease_ptr(this);
        }
    }
}
