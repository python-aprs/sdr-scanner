"""AX.25 v2.0 connected mode (modulo 8), answering side, on ax253 frames.

ax253 encodes and decodes frames; this adds the data link state machine a
station needs to accept connections: SABM/UA, I frames with go-back-N
retransmission, RR/RNR/REJ, DISC/DM, and the T1 (retry), T2 (delayed ack)
and T3 (idle check) timers. It never places calls itself.

A ``Link`` serves one or more local callsigns. Feed it every frame heard with
``Link.receive``; it writes frames out through the ``send`` callable it was
built with (a KISS connection, see ``run_kiss``). Each accepted call becomes a
``Connection`` handed to ``on_connect``, which reads and writes bytes:

    async def on_connect(conn):
        conn.write(b"hello\\r")
        while data := await conn.read():
            ...
        # b"" means the other side hung up

SABME (v2.2, modulo 128) is refused with FRMR, which makes v2.2 stations
such as Dire Wolf fall back to SABM.
"""

from __future__ import annotations

import asyncio
import enum
import inspect
import logging
from collections.abc import Awaitable, Callable, Iterable
from dataclasses import dataclass

from ax253 import Address, Frame
from ax253.frame import FrameType

log = logging.getLogger(__name__)

PID_NO_LAYER3 = b"\xf0"
MODULO = 8

# U frame control bytes without the P/F bit
SABM, SABME, DISC, UA, DM, FRMR = 0x2F, 0x6F, 0x43, 0x63, 0x0F, 0x87
# S frame types
RR, RNR, REJ = 0x01, 0x05, 0x09
PF = 0x10


@dataclass
class LinkParams:
    paclen: int = 128
    """Most info bytes in one I frame (N1)."""
    window: int = 4
    """Most I frames outstanding (k), 1-7."""
    baud: int = 1200
    """Channel bit rate, for the T1 airtime estimate."""
    t1_base: float = 6.0
    """Seconds T1 waits beyond the airtime of what's outstanding: the radio
    keying up both ways and the other station's own delay."""
    t2: float = 1.5
    """Seconds to hold an ack after an I frame, in case more arrive."""
    t3: float = 180.0
    """Seconds of silence before polling the other station."""
    n2: int = 10
    """Retries before giving up on the link."""

    def airtime(self, nbytes: int) -> float:
        """Rough seconds on the air for nbytes of frames: bits + stuffing."""
        return nbytes * 8 * 1.1 / self.baud


def same_station(a: Address, b: Address) -> bool:
    return a.callsign.upper() == b.callsign.upper() and a.ssid == b.ssid


def station(a: Address) -> str:
    return str(a.evolve(digi=False))


class State(enum.Enum):
    DISCONNECTED = 0
    CONNECTED = 3
    AWAITING_RELEASE = 2


def _between(lo: int, x: int, hi: int) -> bool:
    """lo <= x <= hi, modulo 8."""
    return (x - lo) % MODULO <= (hi - lo) % MODULO


