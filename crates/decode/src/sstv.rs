//! SSTV pictures, with the `slowrx` library: PD 120/180/240, Robot
//! 24/36/72, Scottie 1/2/DX and Martin 1/2. A picture starts with a code
//! that names its mode; one whose start was missed, or that is in several
//! recordings, is left to [`crate::lines`].

use crate::Found;
use crate::level::steadiness;
use slowrx::{SstvDecoder, SstvEvent, SstvImage, SstvMode};

/// Rate of the sample counts in `slowrx`'s events.
const WORKING_RATE: f64 = 11_025.0;
/// Length of the start code before a picture (s).
const CODE_SECS: f64 = 0.94;
/// Share of the picture's time with a steady level (see [`steadiness`]);
/// below, something in speech passed for a start code. Voice recordings
/// reach 0.89, pictures were at 1.00.
const STEADY: f64 = 0.93;
/// Least of a picture that is cut short to keep it.
const PART: f64 = 0.15;

/// Decode the pictures in a recording.
pub fn decode(samples: &[f32], rate: u32) -> Result<Vec<Found>, String> {
    let mut decoder = SstvDecoder::new(rate).map_err(|e| e.to_string())?;
    let mut found = Vec::new();
    // The picture being received: its mode, and where its start code began.
    let mut open: Option<(SstvMode, usize)> = None;
    let step = rate as usize / 4;
    let mut hear = |chunk: &[f32], open: &mut Option<(SstvMode, usize)>| {
        for e in decoder.process(chunk) {
            match e {
                SstvEvent::VisDetected {
                    mode,
                    sample_offset,
                    ..
                } => {
                    let start = sample_offset as f64 / WORKING_RATE - CODE_SECS;
                    let start = (start.max(0.0) * rate as f64) as usize;
                    *open = Some((mode, start.min(samples.len())));
                }
                SstvEvent::ImageComplete { image, .. } => {
                    if let Some((_, start)) = open.take() {
                        found.extend(picture(&image, samples, start, rate));
                    }
                }
                _ => {}
            }
        }
    };
    for chunk in samples.chunks(step) {
        hear(chunk, &mut open);
    }
    // The decoder reads a picture once it has all of its time: give one that
    // was cut short the rest as silence.
    let quiet = vec![0.0; step];
    let mut left = open.map_or(0.0, |(mode, _)| secs(mode)) + 2.0;
    while open.is_some() && left > 0.0 {
        hear(&quiet, &mut open);
        left -= 0.25;
    }
    Ok(found)
}

/// How long a picture takes, without its start code.
fn secs(mode: SstvMode) -> f64 {
    let spec = slowrx::for_mode(mode);
    // A PD line carries two lines of the picture.
    let two = matches!(mode, SstvMode::Pd120 | SstvMode::Pd180 | SstvMode::Pd240);
    spec.line_seconds * spec.image_lines as f64 / if two { 2.0 } else { 1.0 }
}

/// The picture whose start code began at `start`, if it was one.
fn picture(image: &SstvImage, samples: &[f32], start: usize, rate: u32) -> Option<Found> {
    let r = rate as f64;
    let whole = secs(image.mode);
    let end = samples
        .len()
        .min(start + ((whole + CODE_SECS) * r) as usize);
    let sent = &samples[start..end];
    let sent = &sent[..sent.iter().rposition(|&v| v != 0.0)? + 1];
    let share = ((sent.len() as f64 / r - CODE_SECS) / whole).clamp(0.0, 1.0);
    // A tail short of a line is only rounding.
    let missing = ((1.0 - share) * image.height as f64) as u32;
    let lines = image.height - if missing <= 2 { 0 } else { missing };
    let (steady, _) = steadiness(sent, rate);
    if steady < STEADY || share < PART {
        return None;
    }
    let name = slowrx::for_mode(image.mode).name.replace("PD-", "PD ");
    Some(Found {
        kind: "picture",
        mode: format!("SSTV {name}"),
        start: start as f64 / r,
        end: (start + sent.len()) as f64 / r,
        text: None,
        detail: serde_json::json!({
            "width": image.width,
            "height": image.height,
            "lines": lines,
        }),
        picture: Some(png(&pixels(image, lines), image.width, image.height)?),
    })
}

