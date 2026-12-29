//! `scanner`: the sdr-scanner command line.
//!
//! Phase 0 subcommands are diagnostics used by tests and CI:
//! - `scanner info <recording>`: SigMF metadata and signal level
//! - `scanner peaks <recording>`: averaged spectrum peaks, in RF frequency
//! - `scanner config check <file> [--profile NAME]`: validate band profiles
//! - `scanner config import|export <file> <recordings>`: load a file into the
//!   scanner's channel list, or write the list as one
//! - `scanner config retag <file> <recordings>`: rename recordings to the
//!   current channel names (on shared repeater outputs, by their tone)
//!
//! Phase 1:
//! - `scanner run <recording> --config FILE`: scan a recording and write one
//!   WAV per transmission plus the SQLite index
//! - `scanner dtmf <wav or recordings folder>...`: decode DTMF digits, and
//!   tag a folder's index rows with them
//! - `scanner cw <wav or recordings folder>...`: decode CW (Morse) such as
//!   repeater IDs, and tag a folder's index rows with the text
//! - `scanner stats`: the busiest frequencies and counts of the last hours
//! - `scanner ft8 <wav>...`: decode FT8 from 15 s slots of USB audio
//! - `scanner ambe <file.amb>...`: turn a digital call's raw voice frames into
//!   WAV (needs the `mbelib` build)

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use num_complex::Complex32;
use scanner_core::channels::{Entry, ImportMode, Lists};
use scanner_core::config::{ConfigFile, SlotOrigin};
use scanner_core::psd::{Welch, find_peaks, noise_floor_db};
use scanner_core::units::Hz;
use scanner_sources::{FileSource, Source};
use scanner_store::tags::{self, AudioTag, Tagger};
use std::path::{Path, PathBuf};

mod admin;
mod dmr_ids;
mod kiss;
mod nets;
mod node;
mod outputs;
#[cfg_attr(not(feature = "sdrplay"), allow(dead_code))]
mod pulse;
mod serve;
mod stats;
mod version;

