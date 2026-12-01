//! FT8 decoding, through the vendored ft8_lib (MIT, `ft8_lib/`).
//!
//! FT8 runs in 15 s slots aligned to UTC (:00, :15, :30, :45). A station
//! sends 79 8-FSK symbols of 160 ms (12.64 s), starting 0.5 s into a slot,
//! somewhere in a 3 kHz USB passband above the dial frequency. The decoder
//! takes a whole slot of audio at once: [`Decoder::decode`] here, fed by
//! [`monitor::Ft8Monitor`] in the scanner, which cuts a USB channel's
//! audio into slots by the sample clock.

pub mod monitor;

use std::ffi::{c_char, c_int};
use std::ptr::NonNull;

/// Slot length (s).
pub const SLOT_SECS: f64 = 15.0;
/// Where in a slot a transmission starts (s): WSJT-X's DT is measured
/// from here.
pub const TX_START_SECS: f32 = 0.5;
/// Symbols in a transmission.
pub const SYMBOLS: usize = 79;
/// Symbol length (s), and the tone spacing is its inverse (6.25 Hz).
pub const SYMBOL_SECS: f64 = 0.16;

mod ffi {
    use std::ffi::{c_char, c_int};

    #[repr(C)]
    pub struct Decoder {
        _private: [u8; 0],
    }

    pub const MAX_MESSAGE: usize = 36;
    pub const FIELDS: usize = 3;
    pub const FIELD_LEN: usize = 20;

    /// `ft8s_result` in `ft8_lib/shim.c`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Raw {
        pub text: [c_char; MAX_MESSAGE],
        pub field: [[c_char; FIELD_LEN]; FIELDS],
        pub field_type: [u8; FIELDS],
        pub msg_type: u8,
        pub unpacked: u8,
        pub freq_hz: f32,
        pub time_sec: f32,
        pub snr_db: f32,
        pub score: i32,
    }

    unsafe extern "C" {
        pub fn ft8s_new(sample_rate: c_int) -> *mut Decoder;
        pub fn ft8s_free(d: *mut Decoder);
        pub fn ft8s_decode(
            d: *mut Decoder,
            signal: *const f32,
            n: c_int,
            out: *mut Raw,
            max_out: c_int,
        ) -> c_int;
        pub fn ft8s_encode(text: *const c_char, tones: *mut u8) -> c_int;
    }
}

/// What kind of text a message field holds (ft8_lib's `ftx_field_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Unknown,
    None,
    /// RRR, RR73, 73, DE, QRZ, CQ
    Token,
    /// CQ with a modifier: "CQ DX", "CQ POTA", "CQ 290"
    TokenWithArg,
    Call,
    /// Locator, possibly after "R ".
    Grid,
    /// Signal report: "-11", "R+05".
    Rst,
}

impl Field {
    fn from_raw(v: u8) -> Self {
        match v {
            1 => Field::None,
            2 => Field::Token,
            3 => Field::TokenWithArg,
            4 => Field::Call,
            5 => Field::Grid,
            6 => Field::Rst,
            _ => Field::Unknown,
        }
    }
}

/// A decoded message, with the parts of a standard QSO message picked out.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Message {
    /// The message as WSJT-X shows it ("CQ K7ABC CN85", "K7ABC W7XYZ -12").
    pub text: String,
    /// Who it is addressed to: a callsign, or "CQ" (with its modifier,
    /// "CQ DX") or "QRZ". `None` for free text and telemetry.
    pub to: Option<String>,
    /// The sender's callsign.
    pub de: Option<String>,
    /// Maidenhead locator (4 characters), when the message carries one.
    pub grid: Option<String>,
    /// Report or sign-off: "-12", "R-08", "RRR", "RR73", "73".
    pub report: Option<String>,
}

impl Message {
    fn from_raw(r: &ffi::Raw) -> Self {
        let text = cstr(&r.text);
        let field = |i: usize| (Field::from_raw(r.field_type[i]), cstr(&r.field[i]));
        let mut m = Message {
            text,
            ..Default::default()
        };
        // Free text and telemetry have no fields worth picking out.
        if !matches!(r.msg_type, 6 | 8) || r.unpacked == 0 {
            return m;
        }
        let (t0, f0) = field(0);
        let (t1, f1) = field(1);
        let (t2, f2) = field(2);
        m.to = match t0 {
            Field::Call => call(&f0),
            Field::Token | Field::TokenWithArg if !f0.is_empty() => Some(f0),
            _ => None,
        };
        m.de = match t1 {
            Field::Call => call(&f1),
            _ => None,
        };
        match t2 {
            Field::Grid => {
                // "R FN42" is a grid with the roger flag.
                let g = f2.strip_prefix("R ").unwrap_or(&f2);
                if g.len() == 4 {
                    m.grid = Some(g.to_string());
                }
                if f2.starts_with("R ") {
                    m.report = Some("R".to_string());
                }
            }
            Field::Rst | Field::Token if !f2.is_empty() => m.report = Some(f2),
            _ => {}
        }
        m
    }
}

