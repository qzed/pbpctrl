//! Parametric EQ (PEQ): configuration and coefficient calculation.
//!
//! Airoha devices store the PEQ in NVKeys: The UI data (filter parameters as
//! shown by apps), extended UI data (sample rates and master gain), and the
//! filter coefficients for each sample rate, which are calculated by the
//! client. While adjusting the EQ, apps send UI data and coefficients via
//! "realtime" commands instead, which are applied right away but not stored.
//!
//! The coefficient calculation reproduces the one of Airoha's
//! `libnative-peq.so` as used by the beyerdynamic app (version 3.1),
//! verified against the coefficients stored on an AMIRON 300 (exact up to
//! single least-significant bits). Filters are standard second-order
//! sections following Robert Bristow-Johnson's Audio EQ Cookbook, with
//! headroom and a master gain that compensates for the maximum of the
//! response. The approach to headroom and scaling follows the description of
//! the library in PairFree's notes (<https://github.com/omegadestroyer/PairFree>).
//! Only the path for curves with at least one gain of 0 dB or more has been
//! verified.

use std::f64::consts::PI;
use std::fmt;

use bytes::{Buf, BufMut};


/// NVKey holding the UI data of the first PEQ set (185 bytes).
pub const NVKEY_UI_DATA: u16 = 0xef00;

/// NVKey holding the extended UI data of the first PEQ set (18 bytes).
pub const NVKEY_UI_EXT: u16 = 0xef10;

/// NVKey holding the rescale value of the first PEQ set.
pub const NVKEY_RESCALE: u16 = 0xef20;

/// NVKey holding the coefficients of the first PEQ set, on AB158x chips (as
/// in the AMIRON 300). Other chips use other IDs.
pub const NVKEY_COEFFICIENTS: u16 = 0xe42c;

/// RACE command for applying UI data without storing it. Not answered.
pub const CMD_REALTIME_UI: u16 = 0x0e2b;

/// RACE command for applying coefficients without storing them. Answered
/// with a status byte.
pub const CMD_REALTIME_COEFFICIENTS: u16 = 0x0e03;

/// Audio path for [`CMD_REALTIME_COEFFICIENTS`]: A2DP.
pub const PATH_A2DP: u8 = 0;

/// Number of bands in the UI data.
pub const UI_BANDS: usize = 10;

const UI_HEADER_LEN: usize = 5;
const UI_BAND_LEN: usize = 18;
const UI_DATA_LEN: usize = UI_HEADER_LEN + UI_BANDS * UI_BAND_LEN;
const UI_EXT_LEN: usize = 18;


/// Error returned when data cannot be decoded or a configuration is not
/// supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The data has an unexpected format.
    InvalidData,

    /// The filter type is not supported by the coefficient calculation.
    UnsupportedFilter(FilterType),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidData => write!(f, "invalid PEQ data"),
            Self::UnsupportedFilter(t) => write!(f, "unsupported filter type {t:?}"),
        }
    }
}

impl std::error::Error for Error {}


/// Filter type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterType {
    Peaking,
    LowShelf,
    HighShelf,

    /// Other types, e.g. high- and low-pass filters (0 and 1).
    Unknown(u8),
}

impl FilterType {
    pub fn from_byte(b: u8) -> Self {
        match b {
            2 => Self::Peaking,
            3 => Self::LowShelf,
            4 => Self::HighShelf,
            b => Self::Unknown(b),
        }
    }

    pub fn to_byte(self) -> u8 {
        match self {
            Self::Peaking => 2,
            Self::LowShelf => 3,
            Self::HighShelf => 4,
            Self::Unknown(b) => b,
        }
    }
}


/// Sample rate for which coefficients are calculated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleRate {
    R44_1,
    R48,
    R88_2,
    R96,
}

impl SampleRate {
    pub const ALL: [SampleRate; 4] = [Self::R44_1, Self::R48, Self::R88_2, Self::R96];