#[derive(Parser)]
#[command(name = "scanner", version = version::VERSION, about = "Multi-channel NBFM scanner")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show a recording's metadata and overall level.
    Info { recording: PathBuf },
    /// List spectral peaks in a recording (averaged over the whole file).
    Peaks {
        recording: PathBuf,
        /// FFT size (power of two).
        #[arg(long, default_value_t = 8192)]
        fft: usize,
        /// Report peaks this many dB above the noise floor.
        #[arg(long, default_value_t = 10.0)]
        threshold: f32,
        /// Merge regions closer than this many Hz.
        #[arg(long, default_value_t = 10e3)]
        merge: f64,
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Scan a recording: detect transmissions and write one WAV per
    /// transmission, plus `index.sqlite`, under `--out`.
    Run(RunArgs),
    /// List the SDRplay and Airspy radios this build can see.
    Devices,
    /// Manage admin accounts, API tokens and sessions for the web API.
    Admin(admin::AdminArgs),
    /// Print what's new in a release, as on the web UI's What's new page, in
    /// Markdown for its GitHub release.
    News {
        /// Which release, such as 1.2.0. Default: what this build has that no
        /// release has, or else its own release.
        release: Option<String>,
    },
    /// Run continuously from a source, recording until Ctrl-C.
    Serve(Box<ServeArgs>),
    /// Import and look up the DMR id names the web UI shows (radio ids to
    /// callsigns, talkgroup numbers to names).
    DmrIds(dmr_ids::DmrIdsArgs),
    /// Add nets to the web UI's Nets page from a file, and look for regular
    /// ones in the recordings.
    Nets(nets::NetsArgs),
    /// Look through the recordings for data, such as slow-scan TV pictures,
    /// for the web UI's Data page: the ones `serve --decode` queues, until
    /// Ctrl-C. A program of its own, so that decoding never holds up the
    /// scanner.
    Decode(DecodeArgs),
    /// Print what a recordings folder heard in the last few hours, as JSON:
    /// the busiest frequencies with their QSOs, and how many calls and
    /// packets.
    Stats(stats::StatsArgs),
    /// AllStarLink nodes: write their Asterisk configuration, and answer
    /// their Asterisk (see tools/allstar).
    Node(node::NodeArgs),
    /// Sweep the SDRplay radio's gain over the profile's band and suggest
    /// gain and detection thresholds for `serve`.
    Calibrate(CalibrateArgs),
    /// Watch an SDRplay radio's noise floor over time to find short
    /// wideband jumps (front-end overload) and where they come from: one
    /// line per window, then the pulses found, their spacing, and which part
    /// of the span rose most. Steps through `--centers` and `--gains`. Stop
    /// `serve` first: it holds the radio.
    Pulse(PulseArgs),
    /// Decode DTMF digits in WAV files. A recordings folder (one with an
    /// `index.sqlite`) has every complete recording scanned and its index
    /// rows tagged, for recordings made before DTMF tagging.
    Dtmf(DtmfArgs),
    /// Decode CW (Morse), such as repeater IDs and beacons, in WAV files.
    /// A recordings folder (one with an `index.sqlite`) has every complete
    /// recording scanned and its index rows tagged, for recordings made
    /// before CW tagging.
    Cw(CwArgs),
    /// Decode FT8 from WAV files of USB audio, each one 15 s slot starting
    /// at the slot boundary (as WSJT-X saves them). Prints lines like
    /// WSJT-X's: SNR, DT, audio frequency, message.
    Ft8 {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Decode DMR, System Fusion and D-STAR calls' raw voice frames (`.amb`, kept beside each call's
    /// recording) to WAV next to them. Needs a build with `--features
    /// mbelib`; for calls recorded by a build without it.
    Ambe {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Replace WAV files that already exist.
        #[arg(long)]
        force: bool,
    },
    /// Work with band-profile config files.
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
}

#[derive(clap::Args)]
struct RunArgs {
    recording: PathBuf,
    #[command(flatten)]
    tuning: Tuning,
    /// Pace reading at the recording's sample rate (like a live radio).
    #[arg(long)]
    realtime: bool,
    /// Print a JSON summary instead of a table.
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct DtmfArgs {
    /// WAV files, or recordings folders.
    #[arg(required = true)]
    paths: Vec<PathBuf>,
    /// Also print each digit's start time and length.
    #[arg(long, short)]
    verbose: bool,
    /// For a folder: rescan rows that already have digits too.
    #[arg(long)]
    all: bool,
}

#[derive(clap::Args)]
struct CwArgs {
    /// WAV files, or recordings folders.
    #[arg(required = true)]
    paths: Vec<PathBuf>,
    /// For a folder: rescan rows that already have CW too.
    #[arg(long)]
    all: bool,
}

#[derive(clap::Args)]
struct CalibrateArgs {
    /// `sdrplay` or `sdrplay:<serial>`.
    #[arg(long, default_value = "sdrplay")]
    source: serve::SourceSpec,
    #[command(flatten)]
    tuning: Tuning,
    /// Radio settings; --lna and --gr are ignored (they are swept).
    #[command(flatten)]
    radio: RadioArgs,
    /// Seconds measured at each step (after 0.3 s to settle).
    #[arg(long, default_value_t = 2.0)]
    dwell: f64,
    /// LNA states to try.
    #[arg(long, value_delimiter = ',', default_value = "0,1,2,3,4,5,6,7,8,9")]
    lna_states: Vec<u8>,
    /// IF gain reductions (dB) to try at each LNA state.
    #[arg(long, value_delimiter = ',', default_value = "59,50,40,30,20")]
    gr_steps: Vec<u8>,
    /// Print JSON (every step and the suggestion) instead of a table.
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct PulseArgs {
    /// `sdrplay` or `sdrplay:<serial>`.
    #[arg(long, default_value = "sdrplay")]
    source: serve::SourceSpec,
    /// Radio settings. --center-mhz (default 146.0125) and --lna/--gr are
    /// used when --centers or --gains is not given.
    #[command(flatten)]
    radio: RadioArgs,
    /// Centre frequencies to visit, in MHz (each one reopens the radio).
    #[arg(long, value_delimiter = ',')]
    centers: Vec<f64>,
    /// Gain steps to try at each centre, as LNA:GR (e.g. 5:40,7:40,5:52).
    #[arg(long, value_delimiter = ',')]
    gains: Vec<String>,
    /// Seconds at each step.
    #[arg(long, default_value_t = 60.0)]
    secs: f64,
    /// Window length in seconds.
    #[arg(long, default_value_t = 0.1)]
    window: f64,
    /// FFT size for the floor estimate.
    #[arg(long, default_value_t = 2048)]
    fft: usize,
    /// A window is in a pulse when its floor is this many dB over the
    /// step's median.
    #[arg(long, default_value_t = 3.0)]
    rise: f32,
    /// Print only the summaries, not every window.
    #[arg(long, short)]
    quiet: bool,
}

#[derive(clap::Args)]
struct DecodeArgs {
    /// The recordings folder (with `index.sqlite`).
    #[arg(long)]
    out: PathBuf,
    /// Also look through every recording already there, newest first, when
    /// no new one waits.
    #[arg(long)]
    backfill: bool,
    /// Stop once nothing waits.
    #[arg(long)]
    once: bool,
    /// The `vara-decode` program, to read VARA FM (built in
    /// `tools/decode/vara-decode`). Without it, VARA is only recognized.
    #[arg(long)]
    vara: Option<PathBuf>,
    /// The `modem73` program (github.com/RFnexus/modem73), to read Modem73.
    #[arg(long)]
    modem73: Option<PathBuf>,
    /// How many times faster than it was sent Modem73 gets a recording. It
    /// misses frames when that is more than the machine can do.
    #[arg(long, default_value_t = 2.0)]
    modem73_speed: f64,
}

#[derive(clap::Args)]
struct ServeArgs {
    /// `sdrplay` (the first SDRplay radio), `sdrplay:<serial>`, `airspy`
    /// (the first Airspy), `airspy:<hex serial>`, or `replay:<recording>` / `loop:<recording>` (a recording played at its
    /// real rate through the live path), or `none` where there is only an
    /// AllStarLink node (`--node`, `--feed`).
    #[arg(long)]
    source: serve::SourceSpec,
    #[command(flatten)]
    tuning: Tuning,
    #[command(flatten)]
    radio: RadioArgs,
    /// Print a debug status line (DSP load, ring fill, drops, active
    /// channels) every this many seconds. Off by default: the same numbers
    /// are in `GET /api/v1/status`. Under systemd the line is logged at
    /// debug priority.
    #[arg(long)]
    status_every: Option<f64>,
    /// Serve the HTTP API on this address ("off" to disable). Admin routes
    /// need a login or an API token (see `scanner admin`).
    #[arg(long, default_value = "127.0.0.1:8080")]
    http: String,
    /// Let anonymous visitors list recordings. This and the next two set up
    /// the `anonymous` group when the accounts database is new; after that,
    /// the web UI's Admin page (or `scanner admin acl`) says what it may do.
    #[arg(long)]
    public_recordings: bool,
    /// Let anonymous visitors download audio.
    #[arg(long)]
    public_audio: bool,
    /// Hide live status from anonymous visitors.
    #[arg(long)]
    private_live: bool,
    /// Monthly data budget (GB) shared by visitors and accounts without the
    /// budget.exempt permission: past 80 % their
    /// spectrum slows to one frame a second, and once it is spent their
    /// spectrum, live audio and recording audio stop until the month turns
    /// (UTC). Exempt traffic is counted but never held back. 0: no budget.
    #[arg(long, default_value_t = 3.0)]
    anon_egress_gb: f64,
    /// Serve decoded AX.25 packets as KISS over TCP on this address (e.g.
    /// 127.0.0.1:8001), so APRS software can use the scanner as a
    /// receive-only TNC. Off by default.
    #[arg(long)]
    kiss: Option<std::net::SocketAddr>,
    /// Let a radio next to the scanner's antenna, such as an AllStarLink
    /// node, connect here (e.g. 127.0.0.1:8002) to pause the scanner while
    /// it transmits and to send its own channel's audio. There is no login:
    /// keep it on loopback. Off by default.
    #[arg(long)]
    feed: Option<std::net::SocketAddr>,
    /// Look after an AllStarLink node: the web UI's Node page shows what it
    /// is doing and gives it commands. A node's file, or a folder of them,
    /// such as tools/allstar/nodes; may be repeated. The secret of the AMI
    /// user in it is SCANNER_AMI_SECRET in the environment or in a `.env`
    /// file in --out.
    #[arg(long, value_name = "PATH")]
    node: Vec<PathBuf>,
    /// Be a site of another scanner, the hub, at this https address: it can
    /// then be used from there too, with the hub's accounts, which replace
    /// the ones here. The site's key, made on the hub's Admin page, is
    /// SCANNER_HUB_KEY in the environment or in a `.env` file in --out.
    #[arg(long, value_name = "URL")]
    hub: Option<String>,
    /// What to call this scanner among its sites, when it is the hub.
    #[arg(long, default_value = "This scanner")]
    site_label: String,
    /// Accounts database (default: auth.sqlite in --out).
    #[arg(long)]
    auth_db: Option<PathBuf>,
    /// Leave `Secure` off the session cookie, for plain HTTP on a trusted
    /// LAN. (Browsers treat localhost as secure, so local use doesn't need it.)
    #[arg(long)]
    insecure_cookies: bool,
    /// Take visitors' addresses, for limiting logins and sign-ups, from this
    /// header of requests that come from this machine: CF-Connecting-IP
    /// behind a Cloudflare tunnel. Without it everyone behind the tunnel
    /// counts as one.
    #[arg(long, value_name = "HEADER")]
    client_ip_header: Option<String>,
    /// Mistral speech-to-text model for transcripts. Transcription is on
    /// when MISTRAL_API_KEY is set, in the environment or in a `.env` file
    /// in --out.
    #[arg(long, default_value = scanner_web::transcribe::DEFAULT_MODEL)]
    transcribe_model: String,
    /// Mistral chat model for QSO summaries (the Summarize button).
    #[arg(long, default_value = scanner_web::transcribe::DEFAULT_SUMMARY_MODEL)]
    summary_model: String,
    /// Read packets in the scanning loop, as before, instead of on a thread
    /// of their own.
    #[arg(long)]
    packets_in_loop: bool,
    /// Queue the recordings for `scanner decode`, which looks for pictures
    /// and other data in them. Without that program running, the queue only
    /// grows.
    #[arg(long)]
    decode: bool,
    /// Time zone of the scanner's site, such as America/Los_Angeles: the
    /// Nets page keeps local time. Default: the system's.
    #[arg(long, value_parser = nets::time_zone)]
    time_zone: Option<jiff::tz::TimeZone>,
}

/// Radio settings for `serve --source sdrplay|airspy`.
#[derive(clap::Args)]
struct RadioArgs {
    /// Tuner frequency in MHz (default: the middle of the profile's span plus
    /// 12.5 kHz, so the DC residual sits between 25 kHz channels).
    #[arg(long)]
    center_mhz: Option<f64>,
    /// Sample rate in S/s (default: 8 MS/s for SDRplay, which takes 2 to
    /// 10.66 MS/s; 10 MS/s for an Airspy R2, which takes 10 or 2.5 MS/s; a
    /// Mini takes 6 or 3 MS/s).
    #[arg(long)]
    rate: Option<f64>,
    /// Airspy gain: `linearity:N` or `sensitivity:N` (presets, 0 to 21,
    /// more is more gain), `manual:LNA,MIXER,VGA` (0-14, 0-15, 0-15), or
    /// `agc:VGA`.
    #[arg(long, default_value_t = scanner_sources::airspy::AirspyGain::default())]
    airspy_gain: scanner_sources::airspy::AirspyGain,
    /// Pack the Airspy's 12-bit samples on USB (less bandwidth, more CPU).
    #[arg(long)]
    packing: bool,
    /// Halve the Airspy's sample rate before scanning: an R2 at 10 MS/s is
    /// scanned at 5 MS/s, which covers a 4 MHz band on a Raspberry Pi 4.
    #[arg(long)]
    halve: bool,
    /// SDRplay LNA state: 0 is the most gain (0 to 9 for an RSP1A on 2 m).
    #[arg(long, default_value_t = 3)]
    lna: u8,
    /// SDRplay IF gain reduction in dB, 20 to 59 (more is less gain).
    #[arg(long, default_value_t = 40)]
    gr: u8,
    /// IF filter bandwidth in kHz (8000, 7000, 6000, 5000, 1536, ...).
    #[arg(long, default_value_t = 8000)]
    if_bw_khz: u32,
    /// Turn on the SDRplay radio's AGC with this set point in dBFS (e.g. -30).
    /// Off by default: fixed gain keeps the noise floor steady.
    #[arg(long, allow_hyphen_values = true)]
    agc: Option<i32>,
    /// Frequency correction in parts per million.
    #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
    ppm: f64,
    /// Power an LNA or preamp over the coax.
    #[arg(long)]
    bias_t: bool,
    /// Switch in the RSP1A's broadcast FM band-stop filter.
    #[arg(long)]
    fm_notch: bool,
    /// Switch in the RSP1A's DAB band-stop filter.
    #[arg(long)]
    dab_notch: bool,
    /// SDRplay: use USB bulk transfers instead of isochronous.
    #[arg(long)]
    usb_bulk: bool,
}

impl RadioArgs {
    fn center_hz(&self, profile: &scanner_core::config::Profile) -> f64 {
        self.center_mhz
            .map(|m| m * 1e6)
            .unwrap_or(profile.span.center() + 12.5e3)
    }

    fn airspy(
        &self,
        profile: &scanner_core::config::Profile,
    ) -> scanner_sources::airspy::AirspyConfig {
        scanner_sources::airspy::AirspyConfig {
            serial: None,
            sample_rate: self.rate.unwrap_or(10e6),
            center_hz: self.center_hz(profile),
            gain: self.airspy_gain,
            ppm: self.ppm,
            bias_t: self.bias_t,
            packing: self.packing,
            halve: self.halve,
        }
    }

    fn sdrplay(
        &self,
        profile: &scanner_core::config::Profile,
    ) -> scanner_sources::sdrplay::SdrplayConfig {
        scanner_sources::sdrplay::SdrplayConfig {
            serial: None,
            sample_rate: self.rate.unwrap_or(8e6),
            center_hz: self.center_hz(profile),
            bandwidth_khz: self.if_bw_khz,
            lna_state: self.lna,
            gr_db: self.gr,
            agc_setpoint_dbfs: self.agc,
            ppm: self.ppm,
            bias_t: self.bias_t,
            rf_notch: self.fm_notch,
            dab_notch: self.dab_notch,
            usb_bulk: self.usb_bulk,
        }
    }
}

/// Options shared by `run` and `serve`.
#[derive(clap::Args)]
struct Tuning {
    /// Band-profile config file.
    #[arg(long)]
    config: PathBuf,
    /// Profile to use (default: the first profile in the file).
    #[arg(long)]
    profile: Option<String>,
    /// Output folder.
    #[arg(long, default_value = "out")]
    out: PathBuf,
    /// SNR (dB in the slot bandwidth) to open a transmission.
    #[arg(long, default_value_t = 6.0)]
    open_db: f32,
    /// SNR to keep a transmission open.
    #[arg(long, default_value_t = 3.0)]
    close_db: f32,
    /// Seconds below the close threshold before a transmission ends.
    #[arg(long, default_value_t = 1.5)]
    hang: f64,
    /// The same for SSB channels, whose power drops between every phrase.
    #[arg(long, default_value_t = 2.0)]
    ssb_hang: f64,
    /// Noise squelch: play audio only while the noise above the voice band
    /// is this many dB quieter than no signal at all (a signal quiets by
    /// about its SNR plus 4 dB). Keeps wideband noise and hash that lift a
    /// channel's power out of recordings. 0 turns it off.
    #[arg(long, default_value_t = 8.0)]
    noise_squelch: f32,
    /// Spur detection: a transmission that stays on this many seconds with
    /// a level that hardly moves (a carrier, plain or with a steady tone)
    /// is a spur. Its recording is dropped and the frequency locked out
    /// until reviewed on the Channels page. 0 turns it off.
    #[arg(long, default_value_t = 300.0)]
    spur_secs: f64,
    /// Comb guard: each channel learns the steady level it sits at over
    /// this many seconds (interference such as the comb of lines from a
    /// switching power supply), and must rise above that, not just the
    /// noise, to open. 0 turns it off.
    #[arg(long, default_value_t = 300.0)]
    background_secs: f64,
    /// Drop transmissions shorter than this (seconds).
    #[arg(long, default_value_t = 0.3)]
    min_len: f64,
    /// Most transmissions recorded at once.
    #[arg(long, default_value_t = 32)]
    max_active: usize,
    /// Half-width (Hz) of the notch over the tuner's DC residual. Zero-IF
    /// radios (RSP1A) need a few kHz; 0 disables.
    #[arg(long, default_value_t = 6000.0)]
    dc_notch: f64,
    /// Run channels on one thread.
    #[arg(long)]
    serial: bool,
    /// Only decode what each channel's `mode` says. By default NBFM
    /// channels (listed or grid) also listen for DMR, System Fusion, D-STAR
    /// and AFSK1200 packet, and switch to whichever they find.
    #[arg(long)]
    no_auto_detect: bool,
    /// Skip the Opus copy of each recording (the web UI then plays the WAV).
    #[arg(long)]
    no_opus: bool,
    /// Don't listen for DTMF digits in recordings.
    #[arg(long)]
    no_dtmf: bool,
    /// Don't listen for CW (Morse) IDs in recordings.
    #[arg(long)]
    no_cw: bool,
    /// Disk budget for the recordings in GB: past 95 % of it the oldest are
    /// deleted until under 85 % (their index rows stay, marked expired).
    /// 0 means no budget.
    #[arg(long, default_value_t = 8.0)]
    disk_budget_gb: f64,
    /// Also delete the oldest recordings to keep this much free (GB) on
    /// the filesystem; 0 turns it off.
    #[arg(long, default_value_t = 1.0)]
    min_free_gb: f64,
}

/// The channel plan of a profile, with its warnings printed.
pub fn plan_of(profile: &scanner_core::config::Profile) -> scanner_core::config::ChannelPlan {
    let plan = profile.channel_plan();
    for w in &plan.warnings {
        eprintln!("warning: {w}");
    }
    use scanner_core::config::Mode;
    let ambe = plan
        .slots
        .iter()
        .any(|s| matches!(s.mode, Mode::Dmr | Mode::Ysf | Mode::Dstar) && !s.locked_out);
    if ambe && !scanner_core::dmr::vocoder::available() {
        eprintln!(
            "note: no AMBE vocoder in this build: DMR, System Fusion and D-STAR calls are \
             recorded with their ids and raw voice frames (.amb) but silent audio. Build \
             with --features mbelib for audio, or decode later with `scanner ambe`."
        );
    }
    plan
}

impl Tuning {
    fn load(
        &self,
    ) -> Result<(
        scanner_core::config::Profile,
        scanner_core::config::ChannelPlan,
    )> {
        let profile = self.profile()?;
        let plan = plan_of(&profile);
        Ok((profile, plan))
    }

    /// The band profile, as the config file has it.
    fn profile(&self) -> Result<scanner_core::config::Profile> {
        let cfg = ConfigFile::load(&self.config)?;
        let name = match &self.profile {
            Some(n) => n.clone(),
            None => cfg
                .profiles
                .keys()
                .next()
                .cloned()
                .context("config defines no profiles")?,
        };
        Ok(cfg.profile(&name)?)
    }

    fn retention(&self) -> scanner_store::retention::Policy {
        let gb = |v: f64| (v.max(0.0) * scanner_store::retention::GB as f64) as u64;
        scanner_store::retention::Policy {
            budget_bytes: gb(self.disk_budget_gb),
            min_free_bytes: gb(self.min_free_gb),
            ..Default::default()
        }
    }

    fn scanner_config(
        &self,
        profile: &scanner_core::config::Profile,
    ) -> scanner_core::scanner::ScannerConfig {
        use scanner_core::detector::DetectorParams;
        scanner_core::scanner::ScannerConfig {
            detector: DetectorParams {
                open_db: self.open_db,
                close_db: self.close_db,
                hang: self.hang,
                ssb_hang: self.ssb_hang,
                max_active: self.max_active,
                dc_notch_hz: self.dc_notch,
                grid_window_hz: profile.spacing.map(|s| s.0).unwrap_or(0.0),
                background_secs: self.background_secs,
                overload_sources: profile.overload_sources.iter().map(|o| o.freq.0).collect(),
                ..Default::default()
            },
            audio_rate: profile.audio_rate,
            deemphasis: profile.deemphasis,
            min_len: self.min_len,
            noise_squelch_db: self.noise_squelch,
            spur_secs: self.spur_secs,
            parallel: !self.serial,
            auto_detect: !self.no_auto_detect,
            ..Default::default()
        }
    }
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Validate a config file and summarise each profile's channel plan.
    Check {
        file: PathBuf,
        /// Only check this profile (default: all).
        #[arg(long)]
        profile: Option<String>,
        /// List every slot, not just a summary.
        #[arg(long)]
        slots: bool,
    },
    /// Load a config file's channels, repeaters and lockouts into the
    /// scanner's channel list. (The Channels page does this too, without a
    /// restart.)
    Import {
        file: PathBuf,
        /// Recordings folder (the one with `settings.sqlite`).
        recordings: PathBuf,
        /// The list to load into, and the file's profile to load (default:
        /// the only one there is).
        #[arg(long)]
        profile: Option<String>,
        /// `add` what is on frequencies the list lacks, `update` entries too,
        /// or `replace` the whole list.
        #[arg(long, default_value = "update")]
        mode: ImportMode,
        /// Print what would change without changing it.
        #[arg(long, short = 'n')]
        dry_run: bool,
    },
    /// Print the scanner's channel list as a config file.
    Export {
        /// The config file the scanner runs with, for the band's settings.
        file: PathBuf,
        /// Recordings folder (the one with `settings.sqlite`).
        recordings: PathBuf,
        /// Default: the first profile in the file, as for `scanner serve`.
        #[arg(long)]
        profile: Option<String>,
    },
    /// Rename recordings to the current channel names, from the scanner's
    /// channel list or, where it has none for a profile, the file's: on outputs
    /// several repeaters share (`sites`), after the repeater whose tone each
    /// one carried. For recordings made before tone matching, or after a
    /// name, a site or its tone changed.
    Retag {
        file: PathBuf,
        /// Recordings folder (the one with `index.sqlite`).
        recordings: PathBuf,
        /// Only use this profile's repeaters (default: all).
        #[arg(long)]
        profile: Option<String>,
        /// Print what would change without changing it.
        #[arg(long, short = 'n')]
        dry_run: bool,
    },
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Info { recording } => info(recording),
        Cmd::Peaks {
            recording,
            fft,
            threshold,
            merge,
            json,
        } => peaks(recording, fft, threshold, merge, json),
        Cmd::Run(args) => run(args),
        Cmd::Dtmf(a) => tag_audio(AudioTag::Dtmf, &a.paths, a.all, a.verbose),
        Cmd::Cw(a) => tag_audio(AudioTag::Cw, &a.paths, a.all, false),
        Cmd::Ft8 { files } => ft8(&files),
        Cmd::Ambe { files, force } => ambe(&files, force),
        Cmd::Devices => devices(),
        Cmd::News { release } => version::news(release.as_deref()),
        Cmd::Admin(a) => admin::run(a),
        Cmd::DmrIds(a) => dmr_ids::run(a),
        Cmd::Nets(a) => nets::run(a),
        Cmd::Decode(a) => decode(a),
        Cmd::Stats(a) => stats::run(a),
        Cmd::Node(a) => node::run(a),
        Cmd::Calibrate(a) => calibrate(a),
        Cmd::Pulse(a) => pulse_watch(a),
        Cmd::Serve(a) => {
            let profile = a.tuning.profile()?;
            let sdrplay = a.radio.sdrplay(&profile);
            let airspy = a.radio.airspy(&profile);
            let tuned = match a.source {
                serve::SourceSpec::Sdrplay { .. } => {
                    Some((sdrplay.validate(), sdrplay.sample_rate, sdrplay.center_hz))
                }
                serve::SourceSpec::Airspy { .. } => {
                    Some((airspy.validate(), airspy.stream_rate(), airspy.center_hz))
                }
                serve::SourceSpec::Replay { .. } | serve::SourceSpec::None => None,
            };
            if let Some((valid, rate, center)) = tuned {
                valid.map_err(|e| anyhow::anyhow!("radio settings: {e}"))?;
                let half = rate / 2.0;
                if profile.span.start.0 < center - half || profile.span.stop.0 > center + half {
                    eprintln!(
                        "warning: {rate} S/s at {} covers only part of the profile's span",
                        Hz(center)
                    );
                }
            }
            let http = match a.http.as_str() {
                "off" | "" => None,
                s => Some(
                    s.parse()
                        .with_context(|| format!("--http {s:?} is not an address"))?,
                ),
            };
            let nodes = scanner_web::node::file::NodeFile::load_all(&a.node)
                .map_err(|e| anyhow::anyhow!("--node: {e}"))?;
            let hub = a
                .hub
                .as_deref()
                .map(|url| {
                    let key = scanner_web::var_from_env(&a.tuning.out, "SCANNER_HUB_KEY")
                        .context("--hub needs SCANNER_HUB_KEY, from the hub's Admin page")?;
                    scanner_web::hub::site::HubAddress::new(url, key)
                        .map_err(|e| anyhow::anyhow!("--hub: {e}"))
                })
                .transpose()?;
            if hub.is_some() && http.is_none() {
                anyhow::bail!("--hub needs the web interface (--http)");
            }
            serve::serve(serve::ServeOptions {
                hub,
                site_label: a.site_label.clone(),
                source: a.source,
                sdrplay,
                airspy,
                http,
                public: scanner_web::Public {
                    live: !a.private_live,
                    recordings: a.public_recordings,
                    audio: a.public_audio,
                },
                auth_db: a
                    .auth_db
                    .clone()
                    .unwrap_or_else(|| a.tuning.out.join("auth.sqlite")),
                insecure_cookies: a.insecure_cookies,
                client_ip_header: a.client_ip_header,
                transcribe_model: a.transcribe_model.clone(),
                summary_model: a.summary_model.clone(),
                time_zone: a
                    .time_zone
                    .clone()
                    .unwrap_or_else(jiff::tz::TimeZone::system),
                scanner: scanner_core::scanner::ScannerConfig {
                    packets_apart: !a.packets_in_loop,
                    ..a.tuning.scanner_config(&profile)
                },
                profile,
                out: &a.tuning.out,
                opus: !a.tuning.no_opus,
                dtmf: !a.tuning.no_dtmf,
                cw: !a.tuning.no_cw,
                decode: a.decode,
                retention: a.tuning.retention(),
                anon_egress_bytes: (a.anon_egress_gb.max(0.0) * 1e9) as u64,
                status_every: a
                    .status_every
                    .map(|s| std::time::Duration::from_secs_f64(s.max(0.5))),
                kiss: a.kiss,
                feed: a.feed,
                nodes,
            })
        }
        Cmd::Config {
            cmd:
                ConfigCmd::Check {
                    file,
                    profile,
                    slots,
                },
        } => config_check(file, profile, slots),
        Cmd::Config {
            cmd:
                ConfigCmd::Retag {
                    file,
                    recordings,
                    profile,
                    dry_run,
                },
        } => config_retag(&file, &recordings, profile, dry_run),
        Cmd::Config {
            cmd:
                ConfigCmd::Import {
                    file,
                    recordings,
                    profile,
                    mode,
                    dry_run,
                },
        } => config_import(&file, &recordings, profile, mode, dry_run),
        Cmd::Config {
            cmd:
                ConfigCmd::Export {
                    file,
                    recordings,
                    profile,
                },
        } => config_export(&file, &recordings, profile),
    }
}

fn devices() -> Result<()> {
    if !cfg!(any(feature = "sdrplay", feature = "airspy")) {
        bail!(
            "this scanner was built without radio support; rebuild with `--features sdrplay` \
             and/or `--features airspy`"
        );
    }
    #[cfg(feature = "sdrplay")]
    {
        match scanner_sources::sdrplay::list_devices() {
            Ok(devs) if devs.is_empty() => println!("no SDRplay radios found"),
            Ok(devs) => {
                for d in devs {
                    println!("sdrplay:{}  {}", d.serial, d.model);
                }
            }
            Err(e) => println!("SDRplay: {e}"),
        }
    }
    #[cfg(feature = "airspy")]
    {
        match scanner_sources::airspy::list_devices() {
            Ok(devs) if devs.is_empty() => println!("no Airspy radios found"),
            Ok(devs) => {
                for d in devs {
                    let rates: Vec<String> = d
                        .sample_rates
                        .iter()
                        .map(|r| format!("{}", *r as f64 / 1e6))
                        .collect();
                    println!(
                        "airspy:{:016X}  Airspy {}  {} MS/s  {}",
                        d.serial,
                        d.model(),
                        rates.join(", "),
                        d.firmware
                            .as_deref()
                            .unwrap_or("(busy: in use by another program?)")
                    );
                }
            }
            Err(e) => println!("Airspy: {e}"),
        }
    }
    Ok(())
}

/// Print the sweep and what it suggests.
#[cfg_attr(not(feature = "sdrplay"), allow(dead_code))]
fn report_calibration(
    steps: &[scanner_core::calibrate::Step],
    json: bool,
) -> Option<scanner_core::calibrate::Suggestion> {
    let s = scanner_core::calibrate::suggest(steps);
    if json {
        println!("{}", serde_json::json!({ "steps": steps, "suggestion": s }));
        return s;
    }
    println!(
        "{:>3} {:>3} {:>6} {:>7} {:>7} {:>8} {:>7} {:>5} {:>6}",
        "LNA", "GR", "gain", "rms", "peak", "clip ppm", "floor", "peaks", "idle99.9"
    );
    for x in steps {
        println!(
            "{:>3} {:>3} {:>6.0} {:>7.1} {:>7.1} {:>8.1} {:>7.1} {:>5} {:>6.1}{}",
            x.lna,
            x.gr,
            x.gain_db,
            x.rms_dbfs,
            x.peak_dbfs,
            x.clip_ppm,
            x.floor_db,
            x.peaks,
            x.idle_snr_p999_db,
            if x.overload { "  overload" } else { "" }
        );
    }
    match &s {
        Some(g) => {
            println!("\n{}", g.reason);
            println!(
                "\nsuggested: --lna {} --gr {} --open-db {} --close-db {}",
                g.lna, g.gr, g.open_db, g.close_db
            );
        }
        None => println!("\nno step was clean enough to suggest (all clipped or overloaded?)"),
    }
    s
}

/// `scanner decode`.
fn decode(a: DecodeArgs) -> Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        ctrlc::set_handler(move || {
            if stop.swap(true, Ordering::SeqCst) {
                std::process::exit(130);
            }
        })
        .context("installing Ctrl-C handler")?;
    }
    let done = scanner_decode::worker::run(
        &scanner_decode::worker::Options {
            dir: a.out,
            backfill: a.backfill,
            once: a.once,
            programs: scanner_decode::modem::Programs {
                vara: a.vara,
                modem73: a.modem73,
                modem73_speed: a.modem73_speed.max(0.1),
            },
        },
        &stop,
    )?;
    eprintln!(
        "{} recordings looked through, {} things found, {} failed",
        done.looked_at, done.found, done.failed
    );
    Ok(())
}

