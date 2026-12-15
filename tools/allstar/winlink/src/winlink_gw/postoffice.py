"""Post office mode: the gateway answers B2F itself and keeps the mail.

When the CMS can't be reached (or always, with --post-office always), a
connecting station gets a B2F session with the gateway instead of the CMS,
as RMS Relay does in post office mode. Every message it sends is accepted
and kept in a SQLite file; a message is handed to each addressed callsign
when that station connects here (as itself, or by asking for it with ;FW).
Mail for addresses that never connect (email, stations elsewhere) waits in
the store until it expires; `winlink-po` lists it.

The protocol side follows the Open B2F spec and wl2k-go's fbb package: the
gateway takes the CMS's part. It sends its SID and a prompt, the station
proposes its outbound messages first ("FC EM <mid> <size> <csize> 0" lines
and "F> <checksum>"), the gateway answers "FS" and receives the accepted
ones as LZHUF blocks, then the turn passes to the gateway, and so on until
one side has nothing ("FF") and the other answers "FQ".
"""

from __future__ import annotations

import asyncio
import email.header
import logging
import sqlite3
import time
from dataclasses import dataclass

from . import lzhuf

log = logging.getLogger("winlink_gw.postoffice")

SID = "[WL2K-5.0-B2FHM$]"
MAX_BLOCK = 5  # proposals per turn
CHUNK = 125  # data bytes per STX block: fits a paclen of 128
LINE_TIMEOUT = 300.0  # seconds to wait for the station
SOH, STX, EOT = 1, 2, 4

SCHEMA = """
CREATE TABLE IF NOT EXISTS messages (
    mid TEXT PRIMARY KEY,
    sender TEXT NOT NULL,
    subject TEXT NOT NULL,
    size INTEGER NOT NULL,
    data BLOB NOT NULL,          -- the B2F message, uncompressed
    received REAL NOT NULL,      -- unix time
    via TEXT NOT NULL            -- callsign of the station that sent it here
);
CREATE TABLE IF NOT EXISTS recipients (
    mid TEXT NOT NULL REFERENCES messages(mid) ON DELETE CASCADE,
    address TEXT NOT NULL,       -- as written: W7DG, W7DG@winlink.org, SMTP:a@b
    call TEXT,                   -- the Winlink account it reaches here, or NULL
    delivered REAL,              -- when it was handed over
    PRIMARY KEY (mid, address)
);
CREATE INDEX IF NOT EXISTS recipients_call ON recipients(call, delivered);
"""


class ProtocolError(Exception):
    pass


def headers(data: bytes) -> dict[str, list[str]]:
    """A B2F message's header fields (up to the first blank line)."""
    head = data.split(b"\r\n\r\n", 1)[0].decode("latin1")
    fields: dict[str, list[str]] = {}
    for line in head.split("\r\n"):
        name, sep, value = line.partition(":")
        if sep:
            fields.setdefault(name.strip().lower(), []).append(value.strip())
    return fields


def account(address: str) -> str | None:
    """The Winlink account an address reaches, or None for email."""
    a = address.strip().upper()
    a = a.removeprefix("SMTP:")
    a = a.removesuffix("@WINLINK.ORG")
    if not a or "@" in a or ":" in a or " " in a:
        return None
    return a


def decode_subject(raw: str) -> str:
    try:
        return str(email.header.make_header(email.header.decode_header(raw)))
    except (ValueError, LookupError, UnicodeError):  # malformed encoded-words
        return raw


@dataclass
class Stored:
    mid: str
    subject: str
    data: bytes