/// A callsign as the decoder printed it: hashed ones come in angle
/// brackets, and "<...>" is one it had not heard in full.
fn call(s: &str) -> Option<String> {
    let s = s.trim_start_matches('<').trim_end_matches('>');
    (!s.is_empty() && s != "...").then(|| s.to_string())
}

fn cstr(b: &[c_char]) -> String {
    // The shim always NUL-terminates; bound the read by the buffer anyway.
    let bytes: Vec<u8> = b
        .iter()
        .take_while(|&&c| c != 0)
        // c_char is i8 on some targets and u8 on others (arm64 Linux).
        .map(|&c| c.to_ne_bytes()[0])
        .collect();
    String::from_utf8_lossy(&bytes).trim().to_string()
}

/// One message decoded from a slot.
#[derive(Debug, Clone, PartialEq)]
pub struct Decode {
    /// Audio frequency of the lowest tone (Hz above the dial frequency).
    pub offset_hz: f32,
    /// Start time relative to the nominal 0.5 s into the slot (s), as
    /// WSJT-X's DT.
    pub dt: f32,
    /// Signal to noise ratio in 2500 Hz (dB), as WSJT-X reports it.
    pub snr_db: f32,
    pub message: Message,
}

/// An FT8 decoder for audio at one sample rate. It keeps the callsigns it
/// has heard (for messages that carry only a callsign's hash) from slot
/// to slot.
pub struct Decoder {
    ptr: NonNull<ffi::Decoder>,
    rate: u32,
}

// The C decoder is plain memory, used from one thread at a time.
unsafe impl Send for Decoder {}

impl Decoder {
    /// Most messages taken from one slot.
    const MAX_DECODES: usize = 100;