#[cfg(feature = "sdrplay")]
fn calibrate(a: CalibrateArgs) -> Result<()> {
    use scanner_core::calibrate::{StepMeter, rsp1a_gain_db};
    use scanner_sources::sdrplay::Sdrplay;
    use std::sync::atomic::Ordering;
    let serve::SourceSpec::Sdrplay { serial } = &a.source else {
        bail!("calibrate needs a radio: --source sdrplay");
    };
    let (profile, plan) = a.tuning.load()?;
    let detector = a.tuning.scanner_config(&profile).detector;
    let mut steps_todo = Vec::new();
    for &lna in &a.lna_states {
        for &gr in &a.gr_steps {
            steps_todo.push((lna, gr));
        }
    }
    // Least gain first, so the radio never starts out overloaded.
    steps_todo.sort_by(|x, y| rsp1a_gain_db(x.0, x.1).total_cmp(&rsp1a_gain_db(y.0, y.1)));
    let Some(&(lna0, gr0)) = steps_todo.first() else {
        bail!("nothing to sweep");
    };
    let cfg = scanner_sources::sdrplay::SdrplayConfig {
        serial: serial.clone(),
        lna_state: lna0,
        gr_db: gr0,
        agc_setpoint_dbfs: None,
        ..a.radio.sdrplay(&profile)
    };
    cfg.validate()
        .map_err(|e| anyhow::anyhow!("radio settings: {e}"))?;
    let (mut device, mut source) = Sdrplay::start(&cfg, 64, 1 << 16)?;
    let rate = cfg.sample_rate;
    let events = device.events().clone();
    eprintln!(
        "{}: sweeping {} gain steps, {:.1} s each",
        source.info().description,
        steps_todo.len(),
        a.dwell
    );
    let mut buf = vec![Complex32::default(); 1 << 16];
    let mut read_for = |source: &mut scanner_sources::RingSource,
                        secs: f64,
                        f: &mut dyn FnMut(&[Complex32])|
     -> Result<()> {
        let mut left = (secs * rate) as usize;
        while left > 0 {
            let k = source.read(&mut buf[..left.min(1 << 16)])?;
            if k == 0 {
                bail!("the radio stopped streaming");
            }
            f(&buf[..k]);
            left -= k;
        }
        Ok(())
    };
    let mut steps = Vec::new();
    for (i, &(lna, gr)) in steps_todo.iter().enumerate() {
        if i > 0 {
            device.set_gain(lna, gr)?;
        }
        read_for(&mut source, 0.3, &mut |_| {})?;
        let overloads = events.overloads.load(Ordering::Relaxed);
        let mut meter = StepMeter::new(rate, cfg.center_hz, &plan.slots, &detector);
        read_for(&mut source, a.dwell, &mut |x| meter.push(x))?;
        let overload = events.overloads.load(Ordering::Relaxed) > overloads
            || events.overloaded.load(Ordering::Relaxed);
        // The radio reports its actual LNA reduction; trust it over the
        // table when it has said something.
        let lna_db = events.lna_gr_db.load(Ordering::Relaxed);
        let gain_db = if events.gain_changes.load(Ordering::Relaxed) > 0 && lna_db > 0 {
            -(lna_db as f32 + gr as f32 - 20.0)
        } else {
            rsp1a_gain_db(lna, gr)
        };
        let step = meter.finish(lna, gr, gain_db, overload);
        eprintln!(
            "  LNA {lna} GR {gr}: floor {:.1} dB, rms {:.1} dBFS{}",
            step.floor_db,
            step.rms_dbfs,
            if step.clip_ppm > 0.0 || overload {
                ", clipping"
            } else {
                ""
            }
        );
        steps.push(step);
    }
    drop(device);
    report_calibration(&steps, a.json);
    Ok(())
}