class Store:
    """The post office's mail, in SQLite."""

    def __init__(self, path: str) -> None:
        self.db = sqlite3.connect(path)
        self.db.execute("PRAGMA foreign_keys = ON")
        self.db.executescript(SCHEMA)

    def close(self) -> None:
        self.db.close()

    def has(self, mid: str) -> bool:
        return (
            self.db.execute("SELECT 1 FROM messages WHERE mid = ?", (mid,)).fetchone() is not None
        )

    def add(self, data: bytes, via: str, now: float | None = None) -> str:
        """Keep a message; returns its MID. Raises ValueError if it has none."""
        h = headers(data)
        mid = (h.get("mid") or [""])[0]
        if not mid:
            raise ValueError("message has no Mid header")
        subject = (h.get("subject") or [""])[0]
        sender = (h.get("from") or [""])[0]
        to = h.get("to", []) + h.get("cc", [])
        with self.db:
            self.db.execute(
                "INSERT OR IGNORE INTO messages VALUES (?, ?, ?, ?, ?, ?, ?)",
                (mid, sender, subject, len(data), data, now or time.time(), via),
            )
            self.db.executemany(
                "INSERT OR IGNORE INTO recipients (mid, address, call) VALUES (?, ?, ?)",
                [(mid, a, account(a)) for a in to],
            )
        return mid

    def pending(self, calls: list[str]) -> list[Stored]:
        """Messages waiting for any of these accounts, smallest first."""
        if not calls:
            return []
        marks = ",".join("?" * len(calls))
        rows = self.db.execute(
            f"""SELECT DISTINCT m.mid, m.subject, m.data FROM messages m
                JOIN recipients r ON r.mid = m.mid
                WHERE r.call IN ({marks}) AND r.delivered IS NULL
                ORDER BY m.size, m.mid""",
            [c.upper() for c in calls],
        )
        return [Stored(*row) for row in rows]

    def delivered(self, mid: str, calls: list[str], now: float | None = None) -> None:
        marks = ",".join("?" * len(calls))
        with self.db:
            self.db.execute(
                f"UPDATE recipients SET delivered = ? WHERE mid = ? AND call IN ({marks})",
                [now or time.time(), mid, *[c.upper() for c in calls]],
            )

    def expire(self, days: float, now: float | None = None) -> int:
        """Drop messages older than `days`; returns how many."""
        cutoff = (now or time.time()) - days * 86400
        with self.db:
            n = self.db.execute("DELETE FROM messages WHERE received < ?", (cutoff,)).rowcount
        return n

    def listing(self) -> list[tuple]:
        """(mid, received, via, from, subject, address, delivered) for every recipient."""
        return self.db.execute(
            """SELECT m.mid, m.received, m.via, m.sender, m.subject, r.address, r.delivered
               FROM messages m JOIN recipients r ON r.mid = m.mid
               ORDER BY m.received, m.mid, r.address"""
        ).fetchall()


def checksum(lines: list[str]) -> int:
    total = sum(sum(line.encode("latin1")) + 13 for line in lines)
    return -total & 0xFF


