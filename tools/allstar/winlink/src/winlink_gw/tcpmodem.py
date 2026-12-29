"""Run a modem that takes its audio over TCP on an AllStarLink node.

    winlink-modem --audio-listen 127.0.0.1:34004 -- modem73 --headless -d tcp:127.0.0.1:34004 ...
    winlink-modem --audio-listen 127.0.0.1:34004 -- xara --audio tcp --capture 127.0.0.1:34004 ...

modem73 and xara (with deploy/xara-tcp-audio.patch) can trade s16le mono 48 kHz
audio with a TCP server instead of a sound card. The server is this process,
in place of Dire Wolf's pipes, and it sets the pace as a sound card would:
20 ms to the modem on every tick, silence when the node hears nothing, and
as much back.

- What the node hears is held for --rx-buffer seconds first. The feed comes
  in 100 ms pieces, and a gap inside an OFDM frame would lose the frame.
- The modem sends zeros while it isn't transmitting. Anything else keys the
  node, --tx-lead seconds of silence first (the radio is still keying up) and
  --tx-tail after it (app_rpt cuts the end of link audio at unkey).
- These modems listen before they transmit and time their own replies, so
  there is no carrier sense here.
- With --cw-id the callsign goes out in Morse, for a modem that doesn't send
  it often enough by itself: once the modem has been quiet for ID_AFTER
  seconds, and in a session that long every ID_EVERY seconds, right after a
  burst. The other station then has to repeat its answer.
"""

from __future__ import annotations

import argparse
import logging
import select
import signal
import socket
import subprocess
import time

import numpy as np

from .cwid import cw_id
from .modem import FRAME, NODE_RATE, TICK, Modem, Resampler, to_int16

log = logging.getLogger("winlink_gw.modem")

RATE = 48000
RATIO = RATE // NODE_RATE
BLOCK = FRAME * RATIO * 2  # bytes: 20 ms of the modem's audio
FRAME_BYTES = FRAME * 2
SILENCE = b"\0" * FRAME_BYTES
SLACK = 0.1  # s the receive buffer may grow by before quiet audio is skipped
ID_AFTER = 20.0  # s after the last transmission: the session is over
ID_EVERY = 540.0  # s: the rules want 10 minutes at most


