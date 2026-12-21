//! Replacement for the sound module if built without sound support.

use anyhow::Result;


/// Test sound. Cannot be constructed, as there is no sound support.
pub enum TestSound {}

impl TestSound {
    pub fn play() -> Result<Self> {
        anyhow::bail!("built without sound support")
    }

    pub async fn stop(self) {
        match self {}
    }
}