class Session:
    """One station's B2F session with the post office (the CMS's side)."""

    def __init__(
        self,
        reader: asyncio.StreamReader,
        writer: asyncio.StreamWriter,
        store: Store,
        gwcall: str,
        user: str,
    ) -> None:
        self.reader = reader
        self.writer = writer
        self.store = store
        self.gwcall = gwcall
        self.user = user.upper()
        self.calls = [self.user]  # accounts to deliver to: the station and its ;FW list
        self.remote_done = False  # the station said FF
        self.unconfirmed: list[str] = []  # sent, not yet known to have arrived
        self.received = 0
        self.sent = 0
        self.pushback: str | None = None

    # ---- I/O ----

    async def line(self) -> str:
        if self.pushback is not None:
            line, self.pushback = self.pushback, None
            return line
        try:
            raw = await asyncio.wait_for(self.reader.readuntil(b"\r"), LINE_TIMEOUT)
        except asyncio.IncompleteReadError as e:
            raise ConnectionError("station hung up") from e
        line = raw.decode("latin1").strip("\r\n")
        log.debug("%s < %s", self.user, line)
        return line

    async def byte(self) -> int:
        return (await self.exactly(1))[0]

    async def exactly(self, n: int) -> bytes:
        try:
            return await asyncio.wait_for(self.reader.readexactly(n), LINE_TIMEOUT)
        except asyncio.IncompleteReadError as e:
            raise ConnectionError("station hung up") from e

    async def send(self, *lines: str) -> None:
        for line in lines:
            log.debug("%s > %s", self.user, line)
        self.writer.write("".join(line + "\r" for line in lines).encode("latin1", "replace"))
        await self.writer.drain()

    # ---- protocol ----

    async def run(self) -> None:
        await self.send(SID, f"{self.gwcall} post office >")
        await self.handshake()
        quit_ = False
        while not quit_:
            quit_ = await self.inbound()
            if not quit_:
                quit_ = await self.outbound()

    async def handshake(self) -> None:
        sid = False
        while True:
            line = await self.line()
            if line.startswith("F") and sid:
                self.pushback = line
                return
            if line.startswith("[") and line.endswith("]"):
                if "B2" not in line.rsplit("-", 1)[-1].upper():
                    raise ProtocolError("this post office needs B2F (B2 in the SID)")
                sid = True
            elif line.startswith(";FW:"):
                for entry in line[4:].split():
                    call = account(entry.split("|")[0])
                    if call and call not in self.calls:
                        self.calls.append(call)

    async def inbound(self) -> bool:
        """The station's turn. Returns True when the session is over."""
        props: list[tuple[str, str, int, int]] = []
        lines: list[str] = []
        while True:
            line = await self.line()
            self.confirm()
            if not line or line.startswith(";"):
                continue
            cmd = line[:2]
            if cmd in ("FA", "FB", "FC", "FD"):
                parts = line.split()
                if len(parts) < 6:
                    raise ProtocolError(f"bad proposal {line!r}")
                props.append((cmd, parts[2], int(parts[3]), int(parts[4])))
                lines.append(line)
            elif cmd == "FF":
                self.remote_done = True
                return False
            elif cmd == "FQ":
                return True
            elif cmd == "F>":
                if int(line[2:].strip() or "0", 16) != checksum(lines):
                    raise ProtocolError("proposal checksum error")
                break
            else:
                raise ProtocolError(f"unexpected {line!r}")
        self.remote_done = not props
        if not props:
            return False
        answers = []
        seen = set()
        for code, mid, _size, _csize in props:
            if code != "FC":
                answers.append("=")  # only B2 compressed messages
            elif mid in seen or self.store.has(mid):
                answers.append("-")  # already here
            else:
                answers.append("+")
            seen.add(mid)
        await self.send("FS " + "".join(answers))
        for (_code, mid, size, csize), answer in zip(props, answers, strict=True):
            if answer == "+":
                data = await self.receive_block(csize)
                try:
                    message = lzhuf.decompress(data)
                except lzhuf.ChecksumError as e:
                    raise ProtocolError(f"{mid}: {e}") from e
                if len(message) != size:
                    raise ProtocolError(f"{mid}: size {len(message)}, proposed {size}")
                stored = self.store.add(message, via=self.user)
                self.received += 1
                log.info("%s: kept %s (%d bytes)", self.user, stored, size)
        return False

    async def receive_block(self, csize: int) -> bytes:
        if (c := await self.byte()) != SOH:
            rest = await self.line() if c == ord("*") else ""
            raise ProtocolError(f"expected a message, got {chr(c)!r}{rest}")
        n = await self.byte()
        header = await self.exactly(n)
        if header.count(b"\0") != 2 or int(header.split(b"\0")[1] or b"0") != 0:
            raise ProtocolError("offset transfers aren't supported")
        data = bytearray()
        while True:
            c = await self.byte()
            if c == STX:
                n = await self.byte() or 256
                data += await self.exactly(n)
            elif c == EOT:
                if (sum(data) + await self.byte()) & 0xFF:
                    raise ProtocolError("message checksum error")
                break
            else:
                raise ProtocolError(f"unexpected byte {c} in a message")
        if len(data) != csize:
            raise ProtocolError(f"got {len(data)} bytes, proposed {csize}")
        return bytes(data)

    async def outbound(self) -> bool:
        """The gateway's turn. Returns True when the session is over."""
        msgs = self.store.pending(self.calls)[:MAX_BLOCK]
        if not msgs:
            if self.remote_done:
                await self.send("FQ")
                return True
            await self.send("FF")
            return False
        packed = [lzhuf.compress(m.data) for m in msgs]
        lines = [
            f"FC EM {m.mid} {len(m.data)} {len(z)} 0" for m, z in zip(msgs, packed, strict=True)
        ]
        await self.send(*lines, f"F> {checksum(lines):02X}")
        while (reply := await self.line()).startswith(";") or not reply:
            pass
        if not reply.startswith("FS "):
            raise ProtocolError(f"expected FS, got {reply!r}")
        answers = parse_answers(reply[3:], len(msgs))
        for m, z, (answer, offset) in zip(msgs, packed, answers, strict=True):
            if answer == "+":
                await self.send_block(m, z, offset)
                self.unconfirmed.append(m.mid)
            elif answer == "-":
                self.store.delivered(m.mid, self.calls)  # it already has it
        return False

    async def send_block(self, m: Stored, data: bytes, offset: int) -> None:
        title = decode_subject(m.subject).encode("ascii", "replace")[:80] or b"No title"
        off = str(offset).encode()
        out = bytearray([SOH, len(title) + len(off) + 2]) + title + b"\0" + off + b"\0"
        body = data[offset:]
        for i in range(0, len(body), CHUNK):
            chunk = body[i : i + CHUNK]
            out += bytes([STX, len(chunk)]) + chunk
        out += bytes([EOT, -sum(body) & 0xFF])
        self.writer.write(bytes(out))
        await self.writer.drain()

    def confirm(self) -> None:
        """The station spoke after our messages: they arrived."""
        for mid in self.unconfirmed:
            self.store.delivered(mid, self.calls)
            self.sent += 1
            log.info("%s: delivered %s", self.user, mid)
        self.unconfirmed.clear()