class Connection:
    """One AX.25 connection that a remote station made to us."""

    def __init__(
        self,
        link: Link,
        local: Address,
        remote: Address,
        path: Iterable[Address],
    ) -> None:
        self.link = link
        self.params = link.params
        self.local = local.evolve(digi=False, a7_hldc=False)
        self.remote = remote.evolve(digi=False, a7_hldc=False)
        self.path = [p.evolve(digi=False, a7_hldc=False) for p in path]
        self.state = State.DISCONNECTED
        self._rx: asyncio.Queue[bytes] = asyncio.Queue()
        self.closed = asyncio.Event()
        self._reset()
        self._sendbuf = bytearray()
        self._closing = False
        self._t1: asyncio.TimerHandle | None = None
        self._t2: asyncio.TimerHandle | None = None
        self._t3: asyncio.TimerHandle | None = None
        self.bytes_in = self.bytes_out = 0
        self.retries = 0

    def __repr__(self) -> str:
        return f"<Connection {station(self.remote)}->{station(self.local)} {self.state.name}>"

    def _reset(self) -> None:
        self.vs = self.va = self.vr = 0
        self._unacked: dict[int, bytes] = {}
        self.peer_busy = False
        self.reject_exception = False
        self.timer_recovery = False
        self.rc = 0

    # ---- application side ----

    async def read(self) -> bytes:
        """The next bytes received, or b"" once the link is down."""
        if self.closed.is_set() and self._rx.empty():
            return b""
        return await self._rx.get()

    def write(self, data: bytes) -> None:
        """Queue bytes to send. Dropped if the link is down or closing."""
        if self.state is not State.CONNECTED or self._closing or not data:
            return
        self._sendbuf += data
        self._push()

    def close(self) -> None:
        """Hang up once everything written has been acknowledged."""
        if self.state is State.CONNECTED and not self._closing:
            self._closing = True
            self._push()

    def abort(self) -> None:
        """Hang up now, dropping anything not yet sent."""
        if self.state is State.CONNECTED:
            self._sendbuf.clear()
            self._unacked.clear()
            self._start_release()

    @property
    def pending(self) -> int:
        """Bytes written but not yet acknowledged."""
        return len(self._sendbuf) + sum(len(d) for d in self._unacked.values())

    # ---- frames out ----

    def _frame(self, control: int, command: bool, info: bytes | None = None) -> Frame:
        path = list(self.path)
        if path:
            path[-1] = path[-1].evolve(a7_hldc=True)
        is_i = control & 0x01 == 0
        return Frame(
            destination=self.remote,
            source=self.local.evolve(a7_hldc=not path),
            path=path,
            control=control,
            pid=PID_NO_LAYER3 if is_i else None,
            info=info or b"",
            command_response=(True, False) if command else (False, True),
        )

    def _send_u(self, kind: int, pf: bool, command: bool, info: bytes = b"") -> None:
        self.link.send(self._frame(kind | (PF if pf else 0), command, info))

    def _send_s(self, kind: int, pf: bool, command: bool) -> None:
        self._stop_t2()
        control = (self.vr << 5) | (PF if pf else 0) | kind
        self.link.send(self._frame(control, command))

    def _send_i(self, ns: int, data: bytes, poll: bool = False) -> None:
        self._stop_t2()
        control = (self.vr << 5) | (PF if poll else 0) | (ns << 1)
        self.link.send(self._frame(control, True, data))

    # ---- timers ----

    def _loop(self) -> asyncio.AbstractEventLoop:
        return asyncio.get_running_loop()

    def _t1_duration(self) -> float:
        outstanding = sum(len(d) + 20 for d in self._unacked.values()) or 20
        # Ours go out, then the answer comes back: count both, generously.
        return self.params.t1_base + 2 * self.params.airtime(outstanding)

    def _start_t1(self) -> None:
        self._stop_t1()
        self._stop_t3()
        self._t1 = self._loop().call_later(self._t1_duration(), self._t1_expired)

    def _stop_t1(self) -> None:
        if self._t1 is not None:
            self._t1.cancel()
            self._t1 = None

    def _start_t2(self) -> None:
        if self._t2 is None:
            self._t2 = self._loop().call_later(self.params.t2, self._t2_expired)

    def _stop_t2(self) -> None:
        if self._t2 is not None:
            self._t2.cancel()
            self._t2 = None

    def _start_t3(self) -> None:
        self._stop_t3()
        if self.state is State.CONNECTED and self._t1 is None:
            self._t3 = self._loop().call_later(self.params.t3, self._t3_expired)

    def _stop_t3(self) -> None:
        if self._t3 is not None:
            self._t3.cancel()
            self._t3 = None

    def _stop_timers(self) -> None:
        self._stop_t1()
        self._stop_t2()
        self._stop_t3()

    def _t1_expired(self) -> None:
        self._t1 = None
        self.rc += 1
        self.retries += 1
        if self.rc > self.params.n2:
            log.warning("%r: no answer after %d tries, dropping", self, self.params.n2)
            if self.state is State.CONNECTED:
                self._send_u(DM, False, False)
            self._down()
            return
        if self.state is State.AWAITING_RELEASE:
            self._send_u(DISC, True, True)
            self._start_t1()
            return
        self.timer_recovery = True
        if self.va in self._unacked:
            # Resend the oldest unacknowledged frame with a poll: if it was
            # lost this saves a round trip, if not the answer says how far
            # the other side got.
            log.debug("%r: T1 expired (try %d), resending N(S)=%d", self, self.rc, self.va)
            self._send_i(self.va, self._unacked[self.va], poll=True)
        else:
            log.debug("%r: T1 expired (try %d), polling", self, self.rc)
            self._send_s(RR, True, True)
        self._start_t1()

    def _t2_expired(self) -> None:
        self._t2 = None
        if self.state is State.CONNECTED:
            self._send_s(RR, False, False)

    def _t3_expired(self) -> None:
        self._t3 = None
        if self.state is State.CONNECTED:
            self.timer_recovery = True
            self.rc = 0
            self._send_s(RR, True, True)
            self._start_t1()

    # ---- state changes ----

    def _up(self) -> None:
        self._reset()
        self.state = State.CONNECTED
        self._start_t3()

    def _down(self) -> None:
        if self.state is State.DISCONNECTED and self.closed.is_set():
            return
        self._stop_timers()
        self.state = State.DISCONNECTED
        self._sendbuf.clear()
        self._unacked.clear()
        self.closed.set()
        self._rx.put_nowait(b"")
        self.link._forget(self)

    def _start_release(self) -> None:
        self._stop_timers()
        self.state = State.AWAITING_RELEASE
        self.rc = 0
        self._send_u(DISC, True, True)
        self._start_t1()

    # ---- sending data ----

    def _push(self) -> None:
        if self.state is not State.CONNECTED or self.timer_recovery or self.peer_busy:
            return
        sent = False
        while (self.vs - self.va) % MODULO < self.params.window:
            if self.vs in self._unacked:
                data = self._unacked[self.vs]
            elif self._sendbuf:
                data = bytes(self._sendbuf[: self.params.paclen])
                del self._sendbuf[: self.params.paclen]
                self._unacked[self.vs] = data
                self.bytes_out += len(data)
            else:
                break
            self._send_i(self.vs, data)
            self.vs = (self.vs + 1) % MODULO
            sent = True
        if sent and self._t1 is None:
            self._start_t1()
        if self._closing and not self._sendbuf and not self._unacked:
            self._start_release()

    def _ack(self, nr: int) -> bool:
        """Take N(R) as an acknowledgement. False if it's out of range."""
        top = (self.va + len(self._unacked)) % MODULO
        if not _between(self.va, nr, top):
            log.warning("%r: N(R)=%d outside V(A)=%d..%d, ignored", self, nr, self.va, top)
            return False
        if nr == self.va:
            return True
        while self.va != nr:
            self._unacked.pop(self.va, None)
            self.va = (self.va + 1) % MODULO
        if not _between(self.va, self.vs, top):
            self.vs = self.va
        if not self.timer_recovery:
            self.rc = 0
            if self._unacked:
                self._start_t1()
            else:
                self._stop_t1()
                self._start_t3()
        return True

    # ---- frames in ----

    def receive(self, frame: Frame, command: bool) -> None:
        ftype = frame.control.ftype
        pf = frame.control.p_f
        if self.state is State.AWAITING_RELEASE:
            if ftype in (FrameType.U_UA, FrameType.U_DM):
                self._down()
            elif ftype is FrameType.U_DISC:
                self._send_u(UA, pf, False)
                self._down()
            elif command and pf:
                self._send_u(DM, True, False)
            return
        if self.state is not State.CONNECTED:
            return
        if self._t1 is None:
            self._start_t3()
        if ftype is FrameType.U_SABM:
            # Our UA was lost, or the other side restarted: reset, keeping
            # anything we hadn't got acknowledged.
            log.info("%r: SABM while connected, resetting", self)
            resend = b"".join(
                self._unacked[(self.va + i) % MODULO] for i in range(len(self._unacked))
            )
            self._stop_t1()
            self._sendbuf[:0] = resend
            self._send_u(UA, pf, False)
            self._up()
            self._push()
        elif ftype is FrameType.U_DISC:
            self._send_u(UA, pf, False)
            self._down()
        elif ftype is FrameType.U_DM:
            self._down()
        elif ftype is FrameType.U_FRMR:
            log.warning("%r: FRMR %s, dropping", self, frame.info.hex())
            self._send_u(DM, False, False)
            self._down()
        elif ftype is FrameType.I:
            self._receive_i(frame, pf)
        elif ftype in (FrameType.S_RR, FrameType.S_RNR, FrameType.S_REJ):
            self._receive_s(ftype, frame.control.n_r, pf, command)
        elif command and pf:
            # Something we don't do (SABME, XID, TEST...): say so.
            self._send_frmr(frame.control.v[0])

    def _send_frmr(self, control: int) -> None:
        info = bytes([control, (self.vr << 5) | (self.vs << 1), 0x01])
        self._send_u(FRMR, True, False, info)

    def _receive_i(self, frame: Frame, poll: bool) -> None:
        self._ack(frame.control.n_r)
        if frame.control.n_s == self.vr:
            self.vr = (self.vr + 1) % MODULO
            self.reject_exception = False
            data = bytes(frame.info)
            self.bytes_in += len(data)
            if data:
                self._rx.put_nowait(data)
            if poll:
                self._send_s(RR, True, False)
            else:
                self._start_t2()
        elif self.reject_exception:
            if poll:
                self._send_s(RR, True, False)
        else:
            self.reject_exception = True
            self._send_s(REJ, poll, False)
        self._push()

    def _receive_s(self, ftype: FrameType, nr: int, pf: bool, command: bool) -> None:
        self.peer_busy = ftype is FrameType.S_RNR
        if command and pf:
            self._send_s(RR, True, False)
        if not self._ack(nr):
            return
        if self.timer_recovery:
            if not command and pf:
                # The answer to our poll: carry on from where they are.
                self.timer_recovery = False
                self.rc = 0
                self._stop_t1()
                self.vs = self.va
                if not self._unacked:
                    self._start_t3()
        elif ftype is FrameType.S_REJ:
            self.vs = self.va
        if self.peer_busy and self._t1 is None and self._unacked:
            self._start_t1()
        self._push()


