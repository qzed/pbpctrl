//! Backend for Google Pixel Buds.

use std::any::Any;

use futures::future::BoxFuture;
use futures::FutureExt;

use crate::{Backend, Connection, Device, Driver, Error};


/// Backend for Google Pixel Buds, see the `googlepixel` crate.
#[derive(Debug, Clone, Copy, Default)]
pub struct GooglePixel;

impl Backend for GooglePixel {
    fn id(&self) -> &'static str {
        "googlepixel"
    }

    fn name(&self) -> &'static str {
        "Google Pixel Buds"
    }

    fn probe(&self, info: &rfcomm::DeviceInfo) -> bool {
        googlepixel::is_compatible(info)
    }

    fn connect<'a>(
        &'a self,
        device: &'a rfcomm::Device,
        _info: &'a rfcomm::DeviceInfo,
    ) -> BoxFuture<'a, Result<Connection, Error>> {
        async move {
            let stream = device.connect(googlepixel::UUID).await?;
            let (mut client, service) = googlepixel::connect(stream).await
                .map_err(Error::backend)?;

            let driver: Driver = Box::pin(async move {
                client.run().await.map_err(Error::backend)
            });

            let device: Box<dyn Device> = Box::new(PixelBuds { service });
            Ok((device, driver))
        }.boxed()
    }
}

struct PixelBuds {
    service: googlepixel::Service,
}

impl Device for PixelBuds {
    fn backend(&self) -> &'static str {
        GooglePixel.id()
    }

    fn vendor(&self) -> &dyn Any {
        &self.service
    }
}
