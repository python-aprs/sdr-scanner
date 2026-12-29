"""Run Dire Wolf as a packet modem on an AllStarLink node, over chan_usrp.

    winlink-modem --direwolf-conf /etc/winlink-gw/direwolf.conf

The node has a USRP channel (``rxchannel = USRP/127.0.0.1:34001:32001``):
app_rpt sends it what the node hears as UDP packets of 20 ms of 8 kHz audio,
and transmits what comes back. This process sits on the other end:

- Node to Dire Wolf: it feeds Dire Wolf's stdin a steady 24 kHz stream, the
  node's audio upsampled while it sends some and silence when it doesn't,
  so Dire Wolf's clock never stalls. (Dire Wolf decodes a little better at
  24 kHz than straight at 8 kHz.)
- Dire Wolf to node: Dire Wolf plays its transmissions into an ALSA "file"
  device over the null device, so they land in a FIFO at once. This reads
  the FIFO, downsamples to 8 kHz and sends it to the node in real time,
  20 ms a packet. chan_usrp keys the link while packets arrive and unkeys
  80 ms after they stop, so Dire Wolf needs no PTT.

Dire Wolf can't tell when the radio is really busy: it thinks each of its
transmissions is over the moment it's written, and when half duplex it
stops listening for as long as it thinks it's transmitting. So Dire Wolf
runs with FULLDUP ON, and this does the carrier sense instead: app_rpt only
sends audio while the node hears a signal, so a transmission waits until
the node has been quiet for --clear seconds plus a random slot, then plays
in full.

Dire Wolf's KISS port then carries the frames, to rms3's rms-gateway.

With --audio-listen it runs another modem instead: see tcpmodem.py.
"""

from __future__ import annotations

import argparse
import collections
import fcntl
import logging
import os
import random
import select
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

import numpy as np

log = logging.getLogger("winlink_gw.modem")

NODE_RATE = 8000
FRAME = 160  # samples per USRP packet: 20 ms
TICK = FRAME / NODE_RATE
HEADER = struct.Struct(">4sIIIIIII")  # eye, seq, memory, keyup, talkgroup, type, mpxid, reserved
USRP_VOICE = 0
F_SETPIPE_SZ = 1031
# Packets of node audio held back to smooth out jitter; more are dropped.
MAX_RX_QUEUE = 500  # 10 s: only bounds memory if Dire Wolf stalls

ASOUNDRC = """\
pcm.winlink_tx {{
    type file
    slave.pcm "null"
    file "{fifo}"
    format "raw"
}}
"""


def lowpass(taps: int, cutoff: float, rate: float, gain: float) -> np.ndarray:
    n = np.arange(taps) - (taps - 1) / 2
    h = np.sinc(2 * cutoff / rate * n) * np.hamming(taps)
    return h * (gain / h.sum())


class Resampler:
    """Integer up- or downsampling with a windowed-sinc FIR, across calls."""

    def __init__(self, up: int = 1, down: int = 1, taps: int = 63, cutoff: float = 3700.0):
        self.up, self.down = up, down
        self.h = lowpass(taps, cutoff, NODE_RATE * max(up, down), up)
        self.state = np.zeros(taps - 1)

    def __call__(self, x: np.ndarray) -> np.ndarray:
        """x's length must be a multiple of `down`."""
        x = x.astype(np.float64)
        if self.up > 1:
            z = np.zeros(len(x) * self.up)
            z[:: self.up] = x
            x = z
        buf = np.concatenate([self.state, x])
        self.state = buf[len(buf) - len(self.state) :]
        y = np.convolve(buf, self.h, "valid")
        if self.down > 1:
            y = y[:: self.down]
        return y


def to_int16(y: np.ndarray) -> np.ndarray:
    return np.clip(np.round(y), -32768, 32767).astype("<i2")