    /// ID used in coefficient tables, and bit in the rate mask of the
    /// extended UI data.
    pub fn id(self) -> u16 {
        match self {
            Self::R44_1 => 1,
            Self::R48 => 2,
            Self::R88_2 => 5,
            Self::R96 => 6,
        }
    }

    pub fn hz(self) -> u32 {
        match self {
            Self::R44_1 => 44100,
            Self::R48 => 48000,
            Self::R88_2 => 88200,
            Self::R96 => 96000,
        }
    }
}


/// Band of the UI data. Values are in hundredths (Hz, dB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiBand {
    pub enabled: bool,
    pub filter: FilterType,
    pub frequency: i32,
    pub gain: i32,
    pub bandwidth: i32,
    pub q: i32,
}

impl UiBand {
    /// Parameters for the coefficient calculation.
    pub fn filter(&self) -> Filter {
        Filter {
            filter: self.filter,
            frequency: self.frequency as f64 / 100.0,
            gain: self.gain as f64 / 100.0,
            q: self.q as f64 / 100.0,
        }
    }
}


/// UI data, as stored in [`NVKEY_UI_DATA`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiData {
    /// Set by apps if any gain is 0 dB or above.
    pub auto_rescale: bool,

    /// Rescale value, unused (zero).
    pub reserved: [u8; 4],

    pub bands: [UiBand; UI_BANDS],
}

impl UiData {
    pub fn decode(data: &[u8]) -> Result<Self, Error> {
        if data.len() != UI_DATA_LEN {
            return Err(Error::InvalidData);
        }

        let mut buf = data;
        let auto_rescale = buf.get_u8() != 0;
        let mut reserved = [0; 4];
        buf.copy_to_slice(&mut reserved);

        let bands = std::array::from_fn(|_| UiBand {
            enabled: buf.get_u8() != 0,
            filter: FilterType::from_byte(buf.get_u8()),
            frequency: buf.get_i32_le(),
            gain: buf.get_i32_le(),
            bandwidth: buf.get_i32_le(),
            q: buf.get_i32_le(),
        });

        Ok(Self { auto_rescale, reserved, bands })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(UI_DATA_LEN);
        buf.put_u8(self.auto_rescale as u8);
        buf.put_slice(&self.reserved);

        for band in &self.bands {
            buf.put_u8(band.enabled as u8);
            buf.put_u8(band.filter.to_byte());
            buf.put_i32_le(band.frequency);
            buf.put_i32_le(band.gain);
            buf.put_i32_le(band.bandwidth);
            buf.put_i32_le(band.q);
        }

        buf
    }

    /// The enabled bands.
    pub fn enabled(&self) -> impl Iterator<Item = &UiBand> {
        self.bands.iter().filter(|b| b.enabled)
    }

    /// Change the gains of the enabled bands, in dB, and update the rescale
    /// flag like the beyerdynamic app does. Returns `false` if the number of
    /// gains does not match the number of enabled bands.
    pub fn set_gains(&mut self, gains: &[f64]) -> bool {
        if gains.len() != self.enabled().count() {
            return false;
        }

        let bands = self.bands.iter_mut().filter(|b| b.enabled);
        for (band, gain) in bands.zip(gains) {
            band.gain = (gain * 100.0).round() as i32;
        }

        self.auto_rescale = gains.iter().any(|g| *g >= 0.0);
        true
    }
}


/// Extended UI data, as stored in [`NVKEY_UI_EXT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiExt {
    pub category: u32,
    pub index: u32,

    /// Sample rates, see [`SampleRate::id`].
    pub rates: u32,

    pub band_count: u16,

    /// Master gain in hundredths of a dB.
    pub master_gain: i32,
}

