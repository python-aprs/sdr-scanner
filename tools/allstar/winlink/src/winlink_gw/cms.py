"""Log in to a Winlink CMS as an RMS gateway (Secure Gateway Login).

This follows the Linux RMS Gateway (rmsgw, lib/cmslogin.c): connect over TCP
to a CMS on port 8772, answer the ``Callsign :`` prompt with the user's and
the gateway's callsigns, then answer the ``;SQ: <challenge>`` line with
``;SR: <response> 25000001 20``. The response is the MD5 of challenge +
gateway password + a fixed salt, cut to 8 digits.

rmsgw and Winlink's client login (wl2k-go) read the four hash bytes in
opposite orders. The CMS accepts one; ``login`` tries rmsgw's first, then
the other, and remembers whichever worked.
"""

from __future__ import annotations

import asyncio
import hashlib
import logging
from dataclasses import dataclass

log = logging.getLogger(__name__)

SALT = bytes(
    [
        77, 197, 101, 206, 190, 249, 93, 200, 51, 243, 93, 237, 71, 94, 239, 138,
        68, 108, 70, 185, 225, 137, 217, 16, 51, 122, 193, 48, 194, 195, 198, 175,
        172, 169, 70, 84, 61, 62, 104, 186, 114, 52, 61, 168, 66, 129, 192, 208,
        187, 249, 232, 193, 41, 113, 41, 45, 240, 16, 29, 228, 208, 228, 61, 20,
    ]
)  # fmt: skip

KEEPALIVE = b";;;;;;\r\n"
# wl2k-go's byte order is the one the CMS accepted on air (2026-12-15);
# rmsgw's reading was refused "Incorrect password". It stays as a fallback.
VARIANTS = ("wl2k", "rmsgw")


def challenge_response(challenge: str, password: str, variant: str = "rmsgw") -> str:
    """The 8-digit answer to a CMS login challenge."""
    d = hashlib.md5(challenge.encode() + password.encode() + SALT).digest()
    if variant == "rmsgw":
        # rmsgw on a little-endian host (every Pi): digest[0] is the high byte,
        # and the masked digest[3] the low one. %d prints it signed.
        value = d[0] << 24 | d[1] << 16 | d[2] << 8 | (d[3] & 0x3F)
        if value >= 1 << 31:
            value -= 1 << 32
        text = f"{value:010d}"
    elif variant == "wl2k":
        value = (d[3] & 0x3F) << 24 | d[2] << 16 | d[1] << 8 | d[0]
        text = f"{value:08d}"
    else:
        raise ValueError(f"unknown variant {variant!r}")
    return text[-8:]


class Unreachable(Exception):
    """No CMS could be reached at all (as opposed to one refusing us)."""


class LoginError(Exception):
    pass


@dataclass
class CmsServer:
    host: str
    port: int = 8772

    @classmethod
    def parse(cls, text: str) -> CmsServer:
        host, _, port = text.partition(":")
        return cls(host, int(port or 8772))

    def __str__(self) -> str:
        return f"{self.host}:{self.port}"


class CmsSession:
    """A logged-in TCP connection to a CMS, for one user."""

    def __init__(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter, early: bytes):
        self.reader = reader
        self.writer = writer
        self.early = early
        """What the CMS sent right after the login: the start of the session."""

    async def read(self) -> bytes:
        """The next bytes from the CMS, keepalives removed; b"" at the end."""
        while True:
            data = await self.reader.read(4096)
            # rmsgw drops a read that starts with the keepalive; the CMS only
            # sends one while the line is idle.
            if data.startswith(KEEPALIVE):
                data = data[len(KEEPALIVE) :]
                if not data:
                    continue
            return data

    def write(self, data: bytes) -> None:
        self.writer.write(data)

    async def drain(self) -> None:
        await self.writer.drain()

    def close(self) -> None:
        self.writer.close()


async def _read_until(reader: asyncio.StreamReader, buf: bytearray, done, timeout: float) -> None:
    """Read into buf until done(buf) is true; the CMS may or may not end its
    prompts with a CR."""
    loop = asyncio.get_running_loop()
    deadline = loop.time() + timeout
    while not done(buf):
        left = deadline - loop.time()
        if left <= 0:
            raise TimeoutError
        data = await asyncio.wait_for(reader.read(1024), left)
        if not data:
            raise LoginError(f"CMS hung up: {bytes(buf)!r}")
        buf += data


def _challenge_in(buf: bytes) -> str | None:
    i = buf.find(b";SQ:")
    if i < 0:
        return None
    end = buf.find(b"\r", i)
    if end < 0:
        return None
    parts = buf[i:end].decode("latin1").split()
    return parts[1] if len(parts) > 1 else None


async def _login_once(
    server: CmsServer,
    usercall: str,
    gwcall: str,
    password: str,
    variant: str,
    timeout: float,
) -> CmsSession:
    reader, writer = await asyncio.wait_for(
        asyncio.open_connection(server.host, server.port), timeout
    )
    try:
        buf = bytearray()
        await _read_until(reader, buf, lambda b: b"callsign :" in b.lower(), timeout)
        writer.write(f"{usercall} {gwcall}\r".encode())
        buf.clear()
        await _read_until(reader, buf, lambda b: _challenge_in(b) or b"fail" in b.lower(), timeout)
        challenge = _challenge_in(buf)
        if challenge is None:
            raise LoginError(f"no challenge, got {bytes(buf)!r}")
        response = challenge_response(challenge, password, variant)
        writer.write(f";SR: {response} 25000001 20\r".encode())
        await writer.drain()
        # A good login carries straight on into the user's session: the CMS
        # sends its [WL2K-...] SID and a prompt. A bad one says so and hangs up.
        early = b""
        loop = asyncio.get_running_loop()
        deadline = loop.time() + timeout
        while b"[" not in early and not early.rstrip().endswith(b">"):
            left = deadline - loop.time()
            if left <= 0:
                break
            try:
                data = await asyncio.wait_for(reader.read(4096), left)
            except TimeoutError:
                break
            if not data:
                raise LoginError(f"CMS hung up after login: {early!r}")
            data = data.removeprefix(KEEPALIVE)
            early += data
            low = early.lower()
            if b"fail" in low or b"invalid" in low or b"error" in low:
                raise LoginError(f"CMS refused login: {early!r}")
        return CmsSession(reader, writer, early)
    except BaseException:
        writer.close()
        raise


_working_variant: str | None = None


async def login(
    servers: list[CmsServer],
    usercall: str,
    gwcall: str,
    password: str,
    timeout: float = 20.0,
) -> CmsSession:
    """Log usercall in through gateway gwcall, trying each server in turn."""
    global _working_variant
    variants = [_working_variant] if _working_variant else list(VARIANTS)
    errors = []
    refused = False
    for server in servers:
        for variant in variants:
            try:
                session = await _login_once(server, usercall, gwcall, password, variant, timeout)
            except LoginError as e:
                log.warning("%s login as %s (%s): %s", server, usercall, variant, e)
                errors.append(f"{server}: {e}")
                refused = True
                continue
            except (TimeoutError, OSError, asyncio.IncompleteReadError) as e:
                log.warning("%s: %r", server, e)
                errors.append(f"{server}: {e!r}")
                break  # this server is down: try the next one
            if _working_variant != variant:
                log.info("CMS accepted the %s login response", variant)
                _working_variant = variant
            return session
    message = "; ".join(errors) or "no CMS servers"
    if refused:
        raise LoginError(message)
    raise Unreachable(message)