class Modem:
    def __init__(self, args: argparse.Namespace) -> None:
        self.args = args
        self.ratio = args.rate // NODE_RATE
        self.up = Resampler(up=self.ratio)
        self.down = Resampler(down=self.ratio)
        self.rx: collections.deque[bytes] = collections.deque()
        self.tx: collections.deque[bytes] = collections.deque()
        self.tx_pending = b""
        self.seq = 0
        self.keyed = False
        self.last_heard = 0.0
        self.clear_at: float | None = None
        self.rng = random.Random()
        self.fifo_lock = threading.Lock()
        self.fifo_data: list[bytes] = []
        self.rx_packets = self.tx_packets = 0
        self.burst_frames = 0  # the burst being heard now, for the log
        self.burst_peak = 0
        self.burst_sq = 0.0
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        host, _, port = args.listen.rpartition(":")
        self.sock.bind((host or "127.0.0.1", int(port)))
        self.sock.setblocking(False)
        host, _, port = args.node.rpartition(":")
        self.node = (host or "127.0.0.1", int(port))
        self.feed = None
        self.tx_end = 0.0
        if args.rx_feed:
            self.feed = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            host, _, port = args.rx_feed.rpartition(":")
            self.feed.bind((host or "127.0.0.1", int(port)))
            self.feed.setblocking(False)

    # ---- node to Dire Wolf ----

    def read_node(self) -> None:
        while True:
            try:
                pkt = self.sock.recv(2048)
            except BlockingIOError:
                return
            if len(pkt) < HEADER.size or pkt[:4] != b"USRP":
                continue
            *_, kind, _mpxid, _reserved = HEADER.unpack_from(pkt)
            audio = pkt[HEADER.size :]
            if kind != USRP_VOICE or len(audio) != FRAME * 2:
                continue  # an unkey, or text
            self.rx_packets += 1
            if self.feed is None:
                self.hear(audio)

    def read_feed(self) -> None:
        """Receive audio from scanner-feed.py (the node's outstream: raw
        8 kHz s16le, all the time). Unlike audio over the 41759-1998 link, it
        isn't cut off when the node's squelch closes. It also carries our
        own transmissions, which are dropped here."""
        while True:
            try:
                audio = self.feed.recv(8192)
            except BlockingIOError:
                return
            audio = audio[: len(audio) & ~1]
            if not audio or self.keyed or time.monotonic() - self.tx_end < self.args.echo:
                continue
            x = np.frombuffer(audio, "<i2")
            if np.abs(x).max() < self.args.feed_squelch:
                self.rx.append(audio)  # silence: keep Dire Wolf's clock going
                continue
            self.hear(audio)

    def hear(self, audio: bytes) -> None:
        self.last_heard = time.monotonic()
        x = np.frombuffer(audio, "<i2").astype(np.float64)
        self.burst_frames += len(x) / FRAME
        self.burst_peak = max(self.burst_peak, int(np.abs(x).max()))
        self.burst_sq += float(np.dot(x, x))
        self.rx.append(audio)
        while len(self.rx) > MAX_RX_QUEUE:
            self.rx.popleft()

    def log_burst(self, now: float) -> None:
        """Log each burst heard from the node once it ends: whether audio
        arrives at all, and at what level, is the first question on air."""
        if not self.burst_frames or now - self.last_heard < 0.5:
            return
        rms = (self.burst_sq / (self.burst_frames * FRAME)) ** 0.5
        src = "the feed" if self.feed else "the node"
        log.info(
            "heard %d ms from %s: peak %d, rms %d (of 32767, before --rx-gain %g)",
            round(self.burst_frames * 20),
            src,
            self.burst_peak,
            rms,
            self.args.rx_gain,
        )
        self.burst_frames = self.burst_peak = 0
        self.burst_sq = 0.0

    def feed_direwolf(self, stdin) -> None:
        # Hand Dire Wolf everything that has arrived. Asterisk's frames come
        # in bursts and our ticks slip when the Pi is busy; pacing them one
        # per tick through a short queue dropped audio mid-frame. Dire Wolf
        # doesn't care about timing, only that no samples are lost; silence
        # fills the gaps so it keeps clocking out the end of each frame.
        if self.rx:
            buf = b"".join(self.rx)
            self.rx.clear()
            x = np.frombuffer(buf, "<i2") * self.args.rx_gain
        else:
            x = np.zeros(FRAME)
        stdin.write(to_int16(self.up(x)).tobytes())
        stdin.flush()

    # ---- Dire Wolf to node ----

    def drain_fifo(self, fd: int) -> None:
        """Read Dire Wolf's transmit audio as fast as it comes (a thread).

        The ALSA file plugin drops what doesn't fit in the pipe, and a burst
        of frames is far more than the pipe holds, so this must keep it empty.
        """
        while True:
            try:
                b = os.read(fd, 65536)
            except OSError:
                return
            if b:
                with self.fifo_lock:
                    self.fifo_data.append(b)
            else:
                time.sleep(0.01)  # no writer yet

    def take_tx_audio(self) -> None:
        with self.fifo_lock:
            chunks, self.fifo_data = self.fifo_data, []
        if not chunks:
            return
        data = self.tx_pending + b"".join(chunks)
        step = 2 * self.ratio
        usable = len(data) - len(data) % step
        self.tx_pending = data[usable:]
        y = self.down(np.frombuffer(data[:usable], "<i2")) * self.args.tx_gain
        pcm = to_int16(y).tobytes()
        for i in range(0, len(pcm), FRAME * 2):
            frame = pcm[i : i + FRAME * 2]
            self.tx.append(frame.ljust(FRAME * 2, b"\0"))

    def channel_clear(self, now: float) -> bool:
        """Whether a transmission may start: the node has heard nothing for
        `clear` seconds, then a random 0-3 slots more (p-persistence)."""
        if now - self.last_heard < self.args.clear:
            self.clear_at = None
            return False
        if self.clear_at is None:
            self.clear_at = now + self.rng.randrange(4) * self.args.slot
        return now >= self.clear_at

    def send_node(self) -> None:
        now = time.monotonic()
        if self.tx:
            if not self.keyed:
                if not self.channel_clear(now):
                    return
                log.debug("transmit start (%d ms queued)", len(self.tx) * 20)
                self.clear_at = None
            self.keyed = True
            audio = self.tx.popleft()
            self._send(1, audio)
            self.tx_packets += 1
        elif self.keyed:
            log.debug("transmit end")
            self.keyed = False
            self.tx_end = now
            self._send(0, b"")

    def _send(self, keyup: int, audio: bytes) -> None:
        hdr = HEADER.pack(b"USRP", self.seq, 0, keyup, 0, USRP_VOICE, 0, 0)
        self.seq = (self.seq + 1) & 0xFFFFFFFF
        try:
            self.sock.sendto(hdr + audio, self.node)
        except OSError as e:
            log.warning("send to node: %s", e)

    # ---- main loop ----

    def run(self) -> int:
        with tempfile.TemporaryDirectory(prefix="winlink-modem-") as d:
            fifo = os.path.join(d, "tx.fifo")
            os.mkfifo(fifo)
            fd = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
            os.set_blocking(fd, True)
            try:
                fcntl.fcntl(fd, F_SETPIPE_SZ, 1 << 20)
            except OSError:
                pass  # the reader thread keeps up anyway
            threading.Thread(target=self.drain_fifo, args=(fd,), daemon=True).start()
            asoundrc = os.path.join(d, "asoundrc")
            with open(asoundrc, "w") as f:
                f.write(ASOUNDRC.format(fifo=fifo))
            env = dict(os.environ)
            env["ALSA_CONFIG_PATH"] = f"{self.args.alsa_conf}:{asoundrc}"
            cmd = [self.args.direwolf, "-c", self.args.direwolf_conf, "-t", "0", "-q", "d"]
            log.info("starting %s", " ".join(cmd))
            dw = subprocess.Popen(cmd, stdin=subprocess.PIPE, env=env)
            try:
                return self._loop(dw, fd)
            finally:
                if dw.poll() is None:
                    dw.terminate()
                    try:
                        dw.wait(5)
                    except subprocess.TimeoutExpired:
                        dw.kill()
                os.close(fd)  # ends drain_fifo

    def _loop(self, dw: subprocess.Popen, fd: int) -> int:
        stop = False

        def on_signal(*_):
            nonlocal stop
            stop = True

        signal.signal(signal.SIGTERM, on_signal)
        signal.signal(signal.SIGINT, on_signal)
        next_tick = time.monotonic()
        last_report = next_tick
        while not stop:
            if dw.poll() is not None:
                log.error("direwolf exited with %s", dw.returncode)
                return 1
            wait = max(0.0, next_tick - time.monotonic())
            socks = [self.sock] + ([self.feed] if self.feed else [])
            select.select(socks, [], [], wait)
            self.read_node()
            if self.feed:
                self.read_feed()
            now = time.monotonic()
            if now < next_tick:
                continue
            # Behind by more than a few ticks (the Pi was busy): skip ahead
            # rather than burst.
            if now - next_tick > 5 * TICK:
                next_tick = now
            next_tick += TICK
            self.log_burst(now)
            self.take_tx_audio()
            self.send_node()
            try:
                self.feed_direwolf(dw.stdin)
            except BrokenPipeError:
                log.error("direwolf closed its input")
                return 1
            if now - last_report > 600:
                last_report = now
                log.info("node audio in %d packets, out %d", self.rx_packets, self.tx_packets)
        return 0


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(prog="winlink-modem", description=__doc__.split("\n\n")[0])
    p.add_argument(
        "--direwolf-conf", help="run Dire Wolf with this config (ADEVICE stdin winlink_tx)"
    )
    p.add_argument(
        "--audio-listen",
        metavar="HOST:PORT",
        help="instead of Dire Wolf, run the modem given after --, which takes 48 kHz audio "
        "from this TCP address (modem73, xara)",
    )
    p.add_argument("--rx-buffer", type=float, default=0.14, help="TCP modem: seconds of delay")
    p.add_argument("--tx-lead", type=float, default=0.1, help="TCP modem: silence before audio")
    p.add_argument("--tx-tail", type=float, default=0.2, help="TCP modem: silence after audio")
    p.add_argument(
        "--cw-id",
        metavar="CALL",
        help="TCP modem: identify in CW after a session, and every 9 minutes in a long one",
    )
    p.add_argument("--direwolf", default="direwolf")
    p.add_argument("--rate", type=int, default=24000, help="Dire Wolf's ARATE, a multiple of 8000")
    p.add_argument("--listen", default="127.0.0.1:34001", help="UDP address the node sends to")
    p.add_argument(
        "--node", default="127.0.0.1:32001", help="UDP address of the node's USRP channel"
    )
    p.add_argument(
        "--rx-feed",
        metavar="HOST:PORT",
        help="take receive audio from scanner-feed.py on this UDP address instead of the link",
    )
    p.add_argument("--feed-squelch", type=int, default=200, help="feed peak below this is silence")
    p.add_argument(
        "--echo",
        type=float,
        default=0.3,
        help="seconds after transmitting to ignore the feed (our own audio, the node's tail)",
    )
    p.add_argument("--rx-gain", type=float, default=1.0, help="scale node audio into Dire Wolf")
    p.add_argument("--tx-gain", type=float, default=1.0, help="scale Dire Wolf audio to the node")
    p.add_argument("--clear", type=float, default=0.2, help="seconds of quiet before transmitting")
    p.add_argument("--slot", type=float, default=0.1, help="random backoff slot, seconds")
    p.add_argument("--alsa-conf", default="/usr/share/alsa/alsa.conf")
    p.add_argument("-v", "--verbose", action="store_true")
    p.add_argument("command", nargs="*", help="the modem to run with --audio-listen, after --")
    args = p.parse_args(argv)
    if bool(args.direwolf_conf) == bool(args.audio_listen):
        p.error("give either --direwolf-conf or --audio-listen")
    if bool(args.command) != bool(args.audio_listen):
        p.error("--audio-listen goes with a modem command after --")
    if args.cw_id and not args.audio_listen:
        p.error("--cw-id goes with --audio-listen")
    if args.rate % NODE_RATE:
        p.error("--rate must be a multiple of 8000")
    return args


def main(argv: list[str] | None = None) -> None:
    args = parse_args(argv)
    logging.basicConfig(
        level=logging.DEBUG if args.verbose else logging.INFO,
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
    )
    if args.audio_listen:
        from .tcpmodem import TcpModem

        sys.exit(TcpModem(args).run())
    sys.exit(Modem(args).run())


if __name__ == "__main__":
    main()