impl UiExt {
    pub fn decode(data: &[u8]) -> Result<Self, Error> {
        if data.len() != UI_EXT_LEN {
            return Err(Error::InvalidData);
        }

        let mut buf = data;
        Ok(Self {
            category: buf.get_u32_le(),
            index: buf.get_u32_le(),
            rates: buf.get_u32_le(),
            band_count: buf.get_u16_le(),
            master_gain: buf.get_i32_le(),
        })
    }

    pub fn sample_rates(&self) -> Vec<SampleRate> {
        SampleRate::ALL.into_iter()
            .filter(|r| self.rates & (1 << r.id()) != 0)
            .collect()
    }
}


/// Parameters of a filter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Filter {
    pub filter: FilterType,

    /// Frequency in Hz.
    pub frequency: f64,

    /// Gain in dB.
    pub gain: f64,

    pub q: f64,
}

/// Normalized second-order section: `b0, b1, b2, a1, a2` (with `a0 = 1`).
type Section = [f64; 5];

impl Filter {
    /// Coefficients according to the Audio EQ Cookbook.
    fn section(&self, fs: f64) -> Result<Section, Error> {
        let a = 10f64.powf(self.gain / 40.0);
        let w = 2.0 * PI * self.frequency / fs;
        let (s, c) = (w.sin(), w.cos());
        let alpha = s / (2.0 * self.q);
        let sq = 2.0 * a.sqrt() * alpha;

        let (b, a) = match self.filter {
            FilterType::Peaking => (
                [1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a],
                [1.0 + alpha / a, -2.0 * c, 1.0 - alpha / a],
            ),
            FilterType::LowShelf => (
                [
                    a * ((a + 1.0) - (a - 1.0) * c + sq),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * c),
                    a * ((a + 1.0) - (a - 1.0) * c - sq),
                ],
                [
                    (a + 1.0) + (a - 1.0) * c + sq,
                    -2.0 * ((a - 1.0) + (a + 1.0) * c),
                    (a + 1.0) + (a - 1.0) * c - sq,
                ],
            ),
            FilterType::HighShelf => (
                [
                    a * ((a + 1.0) + (a - 1.0) * c + sq),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
                    a * ((a + 1.0) + (a - 1.0) * c - sq),
                ],
                [
                    (a + 1.0) - (a - 1.0) * c + sq,
                    2.0 * ((a - 1.0) - (a + 1.0) * c),
                    (a + 1.0) - (a - 1.0) * c - sq,
                ],
            ),
            t @ FilterType::Unknown(_) => return Err(Error::UnsupportedFilter(t)),
        };

        Ok([b[0] / a[0], b[1] / a[0], b[2] / a[0], a[1] / a[0], a[2] / a[0]])
    }
}


/// Fixed-point coefficients for one sample rate.
#[derive(Debug, Clone, PartialEq)]
pub struct Coefficients {
    pub rate: SampleRate,

    /// Sections as 24-bit values: `b0, b1 / 2, b2, a1 / 2, a2`, scaled.
    pub stages: Vec<[i32; 5]>,

    /// Master gain as 24-bit value (in 2^-18).
    pub master: i32,

    /// Maximum magnitude of the unscaled response.
    pub peak: f64,
}

/// Quantize to a signed 24-bit value with `n` fractional bits.
fn quantize(x: f64, n: i32) -> i32 {
    let v = (x * 2f64.powi(n) + 0.5).floor();
    v.clamp(-(1 << 23) as f64, ((1 << 23) - 1) as f64) as i32
}

