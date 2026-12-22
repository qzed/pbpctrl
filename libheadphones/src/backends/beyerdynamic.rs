//! Backend for beyerdynamic headphones.

use std::any::Any;

use futures::future::BoxFuture;
use futures::FutureExt;

use beyerdynamic::Transport;

use crate::{Backend, Connection, Device, Driver, Error};


/// Backend for beyerdynamic headphones, such as the AMIRON 300 and AVENTHO
/// 300, see the `beyerdynamic` crate.
#[derive(Debug, Clone, Copy, Default)]
pub struct Beyerdynamic;

impl Backend for Beyerdynamic {
    fn id(&self) -> &'static str {
        "beyerdynamic"
    }

    fn name(&self) -> &'static str {
        "beyerdynamic"
    }

    fn probe(&self, info: &rfcomm::DeviceInfo) -> bool {
        beyerdynamic::is_compatible(info)
    }

    fn connect<'a>(
        &'a self,
        device: &'a rfcomm::Device,
        info: &'a rfcomm::DeviceInfo,
    ) -> BoxFuture<'a, Result<Connection, Error>> {
        async move {
            let transport = Transport::detect(info).ok_or(Error::Unsupported)?;

            let stream = device.connect(transport.uuid()).await?;
            let (mut client, service) = beyerdynamic::connect(stream, transport);

            let driver: Driver = Box::pin(async move {
                client.run().await.map_err(Error::backend)
            });

            let device: Box<dyn Device> = Box::new(Headphones { service });
            Ok((device, driver))
        }.boxed()
    }
}

struct Headphones {
    service: beyerdynamic::Service,
}

impl Device for Headphones {
    fn backend(&self) -> &'static str {
        Beyerdynamic.id()
    }

    fn vendor(&self) -> &dyn Any {
        &self.service
    }
}
