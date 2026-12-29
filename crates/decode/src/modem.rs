//! The programs that read VARA FM and Modem73, each a process of its own.
//! Both take 16-bit audio at 48 kHz.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Sample rate of the audio the programs take.
pub const RATE: u32 = 48_000;

/// Where the programs are; without one, its mode isn't read.
#[derive(Debug, Clone)]
pub struct Programs {
    /// `tools/decode/vara-decode` of this repository.
    pub vara: Option<PathBuf>,
    /// <https://github.com/RFnexus/modem73>.
    pub modem73: Option<PathBuf>,
    /// How many times faster than it was sent Modem73 gets its audio. It
    /// takes audio as from a sound card and drops what it has no time for.
    pub modem73_speed: f64,
}

impl Default for Programs {
    fn default() -> Self {
        Programs {
            vara: None,
            modem73: None,
            modem73_speed: 2.0,
        }
    }
}

/// Ends the program when dropped, however that comes about.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(program: &Path, set: impl FnOnce(&mut Command)) -> Result<Running, String> {
    let mut c = Command::new(program);
    set(&mut c);
    c.spawn()
        .map(Running)
        .map_err(|e| format!("starting {}: {e}", program.display()))
}

/// Audio, given to a function piece by piece.
pub type Feed<'a> = dyn Fn(&mut dyn FnMut(&[i16]) -> io::Result<()>) -> Result<(), String> + 'a;

fn bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// Everything `vara-decode` reads, as its lines of JSON. `undo` has it turn
/// up the high tones the receiver turned down.
pub fn vara(program: &Path, feed: &Feed, undo: bool) -> Result<Vec<serde_json::Value>, String> {
    let mut p = start(program, |c| {
        c.stdin(Stdio::piped()).stdout(Stdio::piped());
        if undo {
            c.arg("--undo-deemphasis");
        }
    })?;
    let (Some(mut to), Some(from)) = (p.0.stdin.take(), p.0.stdout.take()) else {
        return Err("vara-decode has no input or output".into());
    };
    // It prints only once it has everything, so this can't block it.
    feed(&mut |s| to.write_all(&bytes(s)))?;
    drop(to);
    let mut lines = Vec::new();
    for l in BufReader::new(from).lines() {
        let l = l.map_err(|e| format!("reading from vara-decode: {e}"))?;
        lines.push(serde_json::from_str(&l).map_err(|e| format!("vara-decode said {l:?}: {e}"))?);
    }
    let end = p.0.wait().map_err(|e| e.to_string())?;
    if !end.success() {
        return Err(format!("vara-decode ended with {end}"));
    }
    Ok(lines)
}