impl Coefficients {
    /// Calculate the coefficients for the given filters.
    pub fn generate(filters: &[Filter], rate: SampleRate) -> Result<Self, Error> {
        let fs = rate.hz();

        // Sections in order of descending gain, equal gains in original order.
        let mut order: Vec<usize> = (0..filters.len()).collect();
        order.sort_by(|&a, &b| filters[b].gain.total_cmp(&filters[a].gain));

        let sections = order.iter()
            .map(|&i| filters[i].section(fs as f64))
            .collect::<Result<Vec<_>, _>>()?;

        // Maximum magnitude of the response of each prefix of sections, over
        // integer frequencies.
        let points = (fs / 2) as usize;
        let mut re = vec![1.0f64; points];
        let mut im = vec![0.0f64; points];
        let mut prefix_peak = Vec::with_capacity(sections.len());

        for s in &sections {
            let mut peak = 0.0f64;

            for k in 0..points {
                let w = -2.0 * PI * k as f64 / fs as f64;
                let (z1r, z1i) = (w.cos(), w.sin());
                let (z2r, z2i) = ((2.0 * w).cos(), (2.0 * w).sin());

                let (nr, ni) = (s[0] + s[1] * z1r + s[2] * z2r, s[1] * z1i + s[2] * z2i);
                let (dr, di) = (1.0 + s[3] * z1r + s[4] * z2r, s[3] * z1i + s[4] * z2i);

                // h *= n / d
                let d = dr * dr + di * di;
                let (qr, qi) = ((nr * dr + ni * di) / d, (ni * dr - nr * di) / d);
                let (hr, hi) = (re[k] * qr - im[k] * qi, re[k] * qi + im[k] * qr);
                re[k] = hr;
                im[k] = hi;

                peak = peak.max((hr * hr + hi * hi).sqrt());
            }

            prefix_peak.push(peak);
        }

        let peak = prefix_peak.last().copied().unwrap_or(1.0);
        let headroom = 1.19 * (peak / 4.0).max(1.0);

        let mut stages = Vec::with_capacity(sections.len());
        let mut product = 1.0;
        let mut previous = 1.0;

        for (j, s) in sections.iter().enumerate() {
            let scale = |m: f64| if j == 0 { m * headroom } else { m };

            let mut m = s[0].abs().max(s[1].abs() / 2.0).max(s[2].abs());
            if prefix_peak[j] * previous / scale(m) > 4.0 {
                m = m.max(1.0);
            }

            let f = scale(m);
            product *= f;
            previous /= f;

            stages.push([
                quantize(s[0] / f, 23),
                quantize(s[1] / f, 22),
                quantize(s[2] / f, 23),
                quantize(s[3], 22),
                quantize(s[4], 23),
            ]);
        }

        let master = quantize(product * (1.0 / peak).min(1.0), 18);

        Ok(Self { rate, stages, master, peak })
    }

    /// Encode as 16-bit words: the number of stages, then each 24-bit value
    /// as 32-bit value, upper half first.
    pub fn words(&self) -> Vec<u16> {
        let values = self.stages.iter().flatten().chain(std::iter::once(&self.master));

        let mut words = vec![self.stages.len() as u16];
        for v in values {
            let w = (*v as u32) << 8;
            words.push((w >> 16) as u16);
            words.push(w as u16);
        }

        words
    }

    /// Decode from 16-bit words, see [`Coefficients::words`]. The peak is
    /// not stored and set to zero.
    pub fn from_words(rate: SampleRate, words: &[u16]) -> Result<Self, Error> {
        let (&n, rest) = words.split_first().ok_or(Error::InvalidData)?;
        if rest.len() != 10 * n as usize + 2 {
            return Err(Error::InvalidData);
        }

        let values: Vec<i32> = rest.as_chunks::<2>().0.iter()
            .map(|&[hi, lo]| ((((hi as u32) << 16) | lo as u32) as i32) >> 8)
            .collect();

        let stages = values[..values.len() - 1].as_chunks::<5>().0.to_vec();

        Ok(Self { rate, stages, master: values[values.len() - 1], peak: 0.0 })
    }

    /// Rescale value sent with realtime UI data: the maximum of the final
    /// response in dB, which is at most 0 dB due to the master gain.
    pub fn rescale(&self) -> f64 {
        (20.0 * self.peak.log10()).min(0.0)
    }
}


