"""Pieces for testing the gateway off the air: a radio channel between two
winlink-modem processes, a stand-in CMS, and an AGW client for Dire Wolf's
own connected mode (the station calling the gateway)."""

from __future__ import annotations

import asyncio
import random
import socket
import struct
import threading

import numpy as np

from winlink_gw import cms
from winlink_gw.modem import HEADER

PASSWORD = "secret"


class Room(threading.Thread):
    """Two AllStar nodes' USRP channels joined by a lossy radio channel.

    Each modem sends its transmit audio to its node port; the room hands it
    to the other modem's listen port, with noise, and drops `loss` of the
    20 ms packets (each drop ruins the frame it falls in).
    """

    def __init__(self, ports: list[tuple[int, int]], loss: float = 0.0, noise: float = 300.0):
        super().__init__(daemon=True)
        self.socks = []
        for node_port, _listen in ports:
            s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            s.bind(("127.0.0.1", node_port))
            s.settimeout(0.2)
            self.socks.append(s)
        self.listen = [p[1] for p in ports]
        self.loss = loss
        self.noise = noise
        self.dropped = 0
        self.packets = 0
        self.stop = False
        self.rng = random.Random(1)

    def run(self) -> None:
        import select

        while not self.stop:
            ready, _, _ = select.select(self.socks, [], [], 0.2)
            for i, s in enumerate(self.socks):
                if s not in ready:
                    continue
                pkt = s.recv(2048)
                audio = pkt[HEADER.size :]
                if not audio:
                    continue
                self.packets += 1
                if self.rng.random() < self.loss:
                    self.dropped += 1
                    continue
                x = np.frombuffer(audio, "<i2").astype(float)
                x += np.random.default_rng(self.packets).normal(0, self.noise, len(x))
                out = np.clip(x, -32768, 32767).astype("<i2").tobytes()
                for j, port in enumerate(self.listen):
                    if j != i:
                        s.sendto(pkt[: HEADER.size] + out, ("127.0.0.1", port))


class FakeCms:
    """Accepts the gateway login (wl2k byte order only, so the gateway's
    first try fails), then echoes what the user sends until "BYE"."""

    def __init__(self, variant: str = "wl2k"):
        self.variant = variant
        self.logins: list[str] = []
        self.refused = 0
        self.server: asyncio.base_events.Server | None = None

    async def start(self) -> int:
        self.server = await asyncio.start_server(self.handle, "127.0.0.1", 0)
        return self.server.sockets[0].getsockname()[1]

    async def handle(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        writer.write(b"Callsign :\r")
        line = (await reader.readuntil(b"\r")).decode().split()
        challenge = f"{random.randrange(10**8):08d}"
        writer.write(f";SQ: {challenge}\r".encode())
        answer = (await reader.readuntil(b"\r")).decode().split()
        if answer[1] != cms.challenge_response(challenge, PASSWORD, self.variant):
            self.refused += 1
            writer.write(b"*** Secure login failed\r\n")
            await writer.drain()
            writer.close()
            return
        self.logins.append(" ".join(line))
        writer.write(b";;;;;;\r\n")
        writer.write(b"[WL2K-5.0-B2FWIHJM$]\r;PQ: 12345678\rCMS via " + line[1].encode() + b" >\r")
        await writer.drain()
        buf = b""
        while True:
            data = await reader.read(4096)
            if not data:
                break
            buf += data
            writer.write(data)
            await writer.drain()
            if buf.endswith(b"BYE\r"):
                break
        writer.close()


class AgwClient:
    """Just enough of the AGWPE protocol to make a connected-mode call."""

    HDR = struct.Struct("<B3xcxBx10s10sII")

    def __init__(self, port: int):
        self.port = port

    async def open(self) -> None:
        self.reader, self.writer = await asyncio.open_connection("127.0.0.1", self.port)

    def send(self, kind: bytes, src: str = "", dst: str = "", data: bytes = b"", pid: int = 0xF0):
        self.writer.write(
            self.HDR.pack(0, kind, pid, src.encode(), dst.encode(), len(data), 0) + data
        )

    async def recv(self) -> tuple[bytes, bytes]:
        hdr = await self.reader.readexactly(self.HDR.size)
        _port, kind, _pid, _src, _dst, n, _user = self.HDR.unpack(hdr)
        data = await self.reader.readexactly(n) if n else b""
        return kind, data