#[cfg(feature = "sdrplay")]
fn pulse_watch(a: PulseArgs) -> Result<()> {
    use scanner_sources::sdrplay::Sdrplay;
    use std::sync::atomic::Ordering;
    let serve::SourceSpec::Sdrplay { serial } = &a.source else {
        bail!("pulse needs a radio: --source sdrplay");
    };
    let centers: Vec<f64> = if a.centers.is_empty() {
        vec![a.radio.center_mhz.unwrap_or(146.0125)]
    } else {
        a.centers.clone()
    };
    let gains: Vec<(u8, u8)> = if a.gains.is_empty() {
        vec![(a.radio.lna, a.radio.gr)]
    } else {
        a.gains
            .iter()
            .map(|g| {
                let (l, r) = g
                    .split_once(':')
                    .with_context(|| format!("gain step {g:?} is not LNA:GR"))?;
                Ok((l.trim().parse()?, r.trim().parse()?))
            })
            .collect::<Result<_>>()?
    };
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let stop = stop.clone();
        ctrlc::set_handler(move || stop.store(true, Ordering::Relaxed)).ok();
    }
    let mut results = Vec::new();
    'outer: for &mhz in &centers {
        let cfg = scanner_sources::sdrplay::SdrplayConfig {
            serial: serial.clone(),
            sample_rate: a.radio.rate.unwrap_or(6e6),
            center_hz: mhz * 1e6,
            bandwidth_khz: a.radio.if_bw_khz,
            lna_state: gains[0].0,
            gr_db: gains[0].1,
            agc_setpoint_dbfs: a.radio.agc,
            ppm: a.radio.ppm,
            bias_t: a.radio.bias_t,
            rf_notch: a.radio.fm_notch,
            dab_notch: a.radio.dab_notch,
            usb_bulk: a.radio.usb_bulk,
        };
        cfg.validate()
            .map_err(|e| anyhow::anyhow!("radio settings: {e}"))?;
        let (mut device, mut source) = Sdrplay::start(&cfg, 64, 1 << 16)?;
        let rate = cfg.sample_rate;
        eprintln!(
            "{} at {mhz:.4} MHz, {:.2} MS/s, IF {} kHz{}{}",
            source.info().description,
            rate / 1e6,
            cfg.effective_bandwidth_khz(),
            if cfg.rf_notch { ", FM notch" } else { "" },
            if cfg.dab_notch { ", DAB notch" } else { "" },
        );
        let events = device.events().clone();
        let mut buf = vec![Complex32::default(); 1 << 16];
        for (gi, &(lna, gr)) in gains.iter().enumerate() {
            if gi > 0 {
                device.set_gain(lna, gr)?;
            }
            // Let the gain settle.
            let mut settle = (0.3 * rate) as usize;
            while settle > 0 {
                let k = source.read(&mut buf[..settle.min(1 << 16)])?;
                if k == 0 {
                    bail!("the radio stopped streaming");
                }
                settle -= k;
            }
            let dropped0 = source.stats().samples_dropped;
            let t0 = std::time::SystemTime::now();
            println!(
                "# {mhz:.4} MHz LNA {lna} GR {gr} from {}",
                scanner_core::clock::compact_utc(t0)
            );
            if !a.quiet {
                println!(
                    "# utc                  t_s    floor   rms_dBFS peak_dBFS clip_ppm ovl top_MHz   top_dB  parts(low..high)"
                );
            }
            let per = (a.window * rate).round() as usize;
            let total = (a.secs / a.window).round() as usize;
            let mut meter = pulse::Meter::new(a.fft, rate);
            let mut ws = Vec::with_capacity(total);
            for w in 0..total {
                let ov0 = events.overloads.load(Ordering::Relaxed);
                let mut left = per;
                while left > 0 {
                    let k = source.read(&mut buf[..left.min(1 << 16)])?;
                    if k == 0 {
                        bail!("the radio stopped streaming");
                    }
                    meter.push(&buf[..k]);
                    left -= k;
                }
                let t = w as f64 * a.window;
                let win = meter.take(
                    t,
                    events.overloads.load(Ordering::Relaxed) - ov0,
                    events.overloaded.load(Ordering::Relaxed),
                );
                if !a.quiet {
                    let at = t0 + std::time::Duration::from_secs_f64(t);
                    let parts: Vec<String> =
                        win.parts_db.iter().map(|p| format!("{p:.1}")).collect();
                    println!(
                        "{} {t:7.1} {:7.1} {:8.1} {:9.1} {:8.1} {:>3} {:9.4} {:7.1}  {}",
                        scanner_core::clock::compact_utc(at),
                        win.floor_db,
                        win.rms_dbfs,
                        win.peak_dbfs,
                        win.clip_ppm,
                        if win.overloaded {
                            format!("{}*", win.overloads)
                        } else {
                            win.overloads.to_string()
                        },
                        mhz + win.top_hz / 1e6,
                        win.top_db,
                        parts.join(" ")
                    );
                }
                ws.push(win);
                if stop.load(Ordering::Relaxed) {
                    break;
                }
            }
            let dropped = source.stats().samples_dropped - dropped0;
            let s = pulse::summarize(&ws, a.rise);
            print_pulse_summary(mhz, lna, gr, rate, &s, dropped, a.rise);
            results.push((mhz, lna, gr, s));
            if stop.load(Ordering::Relaxed) {
                break 'outer;
            }
        }
        drop(device);
    }
    if results.len() > 1 {
        println!("\n# all steps");
        println!("# MHz       LNA GR  floor  rms_dBFS pulses period_s mean_rise ovl(in pulses)");
        for (mhz, lna, gr, s) in &results {
            let mean_rise = if s.pulses.is_empty() {
                0.0
            } else {
                s.pulses.iter().map(|p| p.rise_db).sum::<f32>() / s.pulses.len() as f32
            };
            println!(
                "{mhz:10.4} {lna:>3} {gr:>2} {:6.1} {:8.1} {:>6} {:>8} {:9.1} {}({})",
                s.floor_db,
                s.rms_dbfs,
                s.pulses.len(),
                s.period().map(|p| format!("{p:.1}")).unwrap_or("-".into()),
                mean_rise,
                s.overloads,
                s.overloads_in_pulses
            );
        }
    }
    Ok(())
}