/// Encode a coefficient table, as stored in [`NVKEY_COEFFICIENTS`] and sent
/// with [`CMD_REALTIME_COEFFICIENTS`].
pub fn encode_table(sets: &[Coefficients]) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.put_u16_le(sets.len() as u16);
    buf.put_u16_le(0);

    for set in sets {
        let words = set.words();
        buf.put_u16_le(set.rate.id());
        buf.put_u16_le(words.len() as u16);
        for w in words {
            buf.put_u16_le(w);
        }
    }

    buf
}

/// Decode a coefficient table, see [`encode_table`].
pub fn decode_table(data: &[u8]) -> Result<Vec<Coefficients>, Error> {
    let mut buf = data;
    if buf.remaining() < 4 {
        return Err(Error::InvalidData);
    }

    let n = buf.get_u16_le();
    buf.get_u16_le();

    let mut sets = Vec::with_capacity(n as usize);
    for _ in 0..n {
        if buf.remaining() < 4 {
            return Err(Error::InvalidData);
        }

        let id = buf.get_u16_le();
        let count = buf.get_u16_le() as usize;
        let rate = SampleRate::ALL.into_iter().find(|r| r.id() == id).ok_or(Error::InvalidData)?;

        if buf.remaining() < 2 * count {
            return Err(Error::InvalidData);
        }

        let words: Vec<u16> = (0..count).map(|_| buf.get_u16_le()).collect();
        sets.push(Coefficients::from_words(rate, &words)?);
    }

    if buf.has_remaining() {
        return Err(Error::InvalidData);
    }

    Ok(sets)
}

/// Payload of [`CMD_REALTIME_UI`].
pub fn realtime_ui_payload(ui: &UiData, rescale: f64) -> Vec<u8> {
    let rescale = (rescale * 100.0) as i32;

    let mut buf = ui.encode();
    buf.put_i32_le(rescale);
    buf.put_i32_le(rescale);
    buf
}

/// Payload of [`CMD_REALTIME_COEFFICIENTS`].
pub fn realtime_coefficients_payload(path: u8, sets: &[Coefficients]) -> Vec<u8> {
    let mut buf = vec![path];
    buf.extend(encode_table(sets));
    buf
}


#[cfg(test)]
mod test {
    use super::*;