class TcpModem(Modem):
    def __init__(self, args: argparse.Namespace) -> None:
        super().__init__(args)
        self.up = Resampler(up=RATIO, taps=255)
        self.down = Resampler(down=RATIO, taps=255)
        self.heard = bytearray()
        self.heard_at = 0.0  # when the oldest audio in an idle buffer came
        self.playing = False
        self.from_modem = bytearray()
        self.sending = False
        self.tail = 0
        self.id_frames: list[bytes] = []
        self.identifying = False
        self.id_owed: float | None = None  # when we first sent something since the last ID
        if args.cw_id:
            pcm = to_int16(cw_id(args.cw_id, NODE_RATE)).tobytes()
            frames = [pcm[i : i + FRAME_BYTES] for i in range(0, len(pcm), FRAME_BYTES)]
            lead, tail = round(args.tx_lead / TICK), round(args.tx_tail / TICK)
            self.id_frames = [SILENCE] * lead
            self.id_frames += [f.ljust(FRAME_BYTES, b"\0") for f in frames]
            self.id_frames += [SILENCE] * tail

    # ---- node to modem ----

    def hear(self, audio: bytes) -> None:
        super().hear(audio)
        self.rx.clear()  # that's Dire Wolf's
        self.push(audio)

    def push(self, audio: bytes) -> None:
        if not self.heard and not self.playing:
            self.heard_at = time.monotonic()
        self.heard += audio

    def read_feed(self) -> None:
        while True:
            try:
                audio = self.feed.recv(8192)
            except BlockingIOError:
                return
            audio = audio[: len(audio) & ~1]
            if not audio:
                continue
            ours = self.keyed or time.monotonic() - self.tx_end < self.args.echo
            if ours or np.abs(np.frombuffer(audio, "<i2").astype(int)).max() < (
                self.args.feed_squelch
            ):
                self.push(bytes(len(audio)))
            else:
                self.hear(audio)

    def next_audio(self, now: float) -> bytes:
        """The 20 ms the modem hears next."""
        if not self.playing:
            if not self.heard or now - self.heard_at < self.args.rx_buffer:
                return SILENCE
            self.playing = True
        most = int((self.args.rx_buffer + SLACK) * NODE_RATE) * 2
        while len(self.heard) > most and not any(self.heard[:FRAME_BYTES]):
            del self.heard[:FRAME_BYTES]  # the node's clock is ahead of ours
        audio = bytes(self.heard[:FRAME_BYTES])
        del self.heard[:FRAME_BYTES]
        if len(audio) < FRAME_BYTES:
            self.playing = False
        return audio.ljust(FRAME_BYTES, b"\0")

    # ---- modem to node ----

    def take_block(self, block: bytes) -> None:
        """20 ms from the modem: part of a transmission, or nothing."""
        x = np.frombuffer(block, "<i2")
        pcm = to_int16(self.down(x) * self.args.tx_gain).tobytes()
        if x.any():
            if not self.sending:
                self.sending = True
                self.tx.extend([SILENCE] * round(self.args.tx_lead / TICK))
            self.tail = round(self.args.tx_tail / TICK)
        elif not self.sending:
            return
        elif self.tail <= 0:
            self.sending = False
            return
        else:
            self.tail -= 1
        self.tx.append(pcm)

    def channel_clear(self, now: float) -> bool:
        return True

    def send_node(self) -> None:
        if self.keyed and not self.tx and self.sending:
            return  # the modem's audio is a little late; it isn't over
        if self.id_frames and not self.tx:
            self.identify(time.monotonic())
        super().send_node()

    def identify(self, now: float) -> None:
        """Queue the ID if it is time for one. Nothing else is queued."""
        if self.identifying:  # that was the ID
            self.identifying = False
            return
        if self.keyed:  # a transmission ends here
            if self.id_owed is None:
                self.id_owed = now
            due = now - self.id_owed >= ID_EVERY
        else:
            quiet = now - max(self.tx_end, self.last_heard)
            due = self.id_owed is not None and quiet >= ID_AFTER
        if due:
            log.info("sending the CW ID")
            self.tx.extend(self.id_frames)
            self.id_owed = None
            self.identifying = True

    # ---- main loop ----

    def run(self) -> int:
        host, _, port = self.args.audio_listen.rpartition(":")
        with socket.create_server((host or "127.0.0.1", int(port))) as server:
            server.settimeout(0.5)
            log.info("starting %s", " ".join(self.args.command))
            proc = subprocess.Popen(self.args.command)
            try:
                return self.serve(server, proc)
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(5)
                    except subprocess.TimeoutExpired:
                        proc.kill()

    def serve(self, server: socket.socket, proc: subprocess.Popen) -> int:
        stop = False

        def on_signal(*_):
            nonlocal stop
            stop = True

        signal.signal(signal.SIGTERM, on_signal)
        signal.signal(signal.SIGINT, on_signal)
        conn = None
        while conn is None:
            if stop:
                return 0
            if proc.poll() is not None:
                log.error("the modem exited with %s", proc.returncode)
                return 1
            try:
                conn, _ = server.accept()
            except TimeoutError:
                continue
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        conn.settimeout(2)
        log.info("the modem is connected")
        try:
            with conn:
                self.exchange(conn, lambda: stop)
        except OSError as e:
            if not stop:
                log.error("the modem's audio stopped: %s", e)
                return 1
        finally:
            if self.keyed:
                self._send(0, b"")
        return 0

    def exchange(self, conn: socket.socket, stopped) -> None:
        socks = [self.sock, conn] + ([self.feed] if self.feed else [])
        next_tick = time.monotonic()
        while not stopped():
            ready, _, _ = select.select(socks, [], [], max(0.0, next_tick - time.monotonic()))
            if conn in ready:
                data = conn.recv(65536)
                if not data:
                    raise ConnectionError("it hung up")
                self.from_modem += data
                while len(self.from_modem) >= BLOCK:
                    self.take_block(bytes(self.from_modem[:BLOCK]))
                    del self.from_modem[:BLOCK]
            self.read_node()
            if self.feed:
                self.read_feed()
            now = time.monotonic()
            if now < next_tick:
                continue
            # Late ticks are made up for, so the modem's clock keeps time,
            # unless the Pi stood still.
            next_tick = now if now - next_tick > 0.5 else next_tick + TICK
            self.log_burst(now)
            x = np.frombuffer(self.next_audio(now), "<i2") * self.args.rx_gain
            conn.sendall(to_int16(self.up(x)).tobytes())
            self.send_node()
