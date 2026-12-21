use anyhow::Result;

use rfcomm::{Device, Session};


const PIXEL_BUDS_CLASS: u32 = 0x240404;
const PIXEL_BUDS2_CLASS: u32 = 0x244404;


pub async fn find_maestro_device(session: &Session) -> Result<Device> {
    for dev in session.paired_devices().await? {
        let info = dev.info().await?;

        let class = info.class.unwrap_or(0);
        if class != PIXEL_BUDS_CLASS && class != PIXEL_BUDS2_CLASS {
            continue;
        }

        if !info.services.contains(&maestro::UUID) {
            continue;
        }

        tracing::debug!(address=%dev.address(), "found compatible device");
        return Ok(dev);
    }

    tracing::debug!("no compatible device found");
    anyhow::bail!("no compatible device found")
}