#[cfg(feature = "sdrplay")]
fn print_pulse_summary(
    mhz: f64,
    lna: u8,
    gr: u8,
    rate: f64,
    s: &pulse::Summary,
    dropped: u64,
    rise: f32,
) {
    println!(
        "# summary {mhz:.4} MHz LNA {lna} GR {gr}: floor {:.1} dB, rms {:.1} dBFS, {} pulses (floor +{rise} dB), period {}, {} overload events ({} in pulses){}",
        s.floor_db,
        s.rms_dbfs,
        s.pulses.len(),
        s.period()
            .map(|p| format!("{p:.1} s"))
            .unwrap_or("-".into()),
        s.overloads,
        s.overloads_in_pulses,
        if dropped > 0 {
            format!(", {dropped} samples dropped (too slow)")
        } else {
            String::new()
        }
    );
    let edge = |i: usize| {
        let lo = -rate / 2.0 * 0.9;
        mhz + (lo + i as f64 * rate * 0.9 / pulse::PARTS as f64) / 1e6
    };
    println!(
        "#   parts {}",
        (0..pulse::PARTS)
            .map(|i| format!("{:.2}-{:.2}", edge(i), edge(i + 1)))
            .collect::<Vec<_>>()
            .join(" ")
    );
    println!(
        "#   floor {}",
        s.parts_db
            .iter()
            .map(|p| format!("{p:9.1}"))
            .collect::<String>()
    );
    if let Some(r) = s.parts_rise_db() {
        println!(
            "#   rise  {}",
            r.iter().map(|p| format!("{p:+9.1}")).collect::<String>()
        );
    }
    for p in &s.pulses {
        println!(
            "#   pulse at {:7.1} s for {:.1} s: floor +{:.1} dB, level {:+.1} dB, peak {:.1} dBFS, {} overloads, top {:.4} MHz {:.1} dB",
            p.start,
            p.secs,
            p.rise_db,
            p.rms_rise_db,
            p.peak_dbfs,
            p.overloads,
            mhz + p.top_hz / 1e6,
            p.top_db
        );
    }
}