def parse_answers(text: str, n: int) -> list[tuple[str, int]]:
    """FS answers as ("+", offset), ("-", 0) or ("=", 0), one per proposal."""
    out: list[tuple[str, int]] = []
    i = 0
    while i < len(text) and len(out) < n:
        c = text[i]
        i += 1
        if c in "+Yy":
            out.append(("+", 0))
        elif c in "-NnRr":
            out.append(("-", 0))
        elif c in "=LlHh":
            out.append(("=", 0))
        elif c in "!Aa":
            j = i
            while j < len(text) and text[j].isdigit():
                j += 1
            out.append(("+", int(text[i:j] or "0")))
            i = j
        elif not c.isspace():
            raise ProtocolError(f"bad answer {c!r} in FS")
    if len(out) != n:
        raise ProtocolError(f"FS answered {len(out)} of {n} proposals")
    return out


async def serve(
    reader: asyncio.StreamReader,
    writer: asyncio.StreamWriter,
    store: Store,
    gwcall: str,
    user: str,
) -> Session:
    """Run a post office session; protocol errors are reported to the station."""
    s = Session(reader, writer, store, gwcall, user)
    try:
        await s.run()
    except ProtocolError as e:
        log.warning("%s: %s", user, e)
        writer.write(f"*** {e}\r".encode("latin1", "replace"))
    except (ConnectionError, TimeoutError) as e:
        log.info("%s: %s", user, e)
    log.info("%s: post office session: %d in, %d out", user, s.received, s.sent)
    return s


def cli(argv: list[str] | None = None) -> None:
    """winlink-po: list the post office's mail."""
    import argparse
    import datetime

    p = argparse.ArgumentParser(prog="winlink-po", description=cli.__doc__)
    p.add_argument("--store", default="/var/lib/winlink-gw/postoffice.sqlite")
    p.add_argument("--waiting", action="store_true", help="only mail not yet delivered")
    args = p.parse_args(argv)
    store = Store(args.store)

    def when(t: float | None) -> str:
        if t is None:
            return "waiting"
        return datetime.datetime.fromtimestamp(t, datetime.UTC).strftime("%Y-%m-%d %H:%MZ")

    for mid, received, via, sender, subject, address, delivered in store.listing():
        if args.waiting and delivered is not None:
            continue
        print(
            f"{mid:12}  {when(received)}  via {via:9}  {sender} -> {address}  "
            f"[{when(delivered) if delivered else 'waiting'}]  {decode_subject(subject)}"
        )