    /// `rate` must be a multiple of 25 Hz (a whole number of samples per
    /// symbol) and over 6.2 kHz (the passband reaches 3.1 kHz).
    pub fn new(rate: u32) -> Self {
        assert!(rate >= 6250 && rate % 25 == 0, "FT8 decoder rate {rate}");
        let ptr = unsafe { ffi::ft8s_new(rate as c_int) };
        Decoder {
            ptr: NonNull::new(ptr).expect("ft8s_new out of memory"),
            rate,
        }
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Decode one slot's audio, starting at the slot boundary (up to 15 s;
    /// anything longer is ignored). The level does not matter: the audio
    /// is scaled to a fixed RMS first.
    pub fn decode(&mut self, audio: &[f32]) -> Vec<Decode> {
        let n = audio.len().min((SLOT_SECS * self.rate as f64) as usize);
        let audio = &audio[..n];
        let rms =
            (audio.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / n.max(1) as f64).sqrt();
        if rms <= 0.0 || !rms.is_finite() {
            return Vec::new();
        }
        // Noise lands near -50 dB in the waterfall, well inside its
        // -120..+7 dB range, and the loudest station below full scale.
        let k = (0.05 / rms) as f32;
        let scaled: Vec<f32> = audio.iter().map(|&v| v * k).collect();
        let mut out = vec![
            ffi::Raw {
                text: [0; ffi::MAX_MESSAGE],
                field: [[0; ffi::FIELD_LEN]; ffi::FIELDS],
                field_type: [0; ffi::FIELDS],
                msg_type: 0,
                unpacked: 0,
                freq_hz: 0.0,
                time_sec: 0.0,
                snr_db: 0.0,
                score: 0,
            };
            Self::MAX_DECODES
        ];
        let got = unsafe {
            ffi::ft8s_decode(
                self.ptr.as_ptr(),
                scaled.as_ptr(),
                scaled.len() as c_int,
                out.as_mut_ptr(),
                out.len() as c_int,
            )
        };
        out.truncate(got.max(0) as usize);
        out.iter()
            .map(|r| Decode {
                offset_hz: r.freq_hz,
                // The decoder times a candidate by the end of its first
                // analysis window, one symbol after the symbol starts.
                dt: r.time_sec - SYMBOL_SECS as f32 - TX_START_SECS,
                snr_db: r.snr_db.round(),
                message: Message::from_raw(r),
            })
            .collect()
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { ffi::ft8s_free(self.ptr.as_ptr()) }
    }
}

/// The 79 tones (0..7) for a message, or `None` if it does not pack
/// (for tests and the synthesiser).
pub fn encode(text: &str) -> Option<[u8; SYMBOLS]> {
    let c = std::ffi::CString::new(text).ok()?;
    let mut tones = [0u8; SYMBOLS];
    let rc = unsafe { ffi::ft8s_encode(c.as_ptr(), tones.as_mut_ptr()) };
    (rc == 0).then_some(tones)
}

/// Continuous-phase 8-FSK audio for `tones`, lowest tone at `f0` Hz,
/// amplitude `amp`, at `rate`. (WSJT-X shapes the frequency steps with a
/// Gaussian filter; plain FSK decodes the same.)
pub fn modulate(tones: &[u8], f0: f64, amp: f32, rate: u32) -> Vec<f32> {
    let per = (SYMBOL_SECS * rate as f64).round() as usize;
    let mut phase = 0.0f64;
    let mut out = Vec::with_capacity(per * tones.len());
    for &t in tones {
        let step = (f0 + t as f64 / SYMBOL_SECS) / rate as f64;
        for _ in 0..per {
            out.push(amp * (2.0 * std::f64::consts::PI * phase).sin() as f32);
            phase = (phase + step).fract();
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A slot of `rate` audio with `msgs` (text, audio Hz, amplitude) sent
    /// 0.5 s in, plus white noise of RMS `noise`.
    pub fn slot_audio(msgs: &[(&str, f64, f32)], noise: f32, rate: u32, seed: u64) -> Vec<f32> {
        let n = (SLOT_SECS * rate as f64) as usize;
        let mut audio = vec![0.0f32; n];
        let start = (TX_START_SECS as f64 * rate as f64) as usize;
        for &(text, f0, amp) in msgs {
            let tones = encode(text).expect("message packs");
            for (i, v) in modulate(&tones, f0, amp, rate).into_iter().enumerate() {
                if start + i < n {
                    audio[start + i] += v;
                }
            }
        }
        let mut rng = gauss(seed);
        for v in &mut audio {
            *v += noise * rng();
        }
        audio
    }

    /// Deterministic unit Gaussian noise (xorshift + Box-Muller).
    pub fn gauss(seed: u64) -> impl FnMut() -> f32 {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        };
        move || {
            let (u, v) = (next(), next());
            ((-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()) as f32
        }
    }

    #[test]
    fn decodes_standard_messages() {
        let rate = 8000;
        let audio = slot_audio(
            &[
                ("CQ K7ABC CN85", 1000.0, 0.1),
                ("K7ABC W7XYZ -12", 1500.0, 0.1),
                ("W7XYZ K7ABC R-08", 2100.0, 0.1),
                ("K7ABC W7XYZ RR73", 600.0, 0.1),
            ],
            0.1,
            rate,
            1,
        );
        let mut d = Decoder::new(rate);
        let mut got = d.decode(&audio);
        got.sort_by(|a, b| a.offset_hz.total_cmp(&b.offset_hz));
        let texts: Vec<&str> = got.iter().map(|d| d.message.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "K7ABC W7XYZ RR73",
                "CQ K7ABC CN85",
                "K7ABC W7XYZ -12",
                "W7XYZ K7ABC R-08"
            ]
        );
        let cq = &got[1];
        assert!((cq.offset_hz - 1000.0).abs() < 3.5, "{cq:?}");
        assert!(cq.dt.abs() < 0.1, "{cq:?}");
        assert_eq!(cq.message.to.as_deref(), Some("CQ"));
        assert_eq!(cq.message.de.as_deref(), Some("K7ABC"));
        assert_eq!(cq.message.grid.as_deref(), Some("CN85"));
        assert_eq!(cq.message.report, None);
        let rpt = &got[3];
        assert_eq!(rpt.message.to.as_deref(), Some("W7XYZ"));
        assert_eq!(rpt.message.de.as_deref(), Some("K7ABC"));
        assert_eq!(rpt.message.report.as_deref(), Some("R-08"));
        assert_eq!(got[0].message.report.as_deref(), Some("RR73"));
    }

    #[test]
    fn snr_is_near_the_signals() {
        // White noise of RMS σ at 8 kHz has σ²/4000 per Hz, so σ²·2500/4000
        // in 2500 Hz; a sine of amplitude a has a²/2.
        let rate = 8000;
        let noise = 0.1f32;
        let mut d = Decoder::new(rate);
        for want in [-18.0f32, -10.0, 0.0] {
            let p_noise = (noise * noise) as f64 * 2500.0 / (rate as f64 / 2.0);
            let amp = (2.0 * p_noise * 10f64.powf(want as f64 / 10.0)).sqrt() as f32;
            let audio = slot_audio(&[("CQ K7ABC CN85", 1200.0, amp)], noise, rate, 7);
            let got = d.decode(&audio);
            assert_eq!(got.len(), 1, "{want} dB: {got:?}");
            assert!(
                (got[0].snr_db - want).abs() <= 2.0,
                "{want} dB read as {}",
                got[0].snr_db
            );
        }
    }

    #[test]
    fn nothing_in_noise() {
        let rate = 8000;
        let audio = slot_audio(&[], 0.1, rate, 3);
        assert!(Decoder::new(rate).decode(&audio).is_empty());
        assert!(Decoder::new(rate).decode(&vec![0.0; 1000]).is_empty());
    }
}
