//! Replacement for the sound module if built without sound support.

use std::fmt;


/// Error when playing the sound.
#[derive(Debug)]
pub struct SoundError;

impl fmt::Display for SoundError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "built without sound support")
    }
}

impl std::error::Error for SoundError {}


/// Test sound. Cannot be constructed, as there is no sound support.
pub enum TestSound {}

impl TestSound {
    pub fn play() -> Result<Self, SoundError> {
        Err(SoundError)
    }

    pub async fn stop(self) {
        match self {}
    }
}