class Link:
    """Accepts connections to the local callsigns over one radio channel."""

    def __init__(
        self,
        send: Callable[[Frame], None] | None,
        local: Iterable[Address | str],
        on_connect: Callable[[Connection], Awaitable[None] | None],
        params: LinkParams | None = None,
        max_connections: int = 4,
    ) -> None:
        self._send = send
        self.local = [Address.from_any(a) for a in local]
        self.on_connect = on_connect
        self.params = params or LinkParams()
        self.max_connections = max_connections
        self.connections: dict[tuple[str, str], Connection] = {}
        self._tasks: set[asyncio.Task] = set()

    def attach(self, send: Callable[[Frame], None] | None) -> None:
        """Send frames through this from now on (None: nowhere)."""
        self._send = send

    def send(self, frame: Frame) -> None:
        log.debug("TX %s %s", _describe(frame), frame.info[:40])
        if self._send is not None:
            self._send(frame)

    def drop_all(self) -> None:
        """Forget every connection, as if each had been hung up."""
        for conn in list(self.connections.values()):
            conn._down()

    def _forget(self, conn: Connection) -> None:
        key = (station(conn.local), station(conn.remote))
        if self.connections.get(key) is conn:
            del self.connections[key]

    def _local_for(self, frame: Frame) -> Address | None:
        if any(not p.digi for p in frame.path):
            return None  # still on its way through a digipeater
        for a in self.local:
            if same_station(frame.destination, a):
                return a
        return None

    def receive(self, frame: Frame) -> None:
        """Handle one frame heard on the channel."""
        local = self._local_for(frame)
        if local is None:
            return
        try:
            ftype = frame.control.ftype
        except ValueError:
            return
        log.debug("RX %s %s", _describe(frame), frame.info[:40])
        # v1 frames carry the same C bit in both addresses: take them as
        # commands, which is how they were meant.
        command = frame.command_response != (False, True)
        pf = frame.control.p_f
        key = (station(local), station(frame.source))
        conn = self.connections.get(key)
        if conn is not None:
            conn.receive(frame, command)
            return
        if ftype is FrameType.U_UI or not command:
            return
        conn = Connection(self, local, frame.source, reversed(frame.path))
        if ftype is FrameType.U_SABM:
            if len(self.connections) >= self.max_connections:
                log.info("busy: refusing %s", station(frame.source))
                conn._send_u(DM, pf, False)
                return
            log.info("connect from %s via %s", station(frame.source), conn.path)
            self.connections[key] = conn
            conn._send_u(UA, pf, False)
            conn._up()
            self._start(conn)
        elif ftype is FrameType.U_SABME:
            conn._send_frmr(frame.control.v[0])
        else:
            conn._send_u(DM, pf, False)

    def _start(self, conn: Connection) -> None:
        result = self.on_connect(conn)
        if inspect.isawaitable(result):
            task = asyncio.ensure_future(result)
            self._tasks.add(task)
            task.add_done_callback(self._task_done)

    def _task_done(self, task: asyncio.Task) -> None:
        self._tasks.discard(task)
        if not task.cancelled() and task.exception() is not None:
            log.error("connection handler failed", exc_info=task.exception())


def _describe(frame: Frame) -> str:
    c = frame.control
    try:
        name = c.ftype.name
    except ValueError:
        name = f"?{c.v[0]:02x}"
    if name == "I":
        name += f" ns={c.n_s} nr={c.n_r}"
    elif name.startswith("S_"):
        name += f" nr={c.n_r}"
    cr = {(True, False): "cmd", (False, True): "res"}.get(frame.command_response, "v1")
    pf = " P/F" if c.p_f else ""
    return f"{frame.source}>{frame.destination} {name} {cr}{pf}"


async def run_kiss(host: str, port: int, link: Link, retry: float = 5.0) -> None:
    """Serve a Link over a KISS TCP port (Dire Wolf's KISSPORT), reconnecting."""
    import kiss

    while True:
        try:
            _transport, protocol = await kiss.create_tcp_connection(host, port)
        except OSError as e:
            log.warning("KISS %s:%d: %s; retrying in %.0f s", host, port, e, retry)
            await asyncio.sleep(retry)
            continue
        log.info("KISS connected to %s:%d", host, port)
        link.attach(protocol.write)
        async for frame in protocol.read():
            link.receive(frame)
        log.warning("KISS connection lost")
        link.attach(None)
        link.drop_all()
        await asyncio.sleep(retry)