#[cfg(not(feature = "sdrplay"))]
fn pulse_watch(_: PulseArgs) -> Result<()> {
    bail!("this scanner was built without SDRplay support; rebuild with `--features sdrplay`")
}

#[cfg(not(feature = "sdrplay"))]
fn calibrate(_: CalibrateArgs) -> Result<()> {
    bail!("this scanner was built without SDRplay support; rebuild with `--features sdrplay`")
}

fn open(path: &Path) -> Result<FileSource> {
    FileSource::open(path).with_context(|| format!("opening {}", path.display()))
}

/// `scanner dtmf` / `scanner cw`: decode WAV files, or tag the rows of
/// recordings folders made before the tag existed.
fn tag_audio(tag: AudioTag, paths: &[PathBuf], all: bool, verbose: bool) -> Result<()> {
    let show = |name: &str, t: &dyn Tagger| {
        println!("{name}\t{}", t.text().unwrap_or_default());
        if verbose {
            t.details().iter().for_each(|l| println!("{l}"));
        }
    };
    for path in paths {
        if !path.is_dir() {
            let t = tags::read_wav(tag, path).map_err(anyhow::Error::msg)?;
            if t.text().is_some() || paths.len() == 1 {
                show(&path.display().to_string(), t.as_ref());
            }
            continue;
        }
        let done = tags::backfill(path, tag, all, show)
            .with_context(|| format!("{} is not a recordings folder", path.display()))?;
        eprintln!(
            "{}: scanned {} recordings, {} with {}",
            path.display(),
            done.scanned,
            done.tagged,
            tag.name()
        );
    }
    Ok(())
}

fn ft8(files: &[PathBuf]) -> Result<()> {
    use scanner_core::ft8::Decoder;
    let mut decoder: Option<Decoder> = None;
    for path in files {
        let (rate, samples) = scanner_store::wav::read(path)
            .with_context(|| format!("reading {}", path.display()))?;
        if rate < 6250 || rate % 25 != 0 {
            bail!(
                "{}: FT8 needs a rate over 6.25 kHz, a multiple of 25 Hz (got {rate})",
                path.display()
            );
        }
        let d = match &mut decoder {
            Some(d) if d.rate() == rate => d,
            _ => decoder.insert(Decoder::new(rate)),
        };
        let mut got = d.decode(&samples);
        got.sort_by(|a, b| b.snr_db.total_cmp(&a.snr_db));
        if files.len() > 1 {
            println!("{}", path.display());
        }
        for m in got {
            println!(
                "{:+4.0} {:+5.1} {:5.0} ~  {}",
                m.snr_db, m.dt, m.offset_hz, m.message.text
            );
        }
    }
    Ok(())
}

fn ambe(files: &[PathBuf], force: bool) -> Result<()> {
    use scanner_core::dmr::{AmbeFrame, vocoder};
    if !vocoder::available() {
        bail!("this build has no vocoder: rebuild with --features mbelib");
    }
    for path in files {
        let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let Some(codec) = scanner_store::recorder::amb_codec(&data) else {
            bail!("{} is not an .amb file", path.display());
        };
        let body = &data[4..];
        let out = path.with_extension("wav");
        if out.exists() && !force {
            eprintln!("{} exists; skipping (--force to replace)", out.display());
            continue;
        }
        let mut v = vocoder::Leveled::new(vocoder::new_for(codec).unwrap());
        let mut audio = Vec::new();
        for f in body.chunks_exact(8) {
            let f = AmbeFrame::from_amb_bytes(f.try_into().unwrap());
            vocoder::Vocoder::decode(&mut v, &f, &mut audio);
        }
        let mut w = scanner_store::wav::WavWriter::create(&out, vocoder::AUDIO_RATE)?;
        w.write(&audio)?;
        w.finish(vocoder::AUDIO_RATE)?;
        println!(
            "{}\t{:.1} s",
            out.display(),
            audio.len() as f64 / vocoder::AUDIO_RATE as f64
        );
    }
    Ok(())
}

