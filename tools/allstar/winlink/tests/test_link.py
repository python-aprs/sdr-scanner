import asyncio

import numpy as np
from ax253 import Address, Frame

from winlink_gw import cms
from winlink_gw.ax25link import DISC, DM, REJ, RR, SABM, SABME, UA, Link, LinkParams
from winlink_gw.modem import Resampler

GW = Address.from_str("KF7HVM-10")
USER = Address.from_str("N0CALL-7")


def frame(control, info=None, command=True, path=()):
    path = [Address.from_str(p) for p in path]
    if path:
        path[-1] = path[-1].evolve(a7_hldc=True)
    return Frame(
        destination=GW,
        source=USER.evolve(a7_hldc=not path),
        path=path,
        control=control,
        pid=b"\xf0" if info is not None else None,
        info=info or b"",
        command_response=(True, False) if command else (False, True),
    )


def i_frame(ns, nr, data, poll=False):
    return frame((nr << 5) | (0x10 if poll else 0) | (ns << 1), data)


class Harness:
    def __init__(self, **params):
        self.sent: list[Frame] = []
        self.conns = []
        self.link = Link(self.sent.append, [GW], self.conns.append, LinkParams(**params))

    def take(self):
        out, self.sent[:] = list(self.sent), []
        return [(f.control.ftype.name, f.control.v[0]) for f in out], out


def run(coro):
    return asyncio.run(coro)


def test_connect_data_disconnect():
    async def main():
        h = Harness()
        h.link.receive(frame(SABM | 0x10))
        kinds, _ = h.take()
        assert kinds == [("U_UA", UA | 0x10)]
        conn = h.conns[0]
        h.link.receive(i_frame(0, 0, b"hello", poll=True))
        assert await conn.read() == b"hello"
        kinds, _ = h.take()
        assert kinds == [("S_RR", (1 << 5) | 0x10 | RR)]  # F=1, N(R)=1
        conn.write(b"x" * 300)
        kinds, frames = h.take()
        assert [k for k, _ in kinds] == ["I", "I", "I"]
        assert [len(f.info) for f in frames] == [128, 128, 44]
        assert [f.control.n_s for f in frames] == [0, 1, 2]
        assert all(f.control.n_r == 1 for f in frames)
        assert frames[0].command_response == (True, False)
        h.link.receive(frame((3 << 5) | RR, command=False))
        assert conn.pending == 0
        conn.close()
        kinds, _ = h.take()
        assert kinds == [("U_DISC", DISC | 0x10)]
        h.link.receive(frame(UA | 0x10, command=False))
        assert conn.closed.is_set()
        assert await conn.read() == b""
        assert h.link.connections == {}

    run(main())


def test_sabme_gets_frmr_and_strangers_get_dm():
    async def main():
        h = Harness()
        h.link.receive(frame(SABME | 0x10))
        kinds, frames = h.take()
        assert kinds[0][0] == "U_FRMR" and frames[0].info[0] == SABME | 0x10
        h.link.receive(i_frame(0, 0, b"?", poll=True))
        kinds, _ = h.take()
        assert kinds == [("U_DM", DM | 0x10)]
        assert not h.conns

    run(main())


def test_out_of_sequence_rejects_once():
    async def main():
        h = Harness()
        h.link.receive(frame(SABM | 0x10))
        h.take()
        h.link.receive(i_frame(1, 0, b"b"))
        h.link.receive(i_frame(2, 0, b"c"))
        kinds, _ = h.take()
        assert kinds == [("S_REJ", REJ)]  # once, N(R)=0
        h.link.receive(i_frame(0, 0, b"a"))
        h.link.receive(i_frame(1, 0, b"b", poll=True))
        conn = h.conns[0]
        assert [await conn.read(), await conn.read()] == [b"a", b"b"]

    run(main())


def test_rej_goes_back_and_t1_polls():
    async def main():
        h = Harness(t1_base=0.05, baud=10**9)
        h.link.receive(frame(SABM | 0x10))
        h.take()
        conn = h.conns[0]
        conn.write(b"a" * 128 * 3)
        h.take()
        # They got frame 0 only.
        h.link.receive(frame((1 << 5) | REJ, command=False))
        _, frames = h.take()
        assert [f.control.n_s for f in frames] == [1, 2]
        # Nothing more heard: T1 resends the oldest with a poll.
        await asyncio.sleep(0.1)
        _, frames = h.take()
        assert frames[0].control.n_s == 1 and frames[0].control.p_f
        # The answer to the poll: they have everything.
        h.link.receive(frame((3 << 5) | 0x10 | RR, command=False))
        assert conn.pending == 0 and not conn.timer_recovery
        assert conn.retries >= 1

    run(main())


def test_reply_goes_back_through_digipeater():
    async def main():
        h = Harness()
        h.link.receive(frame(SABM | 0x10, path=["DIGI*"]))
        _, frames = h.take()
        assert [str(p) for p in frames[0].path] == ["DIGI"]
        # Not yet repeated: not ours to answer.
        h.link.receive(frame(SABM | 0x10, path=["OTHER"]))
        assert len(h.conns) == 1 and not h.take()[0]

    run(main())


def test_link_gives_up_after_n2():
    async def main():
        h = Harness(t1_base=0.01, baud=10**9, n2=2)
        h.link.receive(frame(SABM | 0x10))
        conn = h.conns[0]
        conn.write(b"x")
        await asyncio.sleep(0.2)
        assert conn.closed.is_set()
        kinds, _ = h.take()
        assert kinds[-1][0] == "U_DM"

    run(main())


def test_challenge_response_byte_orders():
    # wl2k-go's secureLoginResponse for these inputs.
    # wl2k-go's fbb/secure_test.go vectors
    assert cms.challenge_response("23753528", "FOOBAR", "wl2k") == "72768415"
    assert cms.challenge_response("23753528", "FooBar", "wl2k") == "95074758"
    rmsgw = cms.challenge_response("23753528", "FOOBAR", "rmsgw")
    assert len(rmsgw) == 8 and rmsgw.isdigit() and rmsgw != "72768415"


def test_resampler_round_trip():
    """8 kHz -> 24 kHz -> 8 kHz keeps an AFSK tone and adds nothing else."""
    t = np.arange(8000) / 8000
    x = 10000 * np.sin(2 * np.pi * 1200 * t)
    up, down = Resampler(up=3), Resampler(down=3)
    y = np.concatenate([down(up(x[i : i + 160])) for i in range(0, 8000, 160)])[400:]
    t = t[400:]
    basis = np.stack([np.sin(2 * np.pi * 1200 * t), np.cos(2 * np.pi * 1200 * t)], 1)
    coef, *_ = np.linalg.lstsq(basis, y, rcond=None)
    residual = y - basis @ coef
    assert abs(np.hypot(*coef) - 10000) < 300
    assert np.sqrt(np.mean(residual**2)) < 100
