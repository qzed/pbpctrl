use anyhow::Result;

use rfcomm::{Device, Session};


pub async fn find_maestro_device(session: &Session) -> Result<Device> {
    for dev in session.paired_devices().await? {
        let info = dev.info().await?;

        if !googlepixel::is_compatible(info.class, &info.services) {
            continue;
        }

        tracing::debug!(address=%dev.address(), "found compatible device");
        return Ok(dev);
    }

    tracing::debug!("no compatible device found");
    anyhow::bail!("no compatible device found")
}