/// The frames Modem73 reads, and about where in the audio each one ended
/// (samples).
pub fn modem73(
    program: &Path,
    speed: f64,
    feed: &Feed,
    stop: &AtomicBool,
) -> Result<Vec<(u64, Vec<u8>)>, String> {
    let net = |e: io::Error| format!("Modem73's connection: {e}");
    let sound = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(net)?;
    sound.set_nonblocking(true).map_err(net)?;
    let kiss_port = {
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(net)?;
        free.local_addr().map_err(net)?.port()
    };
    let sound_port = sound.local_addr().map_err(net)?.port();
    let mut p = start(program, |c| {
        // The call is a placeholder: nothing is ever sent.
        c.args(["--headless", "--config", "/nonexistent", "-c", "N0CAL"])
            .args(["-d", &format!("tcp:127.0.0.1:{sound_port}")])
            .args(["-p", &kiss_port.to_string(), "--bind", "127.0.0.1"])
            .args(["--control-port", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    })?;
    let give_up = Instant::now() + Duration::from_secs(20);
    let mut wait = |what: &str| -> Result<(), String> {
        if let Ok(Some(end)) = p.0.try_wait() {
            return Err(format!("Modem73 ended with {end}"));
        }
        if Instant::now() > give_up || stop.load(Ordering::Relaxed) {
            return Err(format!("Modem73 didn't {what}"));
        }
        std::thread::sleep(Duration::from_millis(50));
        Ok(())
    };
    let mut to = loop {
        match sound.accept() {
            Ok((s, _)) => break s,
            Err(_) => wait("ask for audio")?,
        }
    };
    let kiss = loop {
        match TcpStream::connect((Ipv4Addr::LOCALHOST, kiss_port)) {
            Ok(s) => break s,
            Err(_) => wait("open its KISS port")?,
        }
    };
    to.set_nonblocking(false).map_err(net)?;
    // What it would send, silence.
    let mut unused = to.try_clone().map_err(net)?;
    let drain = std::thread::spawn(move || io::copy(&mut unused, &mut io::sink()));
    let sent = Arc::new(AtomicU64::new(0));
    let frames = Arc::new(Mutex::new(Vec::new()));
    let reader = {
        let (sent, frames) = (sent.clone(), frames.clone());
        let mut kiss = kiss.try_clone().map_err(net)?;
        std::thread::spawn(move || {
            let mut buf = [0; 4096];
            let mut k = Kiss::default();
            while let Ok(n @ 1..) = kiss.read(&mut buf) {
                let at = sent.load(Ordering::Relaxed);
                let mut f = frames.lock().unwrap_or_else(|e| e.into_inner());
                f.extend(k.read(&buf[..n]).into_iter().map(|b| (at, b)));
            }
        })
    };
    let started = Instant::now();
    let mut give = |s: &[i16]| -> io::Result<()> {
        for s in s.chunks(RATE as usize / 50) {
            if stop.load(Ordering::Relaxed) {
                return Err(io::Error::other("stopped"));
            }
            to.write_all(&bytes(s))?;
            let n = sent.fetch_add(s.len() as u64, Ordering::Relaxed) + s.len() as u64;
            let due = Duration::from_secs_f64(n as f64 / RATE as f64 / speed);
            std::thread::sleep(due.saturating_sub(started.elapsed()));
        }
        Ok(())
    };
    let mut r = feed(&mut give);
    // Its receiver may be a little behind, and ends a frame on what follows.
    let end = Instant::now();
    while r.is_ok() && end.elapsed() < Duration::from_secs(3) {
        r = give(&[0; RATE as usize / 5]).map_err(|e| e.to_string());
    }
    drop(p);
    let _ = kiss.shutdown(std::net::Shutdown::Both);
    let _ = to.shutdown(std::net::Shutdown::Both);
    let _ = reader.join();
    let _ = drain.join();
    r?;
    let frames = std::mem::take(&mut *frames.lock().unwrap_or_else(|e| e.into_inner()));
    Ok(frames)
}

/// Takes KISS apart into the frames received.
#[derive(Debug, Default)]
struct Kiss {
    frame: Vec<u8>,
    escaped: bool,
}

impl Kiss {
    fn read(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for &b in data {
            match (b, std::mem::take(&mut self.escaped)) {
                (0xc0, _) => {
                    let f = std::mem::take(&mut self.frame);
                    // Command 0, on whichever port: a frame.
                    if f.len() > 1 && f[0] & 0x0f == 0 {
                        out.push(f[1..].to_vec());
                    }
                }
                (0xdb, false) => self.escaped = true,
                (0xdc, true) => self.frame.push(0xc0),
                (0xdd, true) => self.frame.push(0xdb),
                (b, _) => self.frame.push(b),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kiss_frames_come_apart() {
        let mut k = Kiss::default();
        assert_eq!(k.read(&[0xc0, 0xc0, 0, 1, 0xdb]), Vec::<Vec<u8>>::new());
        assert_eq!(
            k.read(&[0xdc, 0xdb, 0xdd, 2, 0xc0, 0x06, 9, 0xc0, 0x10, 7, 0xc0]),
            [vec![1, 0xc0, 0xdb, 2], vec![7]]
        );
    }
}
