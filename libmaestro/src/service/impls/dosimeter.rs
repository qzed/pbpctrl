use crate::protocol::types::{
    DosimeterSummary, DosimeterLiveDbMsg,
};
use crate::pwrpc::client::{ClientHandle, ServerStreamRpc, StreamResponse, UnaryRpc};
use crate::pwrpc::Error;


impl DosimeterLiveDbMsg {
    /// The current volume in dB, or `None` if there is no sound being played.
    pub fn volume_db(&self) -> Option<f32> {
        // The buds do not necessarily report exactly zero if there is none.
        (self.intensity >= 1.0).then(|| self.intensity.log10() * 10.0)
    }
}

/// Note: Each bud tracks its own exposure. To get the full picture, query both
/// buds separately via their respective channels.
impl DosimeterSummary {
    /// Recommended maximum exposure per week, as used by the official app. In
    /// intensity (relative to 0 dB) times minutes.
    ///
    /// This is the WHO recommended limit for adults (1.6 Pa²h, or 80 dB for 40
    /// hours) plus about 1.5 dB. We assume that the latter is a correction
    /// factor for the values measured by the buds.
    pub const WEEKLY_EXPOSURE_LIMIT: f32 = 3.3903457e11;

    /// Recommended maximum exposure per day, as used by the official app. In
    /// intensity (relative to 0 dB) times minutes. This is one seventh of the
    /// weekly limit.
    pub const DAILY_EXPOSURE_LIMIT: f32 = 4.843351e10;

    /// Factor for converting exposure from intensity (relative to 0 dB) times
    /// minutes to Pa²h, assuming the standard reference of 20 µPa for 0 dB.
    pub const EXPOSURE_TO_PA2H: f32 = 20e-6 * 20e-6 / 60.0;

    /// Accumulated exposure for the current day, in intensity (relative to
    /// 0 dB) times minutes.
    pub fn daily_exposure(&self) -> f32 {
        self.current_exposure
    }

    /// Accumulated exposure for the last seven days (including the current
    /// one), in intensity (relative to 0 dB) times minutes.
    pub fn weekly_exposure(&self) -> f32 {
        // Entries may have gaps and can be older than one week.
        self.entries.iter()
            .filter(|e| self.current_day.checked_sub(e.day).is_some_and(|age| age < 7))
            .map(|e| e.exposure)
            .sum()
    }
}


#[derive(Debug, Clone)]
pub struct DosimeterService {
    client: ClientHandle,
    channel_id: u32,

    rpc_fetch_daily_summaries: UnaryRpc<(), DosimeterSummary>,
    rpc_sub_live_db: ServerStreamRpc<(), DosimeterLiveDbMsg>,
}

impl DosimeterService {
    pub fn new(client: ClientHandle, channel_id: u32) -> Self {
        Self {
            client,
            channel_id,

            rpc_fetch_daily_summaries: UnaryRpc::new("maestro_pw.Dosimeter/FetchDailySummaries"),
            rpc_sub_live_db: ServerStreamRpc::new("maestro_pw.Dosimeter/SubscribeToLiveDb"),
        }
    }

    pub async fn fetch_daily_summaries(&mut self) -> Result<DosimeterSummary, Error> {
        self.rpc_fetch_daily_summaries.call(&mut self.client, self.channel_id, ())?
            .result().await
    }

    pub fn subscribe_to_live_db(&mut self) -> Result<StreamResponse<DosimeterLiveDbMsg>, Error> {
        self.rpc_sub_live_db.call(&mut self.client, self.channel_id, ())
    }
}


#[cfg(test)]
mod test {
    use crate::protocol::types::DosimeterSummaryEntry;

    use super::*;

    #[test]
    fn test_volume_db() {
        assert_eq!(DosimeterLiveDbMsg { intensity: 0.0 }.volume_db(), None);
        assert_eq!(DosimeterLiveDbMsg { intensity: 1.5614533e-17 }.volume_db(), None);
        assert_eq!(DosimeterLiveDbMsg { intensity: 1.0 }.volume_db(), Some(0.0));
        assert_eq!(DosimeterLiveDbMsg { intensity: 1e8 }.volume_db(), Some(80.0));
    }

    #[test]
    fn test_exposure() {
        let entry = |day, fraction| DosimeterSummaryEntry {
            day,
            exposure: fraction * DosimeterSummary::WEEKLY_EXPOSURE_LIMIT,
        };

        let summary = DosimeterSummary {
            current_day: 316,
            entries: vec![
                entry(316, 0.125),
                entry(162, 1.0),    // too old
                entry(309, 1.0),    // too old, by one day
                entry(310, 0.25),
                entry(317, 1.0),    // invalid, in the future
            ],
            current_exposure: 0.5 * DosimeterSummary::DAILY_EXPOSURE_LIMIT,
            ..Default::default()
        };

        let daily = summary.daily_exposure() / DosimeterSummary::DAILY_EXPOSURE_LIMIT;
        let weekly = summary.weekly_exposure() / DosimeterSummary::WEEKLY_EXPOSURE_LIMIT;

        assert!((daily - 0.5).abs() < 1e-6);
        assert!((weekly - 0.375).abs() < 1e-6);
    }

    #[test]
    fn test_exposure_to_pa2h() {
        // 80 dB for 40 hours
        let exposure = 1e8 * 40.0 * 60.0;
        assert!((exposure * DosimeterSummary::EXPOSURE_TO_PA2H - 1.6).abs() < 1e-6);
    }
}
