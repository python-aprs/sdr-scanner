//! Stage timings for the scanning pipeline at 10 MS/s (PLAN.md 4.5).
//!
//!     cargo bench -p scanner-core --bench pipeline
//!
//! Reports nanoseconds per input sample and the share of one core needed at
//! 10 MS/s for: the forward FFT (analyzer), the detector, and one channel
//! of each demodulator (extraction included).

use num_complex::Complex32;
use scanner_core::channelizer::{Analyzer, BankParams, Block, FilterBank};
use scanner_core::config::{Mode, Slot, SlotOrigin};
use scanner_core::demod::{
    AfskPacket, AutoDetect, Demod, DmrVoice, DstarVoice, Input, NbfmVoice, YsfVoice,
};
use scanner_core::detector::{Detector, DetectorParams};
use scanner_core::scanner::ScannerConfig;
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let fs = 10e6;
    let p = BankParams::for_rate(fs);
    let secs = 3.0;
    let n = (fs * secs) as usize;
    let mut seed = 1u64;
    let x: Vec<Complex32> = (0..n)
        .map(|_| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            Complex32::new(
                (seed >> 40) as f32 / 1.6e7 - 0.5,
                (seed >> 16 & 0xffffff) as f32 / 1.6e7 - 0.5,
            )
        })
        .collect();

    // Forward FFT.
    let mut an = Analyzer::new(p);
    let mut blocks: Vec<Block> = Vec::new();
    let t = Instant::now();
    an.push(&x, || None, |b| blocks.push(b));
    let fft_s = t.elapsed().as_secs_f64();

    // Detector over the 2 m channel plan (161 grid slots).
    let plan: Vec<Slot> = (0..=160)
        .map(|k| Slot {
            freq: 144e6 + k as f64 * 25e3,
            bandwidth: 16e3,
            deviation: 5e3,
            mode: Mode::Nbfm,
            priority: false,
            locked_out: false,
            record: true,
            transcribe: false,
            wide_audio: false,
            decode: true,
            name: None,
            origin: SlotOrigin::Grid,
            pair: None,
            sites: Vec::new(),
        })
        .collect();
    let mut det = Detector::new(DetectorParams::default(), p, 146e6, &plan);
    let mut ev = Vec::new();
    let t = Instant::now();
    for b in &blocks {
        det.update(b, &mut ev);
    }
    let det_s = t.elapsed().as_secs_f64();

    // One channel per demodulator, extraction included: what a channel
    // costs while it is open (on noise, so the digital receivers are
    // searching for sync, their most expensive state).
    let mut bank = FilterBank::new(p, 25_000.0);
    let slot = &plan[50];
    let cfg = ScannerConfig::default();
    let live = ScannerConfig {
        packets_apart: true,
        ..Default::default()
    };
    type Make<'a> = Box<dyn Fn(f64) -> Box<dyn Demod> + 'a>;
    let demods: Vec<(&str, Make)> = vec![
        (
            "NBFM",
            Box::new(|r| Box::new(NbfmVoice::new(slot, r, &cfg))),
        ),
        (
            "auto-detect",
            Box::new(|r| Box::new(AutoDetect::new(slot, r, &cfg))),
        ),
        (
            "auto-detect, packets apart",
            Box::new(|r| Box::new(AutoDetect::new(slot, r, &live))),
        ),
        ("DMR", Box::new(|r| Box::new(DmrVoice::new(r)))),
        ("System Fusion", Box::new(|r| Box::new(YsfVoice::new(r)))),
        ("D-STAR", Box::new(|r| Box::new(DstarVoice::new(r)))),
        ("AFSK1200", Box::new(|r| Box::new(AfskPacket::new(slot, r)))),
    ];
    let mut chains = Vec::new();
    for (name, make) in &demods {
        let mut ex = bank.extractor(312_500.0, 16e3);
        let mut input = Input::new(ex.output_rate());
        let mut d = make(ex.output_rate());
        let mut audio = Vec::new();
        let t = Instant::now();
        for b in &blocks {
            ex.process(b, input.next_block());
            d.process(&mut input, true, &mut audio);
            black_box(d.take_frames());
            black_box(d.take_calls());
            black_box(d.take_packet_audio(2500));
            audio.clear();
        }
        chains.push((*name, t.elapsed().as_secs_f64()));
    }

    let real = blocks.len() as f64 * p.block_secs();
    let show = |name: &str, s: f64| {
        println!(
            "{name:<28} {:>8.2} ns/sample {:>7.1} % of a core at 10 MS/s",
            s / real / fs * 1e9,
            s / real * 100.0
        );
    };
    println!(
        "FFT {} ({:.1} Hz bins), {} blocks, {:.2} s of signal",
        p.n,
        p.bin_hz(),
        blocks.len(),
        real
    );
    show("forward FFT", fft_s);
    show("detector (161 slots)", det_s);
    for (name, s) in &chains {
        show(&format!("one channel: {name}"), *s);
    }
    let auto = chains[1].1;
    println!(
        "estimated cores at 10 MS/s with 8 auto-detect channels: {:.2}",
        (fft_s + det_s + 8.0 * auto) / real
    );
}