    fn hex(chunks: &[&str]) -> Vec<u8> {
        let s: String = chunks.concat();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    // As read from an AMIRON 300 (firmware 3.2.1), with a custom curve set
    // in the beyerdynamic app.

    fn ui_data() -> Vec<u8> {
        hex(&[
            "01000000000103983a00002c010000b4530000460000000102a8610000a2feff",
            "ff828b0000460000000102a0860100a2feffff092e0200460000000102801a06",
            "0070feffff24b8080046000000010400350c00fa000000497011004600000000",
            "0200000000000000000000000000000000000200000000000000000000000000",
            "0000000002000000000000000000000000000000000002000000000000000000",
            "00000000000000000200000000000000000000000000000000",
        ])
    }

    fn ui_ext() -> Vec<u8> {
        hex(&["650000006500000066000000050000000000"])
    }

    fn coefficients() -> Vec<u8> {
        hex(&[
            "04000000010035000500906b0022399600ed0a6800b7ca8100ae777c000fff7f",
            "00ffa3da000e341d00df9ee400e38a19004cff7f00ffaf8200e5c87a00eff083",
            "00f34678006bff7f00ffff8a0095666c0009478f00febe6300c6ff7f00ff7dad",
            "002fff4300c16fb700bd5e2c0098640300e2060035000500906b002242950057",
            "ee690051d28000bf5d7e0026ff7f00ff5dab00fab53f007870b100cd87390004",
            "ff7f00ff3a810075937d00c6d2810029647c0055ff7f00fff984000395760023",
            "2d8700a529720073ff7f00ff3194005a385f0073b49b0046aa4f00f0e203003a",
            "050035000500906b0022549500f3c96900ace5800062387e005dff7f00ff0caf",
            "0080e43b00ad8ab500e9ab3500b9ff7f00ff568100665d7d007efb81002a137c",
            "00e8ff7f00ff6b850069c87500c5cc8700c1027100fbff7f00ff0f96000cc95c",
            "001bf29d009a584c0048d7030000020035000500906b0022149600ba526800d7",
            "a581006dbf7c00a5ff7f00ffb7d300be702000f356dd0029191c0089ff7f00ff",
            "7782008c337b00569f8300c5e2780093ff7f00ff158a002ede6d009b168e000f",
            "cb650029ff7f00ffa5a900756c4700e187b300d799300035740300df",
        ])
    }

    #[test]
    fn test_ui_data() {
        let data = ui_data();
        let ui = UiData::decode(&data).unwrap();

        assert!(ui.auto_rescale);
        assert_eq!(ui.enabled().count(), 5);
        assert_eq!(ui.encode(), data);

        let filters: Vec<Filter> = ui.enabled().map(UiBand::filter).collect();
        assert_eq!(filters[0], Filter { filter: FilterType::LowShelf, frequency: 150.0, gain: 3.0, q: 0.7 });
        assert_eq!(filters[4], Filter { filter: FilterType::HighShelf, frequency: 8000.0, gain: 2.5, q: 0.7 });

        let mut changed = ui.clone();
        assert!(changed.set_gains(&[-1.0, -2.0, -3.0, -4.0, -5.5]));
        assert!(!changed.auto_rescale);
        assert_eq!(changed.bands[4].gain, -550);
        assert_eq!(changed.bands[4].bandwidth, ui.bands[4].bandwidth);
        assert!(!changed.set_gains(&[0.0]));

        assert_eq!(UiData::decode(&data[1..]), Err(Error::InvalidData));
    }

    #[test]
    fn test_ui_ext() {
        let ext = UiExt::decode(&ui_ext()).unwrap();

        assert_eq!(ext.band_count, 5);
        assert_eq!(ext.master_gain, 0);
        assert_eq!(ext.sample_rates(), SampleRate::ALL);
    }

    #[test]
    fn test_table() {
        let data = coefficients();
        let sets = decode_table(&data).unwrap();

        let rates: Vec<SampleRate> = sets.iter().map(|s| s.rate).collect();
        assert_eq!(rates, [SampleRate::R44_1, SampleRate::R96, SampleRate::R88_2, SampleRate::R48]);
        assert_eq!(sets[0].stages.len(), 5);
        assert_eq!(encode_table(&sets), data);
    }

    #[test]
    fn test_generate() {
        let ui = UiData::decode(&ui_data()).unwrap();
        let filters: Vec<Filter> = ui.enabled().map(UiBand::filter).collect();

        let stored = decode_table(&coefficients()).unwrap();

        let mut mismatches = 0;
        for set in &stored {
            let generated = Coefficients::generate(&filters, set.rate).unwrap();

            assert_eq!(generated.stages.len(), set.stages.len());
            assert_eq!(generated.master, set.master);
            assert!((20.0 * generated.peak.log10() - 3.0).abs() < 1e-6);
            assert_eq!(generated.rescale(), 0.0);

            for (a, b) in generated.stages.iter().flatten().zip(set.stages.iter().flatten()) {
                assert!((a - b).abs() <= 1, "{a} vs {b}");
                mismatches += (a != b) as usize;
            }
        }

        // Two values differ in the least-significant bit due to rounding.
        assert!(mismatches <= 2, "{mismatches} mismatches");
    }

    #[test]
    fn test_unsupported() {
        let filter = Filter { filter: FilterType::Unknown(0), frequency: 100.0, gain: 0.0, q: 0.7 };
        let result = Coefficients::generate(&[filter], SampleRate::R48);
        assert_eq!(result, Err(Error::UnsupportedFilter(FilterType::Unknown(0))));
    }
}