fn info(path: PathBuf) -> Result<()> {
    let mut src = open(&path)?;
    let i = src.info().clone();
    println!("source:      {}", i.description);
    println!("format:      {}", src.format().sigmf_name());
    println!("sample rate: {} S/s", i.sample_rate);
    println!("center:      {}", Hz(i.center_freq));
    if let Some(n) = i.total_samples {
        println!("samples:     {n} ({:.3} s)", n as f64 / i.sample_rate);
    }
    if let Some(d) = &src.meta().captures.first().and_then(|c| c.datetime.clone()) {
        println!("start:       {d}");
    }
    println!("annotations: {}", src.meta().annotations.len());

    let mut buf = vec![Complex32::default(); 1 << 16];
    let (mut sum, mut peak, mut n) = (0f64, 0f32, 0u64);
    loop {
        let k = src.read(&mut buf)?;
        if k == 0 {
            break;
        }
        for s in &buf[..k] {
            let p = s.norm_sqr();
            sum += p as f64;
            peak = peak.max(s.re.abs()).max(s.im.abs());
        }
        n += k as u64;
    }
    if n > 0 {
        println!("mean power:  {:.1} dBFS", 10.0 * (sum / n as f64).log10());
        println!(
            "peak |I|,|Q|: {:.4} ({:.1} dBFS)",
            peak,
            20.0 * peak.max(1e-12).log10()
        );
    }
    Ok(())
}

fn peaks(path: PathBuf, fft: usize, threshold: f32, merge: f64, json: bool) -> Result<()> {
    if !fft.is_power_of_two() || fft < 16 {
        bail!("--fft must be a power of two >= 16");
    }
    let mut src = open(&path)?;
    let fs = src.info().sample_rate;
    let fc = src.info().center_freq;
    let mut welch = Welch::new(fft);
    let mut buf = vec![Complex32::default(); 1 << 16];
    loop {
        let k = src.read(&mut buf)?;
        if k == 0 {
            break;
        }
        welch.push(&buf[..k]);
    }
    let spec = welch.spectrum_db();
    let floor = noise_floor_db(&spec, 0.2);
    let found = find_peaks(&spec, fs, threshold, merge);
    if json {
        print!("[");
        for (k, p) in found.iter().enumerate() {
            if k > 0 {
                print!(",");
            }
            print!(
                "{{\"freq_hz\":{:.1},\"power_db\":{:.2},\"snr_db\":{:.2},\"width_hz\":{:.1}}}",
                fc + p.offset_hz,
                p.power_db,
                p.snr_db,
                p.width_hz
            );
        }
        println!("]");
    } else {
        println!(
            "{} frames, {:.1} Hz bins, noise floor {:.1} dB/bin",
            welch.frames(),
            fs / fft as f64,
            floor
        );
        println!(
            "{:>16} {:>9} {:>8} {:>10}",
            "frequency", "power dB", "SNR dB", "width"
        );
        for p in &found {
            println!(
                "{:>16} {:>9.1} {:>8.1} {:>10}",
                Hz(fc + p.offset_hz).to_string(),
                p.power_db,
                p.snr_db,
                Hz(p.width_hz).to_string()
            );
        }
    }
    Ok(())
}

fn config_check(file: PathBuf, only: Option<String>, list_slots: bool) -> Result<()> {
    let cfg = ConfigFile::load(&file)?;
    let names: Vec<String> = match only {
        Some(n) => vec![n],
        None => cfg.profiles.keys().cloned().collect(),
    };
    if names.is_empty() {
        bail!("{} defines no profiles", file.display());
    }
    let mut warned = false;
    for name in names {
        let p = cfg.profile(&name)?;
        let plan = p.channel_plan();
        let count = |o: SlotOrigin| plan.slots.iter().filter(|s| s.origin == o).count();
        println!(
            "{name}: {}–{} ({}), {} slots: {} listed, {} repeater outputs, {} inputs, {} grid; {} not recorded",
            p.span.start,
            p.span.stop,
            Hz(p.span.width()),
            plan.slots.len(),
            count(SlotOrigin::Listed),
            count(SlotOrigin::RepeaterOutput),
            count(SlotOrigin::RepeaterInput),
            count(SlotOrigin::Grid),
            plan.slots.iter().filter(|s| s.locked_out).count(),
        );
        for o in &p.overload_sources {
            let slot = plan
                .slots
                .iter()
                .find(|s| scanner_core::config::same_freq(s.freq, o.freq.0));
            println!(
                "  overload source {}: {}",
                o.freq,
                slot.map_or_else(|| "outside the span".into(), |s| s.label())
            );
        }
        for w in &plan.warnings {
            warned = true;
            println!("  warning: {w}");
        }
        if list_slots {
            for s in &plan.slots {
                println!(
                    "  {:>14}  bw {:>10}  {:?}{}{}  {}",
                    Hz(s.freq).to_string(),
                    Hz(s.bandwidth).to_string(),
                    s.mode,
                    if s.priority { " priority" } else { "" },
                    match (s.locked_out, s.record) {
                        (true, _) => " locked out",
                        (_, false) => " live only",
                        _ => "",
                    },
                    s.label()
                );
                for site in &s.sites {
                    let tone = site.tone.map_or("no tone".into(), |t| t.label());
                    println!("{:>16}  {tone:>9}  {}", "", site.name);
                }
            }
        }
    }
    if warned {
        eprintln!("config has warnings");
    }
    Ok(())
}

/// The settings database of a recordings folder that has one.
fn channel_list(dir: &Path) -> Result<scanner_store::settings::Settings> {
    if !dir.join("settings.sqlite").exists() {
        bail!(
            "{} has no channel list yet; `scanner serve` makes it from its --config",
            dir.display()
        );
    }
    serve::channels::settings(dir)
}

fn config_import(
    file: &Path,
    dir: &Path,
    profile: Option<String>,
    mode: ImportMode,
    dry_run: bool,
) -> Result<()> {
    let settings = channel_list(dir)?;
    let cfg = ConfigFile::load(file)?;
    let there = settings.channel_profiles()?;
    let name = match (profile, &there[..]) {
        (Some(p), _) if there.contains(&p) => p,
        (None, [one]) => one.clone(),
        (_, []) => bail!(
            "{} has no channel list yet: start this version of `scanner serve` once",
            dir.display()
        ),
        _ => bail!(
            "say which list with --profile: {} has {}",
            dir.display(),
            there.join(", ")
        ),
    };
    let from = cfg.profile_for(&name).map_err(|e| anyhow::anyhow!(e))?;
    let now: Vec<Entry> = settings
        .channels(&name)?
        .into_iter()
        .map(|l| l.entry)
        .collect();
    let (changes, left_out) = Lists::import(&now, cfg.lists(from)?, mode);
    for c in &changes {
        match (&c.before, &c.after) {
            (None, Some(a)) => println!("+ {}", a.title()),
            (Some(b), None) => println!("- {}", b.title()),
            (Some(b), Some(a)) if a.title() == b.title() => println!("~ {}", a.title()),
            (Some(b), Some(a)) => println!("~ {} (was {})", a.title(), b.title()),
            (None, None) => {}
        }
    }
    for e in &left_out {
        eprintln!("left out {e}");
    }
    if dry_run || changes.is_empty() {
        eprintln!("{} changes to {name}, none made", changes.len());
        return Ok(());
    }
    settings.change_channels(
        &name,
        &changes,
        scanner_core::clock::now_ns(),
        "scanner config",
    )?;
    eprintln!(
        "{} changes to {name}. Restart the scanner to use them, and run `scanner config retag` \
         to rename the recordings it has.",
        changes.len()
    );
    Ok(())
}

fn config_export(file: &Path, dir: &Path, profile: Option<String>) -> Result<()> {
    let settings = channel_list(dir)?;
    let cfg = ConfigFile::load(file)?;
    let name = profile.or_else(|| cfg.profiles.keys().next().cloned());
    let name = name.context("config defines no profiles")?;
    let band = cfg.profile(&name)?;
    if !settings.channel_profiles()?.contains(&name) {
        bail!("{} has no channel list for {name}", dir.display());
    }
    let lists = settings
        .channels(&name)?
        .into_iter()
        .map(|l| l.entry)
        .collect();
    let text = scanner_web::channel_list::to_toml(&band, lists);
    print!("{}", text.map_err(|e| anyhow::anyhow!(e))?);
    Ok(())
}