/// The pixels of `image`; lines from `lines` on, never received, are grey.
fn pixels(image: &SstvImage, lines: u32) -> Vec<u8> {
    let known = (lines * image.width) as usize;
    let rows = image.pixels.iter().enumerate();
    rows.flat_map(|(i, p)| if i < known { *p } else { [96; 3] })
        .collect()
}

/// A picture as a PNG file.
pub(crate) fn png(rgb: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, width, height);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().ok()?.write_image_data(rgb).ok()?;
    Some(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use slowrx::__test_support as sim;

    /// A Robot 36 picture (red over blue) at 8 kHz, as the scanner records
    /// it, `lead` seconds in.
    pub fn robot36(lead: f64) -> Vec<f32> {
        let ycrcb: Vec<[u8; 3]> = (0..240 * 320)
            .map(|i| {
                if i < 120 * 320 {
                    [81, 240, 90]
                } else {
                    [41, 110, 240]
                }
            })
            .collect();
        let mut x = sim::vis::synth_vis(0x08, lead);
        x.extend(sim::mode_robot::encode_robot(SstvMode::Robot36, &ycrcb));
        // 11025 Hz to 8 kHz.
        let mut out = Vec::new();
        let mut r = scanner_core::dsp::Resampler::new(WORKING_RATE, 8000.0, 3400.0, 600.0);
        r.process(&x, &mut out);
        out.iter().map(|v| v * 0.3).collect()
    }

    fn size(f: &Found) -> (u32, u32, Vec<u8>) {
        let d = png::Decoder::new(std::io::Cursor::new(f.picture.as_ref().unwrap()));
        let mut r = d.read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let i = r.next_frame(&mut buf).unwrap();
        (i.width, i.height, buf)
    }

    #[test]
    fn a_picture_is_read_from_a_recording() {
        let x = robot36(2.0);
        let found = decode(&x, 8000).unwrap();
        assert_eq!(found.len(), 1);
        let f = &found[0];
        assert_eq!((f.kind, f.mode.as_str()), ("picture", "SSTV Robot 36"));
        // (The simulated start code lacks the first 0.3 s of a real one.)
        assert!((f.start - 2.0).abs() < 0.4, "{}", f.start);
        assert!((f.end - f.start - 37.0).abs() < 1.2, "{}", f.end);
        assert_eq!(f.detail["lines"], 240);
        let (w, h, rgb) = size(f);
        assert_eq!((w, h), (320, 240));
        let at = |x: usize, y: usize| &rgb[(y * 320 + x) * 3..][..3];
        assert!(
            at(160, 60)[0] > 180 && at(160, 60)[2] < 90,
            "{:?}",
            at(160, 60)
        );
        assert!(
            at(160, 180)[2] > 180 && at(160, 180)[0] < 90,
            "{:?}",
            at(160, 180)
        );
    }

    #[test]
    fn a_picture_cut_short_is_kept_as_far_as_it_goes() {
        let mut x = robot36(0.5);
        x.truncate(8000 * 20);
        let found = decode(&x, 8000).unwrap();
        assert_eq!(found.len(), 1);
        let lines = found[0].detail["lines"].as_u64().unwrap();
        assert!((110..=135).contains(&lines), "{lines} lines");
        let (_, h, rgb) = size(&found[0]);
        assert_eq!(h, 240);
        assert_eq!(rgb[rgb.len() - 3..], [96, 96, 96]);
        // The first seconds alone are no picture.
        x.truncate(8000 * 4);
        assert_eq!(decode(&x, 8000).unwrap(), []);
    }

    #[test]
    fn speech_after_a_start_code_is_no_picture() {
        let mut x = robot36(0.5);
        for (i, v) in x.iter_mut().enumerate().skip(8000 * 2) {
            if i / 1200 % 2 == 0 {
                *v *= 0.05;
            }
        }
        assert_eq!(decode(&x, 8000).unwrap(), []);
    }
}