fn config_retag(file: &Path, dir: &Path, only: Option<String>, dry_run: bool) -> Result<()> {
    use scanner_core::config::same_freq;
    use scanner_core::tone::Tone;
    let cfg = ConfigFile::load(file)?;
    let names: Vec<String> = match only {
        Some(n) => vec![n],
        None => cfg.profiles.keys().cloned().collect(),
    };
    let settings = dir
        .join("settings.sqlite")
        .exists()
        .then(|| channel_list(dir))
        .transpose()?;
    let listed = match &settings {
        Some(s) => s.channel_profiles()?,
        None => Vec::new(),
    };
    let mut shared = Vec::new();
    for name in names {
        let mut band = cfg.profile(&name)?;
        if let Some(s) = settings.as_ref().filter(|_| listed.contains(&name)) {
            band = band.with_lists(s.channels(&name)?.into_iter().map(|l| l.entry).collect());
        }
        let plan = band.channel_plan();
        // Grid slots retune and carry no name: leave their rows alone.
        shared.extend(
            plan.slots
                .into_iter()
                .filter(|s| s.origin != SlotOrigin::Grid),
        );
    }
    let index = scanner_store::Index::open(&dir.join("index.sqlite"))
        .with_context(|| format!("{} is not a recordings folder", dir.display()))?;
    let (mut seen, mut renamed, mut after) = (0u64, 0u64, 0i64);
    loop {
        let rows = index.complete_after(after, 500)?;
        let Some(last) = rows.last() else { break };
        after = last.id;
        for r in rows {
            let Some(slot) = shared
                .iter()
                .find(|s| s.origin.as_str() == r.origin && same_freq(s.freq, r.freq_hz))
            else {
                continue;
            };
            seen += 1;
            let tone = r.tone.as_deref().and_then(Tone::parse);
            let name = slot.name_for(tone.as_ref());
            if name != r.channel {
                renamed += 1;
                println!(
                    "{}\t{}\t{}",
                    r.wav_path,
                    r.tone.as_deref().unwrap_or("-"),
                    name.as_deref().unwrap_or("-")
                );
                if !dry_run {
                    index.set_channel(r.id, name.as_deref())?;
                }
            }
        }
    }
    eprintln!(
        "{}: {seen} recordings on listed channels and repeaters, {renamed} {}",
        dir.display(),
        if dry_run {
            "would be renamed"
        } else {
            "renamed"
        }
    );
    Ok(())
}

fn run(a: RunArgs) -> Result<()> {
    use scanner_core::scanner::{Output, Scanner};
    use scanner_store::Recorder;
    use std::time::{Instant, SystemTime};

    let (profile, plan) = a.tuning.load()?;
    let src = open(&a.recording)?.realtime(a.realtime);
    let info = src.info().clone();
    let t0 = info.start_time.unwrap_or(SystemTime::now());
    let sc = a.tuning.scanner_config(&profile);
    let mut scanner = Scanner::new(sc, info.sample_rate, info.center_freq, t0, &plan.slots);
    let p = *scanner.params();
    if !a.json {
        eprintln!(
            "{}: {} S/s at {}, FFT {} ({:.1} Hz bins, {:.1} ms blocks), watching {} of {} slots",
            info.description,
            info.sample_rate,
            Hz(info.center_freq),
            p.n,
            p.bin_hz(),
            p.block_secs() * 1e3,
            scanner.detector().slots().len(),
            plan.slots.len()
        );
    }

    let recorder = Recorder::new(&a.tuning.out)?
        .with_opus(!a.tuning.no_opus)
        .with_dtmf(!a.tuning.no_dtmf)
        .with_cw(!a.tuning.no_cw)
        .with_retention(a.tuning.retention())?;
    let (tx, writer) = recorder.spawn(64);
    let outputs = outputs::Outputs::new(tx, None, false);

    // Reader thread: file I/O and sample conversion overlap with DSP.
    let (rtx, rrx) = std::sync::mpsc::sync_channel::<Vec<Complex32>>(4);
    let reader =
        std::thread::Builder::new()
            .name("reader".into())
            .spawn(move || -> Result<()> {
                let mut src = src;
                loop {
                    let mut buf = vec![Complex32::default(); 1 << 18];
                    let k = src.read(&mut buf)?;
                    if k == 0 {
                        return Ok(());
                    }
                    buf.truncate(k);
                    if rtx.send(buf).is_err() {
                        return Ok(());
                    }
                }
            })?;

    let started = Instant::now();
    let mut out: Vec<Output> = Vec::new();
    for chunk in rrx {
        scanner.push(&chunk, &mut out);
        outputs.send(&mut out)?;
    }
    scanner.finish(&mut out);
    outputs.send(&mut out)?;
    drop(outputs);
    reader.join().expect("reader thread panicked")?;
    let rec = writer.join().expect("recorder thread panicked")?;
    let elapsed = started.elapsed().as_secs_f64();
    let stats = scanner.stats();
    let secs = stats.samples as f64 / info.sample_rate;

    let index = scanner_store::Index::open(&a.tuning.out.join("index.sqlite"))?;
    let mut ours = Vec::new();
    for id in &rec.rows {
        ours.extend(index.get(*id)?);
    }
    ours.sort_by_key(|r| (r.start_ns, r.id));
    let t0_ns = scanner_core::clock::unix_ns(t0);
    if a.json {
        let txs: Vec<serde_json::Value> = ours
            .iter()
            .map(|r| {
                serde_json::json!({
                    "freq_hz": r.freq_hz,
                    "channel": r.channel,
                    "origin": r.origin,
                    "start_s": (r.start_ns - t0_ns) as f64 / 1e9,
                    "audio_s": r.audio_secs,
                    "signal_s": r.signal_secs,
                    "peak_snr_db": r.peak_snr_db,
                    "mean_snr_db": r.mean_snr_db,
                    "dtmf": r.dtmf,
                    "cw": r.cw.as_ref().map(|c| &c.text),
                    "wav": a.tuning.out.join(&r.wav_path),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::json!({
                "input_s": secs,
                "elapsed_s": elapsed,
                "realtime_factor": secs / elapsed,
                "blocks": stats.blocks,
                "opened": stats.opened,
                "recorded": stats.recorded,
                "discarded_short": stats.discarded_short,
                "discarded_silent": stats.discarded_silent,
                "discarded_digital": stats.discarded_digital,
                "calls": stats.calls,
                "spurs": stats.spurs,
                "packets": stats.packets,
                "ft8": stats.ft8,
                "not_recorded": stats.not_recorded,
                "duplicates": stats.duplicates,
                "max_concurrent": stats.max_concurrent,
                "transmissions": txs,
            })
        );
    } else {
        println!(
            "{:>14} {:>9} {:>8} {:>8} {:>7}  file",
            "frequency", "start s", "signal s", "audio s", "SNR dB"
        );
        for r in &ours {
            println!(
                "{:>14} {:>9.2} {:>8.2} {:>8.2} {:>7.1}  {}",
                Hz(r.freq_hz).to_string(),
                (r.start_ns - t0_ns) as f64 / 1e9,
                r.signal_secs.unwrap_or(0.0),
                r.audio_secs.unwrap_or(0.0),
                r.peak_snr_db.unwrap_or(0.0),
                r.wav_path
            );
            if let Some(d) = &r.dtmf {
                println!("{:>14} DTMF {d}", "");
            }
            if let Some(c) = &r.cw {
                println!("{:>14} CW {}", "", c.text);
            }
        }
        println!(
            "{} transmissions ({} opened, {} too short, {} not recorded, {} turned out digital, {} digital calls, {} packets, {} FT8 messages), {:.1} s of audio, {:.1} MB WAV, {:.1} MB Opus",
            rec.files,
            stats.opened,
            stats.discarded_short + stats.discarded_silent,
            stats.not_recorded,
            stats.discarded_digital,
            stats.calls,
            stats.packets,
            stats.ft8,
            rec.audio_secs,
            rec.bytes as f64 / 1e6,
            rec.opus_bytes as f64 / 1e6
        );
        println!(
            "{:.1} s of IQ in {:.2} s ({:.1}x realtime), up to {} channels at once",
            secs,
            elapsed,
            secs / elapsed,
            stats.max_concurrent
        );
    }
    Ok(())
}
