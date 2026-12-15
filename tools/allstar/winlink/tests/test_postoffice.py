"""Post office mode: LZHUF, the message store, and B2F sessions.

The interop tests run wl2k-go's fbb package (the B2F code Pat uses) as the
client, built from tests/b2fclient; they're skipped where Go isn't installed.
"""

import asyncio
import os
import shutil
import subprocess

import pytest

from winlink_gw import cms, gateway, lzhuf, postoffice

HERE = os.path.dirname(__file__)

# wl2k-go's lzhuf_test.go samples (B2 format, with the CRC).
SAMPLES = [
    (b"\n", bytes([0xE, 0x8F, 0x1, 0, 0, 0, 0xCB, 0x0])),
    (b"foo", bytes([0xB6, 0x47, 0x3, 0, 0, 0, 0xF9, 0x7E, 0xF1, 0x0])),
    (b"bar", bytes([0xC7, 0xEF, 0x03, 0, 0, 0, 0xF7, 0x7B, 0x7F, 0xC0])),
    (
        b"The quick brown fox jumps over the lazy dog\r\nThe quick brown fox jumps over the lazy dog",
        bytes.fromhex(
            "762558000000f07d3e3acfe80fd7dff7c2f77fbf607fab7f2ba04b7f6c0fcff3ff55602c3bba"
            "802303df8f68302d3f0aff3cce5bf22c"
        ),
    ),
]


@pytest.mark.parametrize(("plain", "packed"), SAMPLES)
def test_lzhuf_matches_wl2k_go(plain, packed):
    assert lzhuf.compress(plain) == packed
    assert lzhuf.decompress(packed) == plain


def test_lzhuf_round_trip_and_damage():
    text = b"".join(b"Line %d of a longer message, with repeats.\r\n" % i for i in range(300))
    packed = lzhuf.compress(text)
    assert len(packed) < len(text) // 3
    assert lzhuf.decompress(packed) == text
    assert lzhuf.decompress(lzhuf.compress(b"")) == b""
    with pytest.raises(lzhuf.ChecksumError):
        lzhuf.decompress(packed[:-5] + b"xxxxx")


def message(mid, sender, to, subject, body):
    body = body.encode()
    head = [f"Mid: {mid}", "Date: 2026/12/15 06:00", "Type: Private", f"From: {sender}"]
    head += [f"To: {a}" for a in to]
    head += [f"Subject: {subject}", f"Mbo: {sender}", f"Body: {len(body)}"]
    return ("\r\n".join(head) + "\r\n\r\n").encode() + body + b"\r\n"


def test_store_routes_by_account(tmp_path):
    store = postoffice.Store(str(tmp_path / "po.sqlite"))
    raw = message("AAA1", "W7DG", ["n7dem@winlink.org", "SMTP:x@example.com", "KF7HVM"], "hi", "x")
    store.add(raw, via="W7DG")
    assert [m.mid for m in store.pending(["N7DEM"])] == ["AAA1"]
    assert [m.mid for m in store.pending(["W7DG"])] == []
    store.delivered("AAA1", ["N7DEM"])
    assert store.pending(["N7DEM"]) == []
    assert [m.mid for m in store.pending(["KF7HVM"])] == ["AAA1"]
    waiting = [row[5] for row in store.listing() if row[6] is None]
    assert waiting == ["KF7HVM", "SMTP:x@example.com"]
    assert store.expire(30, now=1e12) == 1
    assert store.listing() == []


class Client:
    """A minimal B2F client: the station's side, in Python."""

    def __init__(self, reader, writer):
        self.r, self.w = reader, writer

    async def line(self):
        return (await self.r.readuntil(b"\r")).decode().strip("\r\n")

    def send(self, *lines):
        self.w.write("".join(x + "\r" for x in lines).encode())

    async def to_prompt(self):
        while not (await self.line()).endswith(">"):
            pass

    async def propose(self, msgs):
        lines = [f"FC EM {mid} {len(raw)} {len(lzhuf.compress(raw))} 0" for mid, raw in msgs]
        self.send(*lines, f"F> {postoffice.checksum(lines):02X}")
        answer = await self.line()
        for (mid, raw), a in zip(msgs, answer[3:], strict=True):
            if a == "+":
                z = lzhuf.compress(raw)
                title = mid.encode()
                block = bytes([1, len(title) + 3]) + title + b"\x000\x00"
                block += bytes([2, len(z)]) + z + bytes([4, -sum(z) & 0xFF])
                self.w.write(block)
        return answer

    async def take(self):
        """The gateway's turn: accept everything it proposes."""
        props = []
        while True:
            line = await self.line()
            if line.startswith("FC"):
                props.append(line.split())
            elif line in ("FF", "FQ"):
                return line, []
            elif line.startswith("F>"):
                break
        self.send("FS " + "+" * len(props))
        got = []
        for p in props:
            assert await self.r.readexactly(1) == b"\x01"
            await self.r.readexactly((await self.r.readexactly(1))[0])
            data = b""
            while (c := await self.r.readexactly(1)) == b"\x02":
                data += await self.r.readexactly((await self.r.readexactly(1))[0])
            assert c == b"\x04"
            await self.r.readexactly(1)
            assert len(data) == int(p[4])
            got.append(lzhuf.decompress(data))
        return "msgs", got


async def run_server(store, users):
    """A post office per user on its own port (the call comes from AX.25 in use)."""
    servers = {}
    for user in users:

        async def handle(r, w, user=user):
            await postoffice.serve(r, w, store, "N7DEM-11", user)
            w.close()

        srv = await asyncio.start_server(handle, "127.0.0.1", 0)
        servers[user] = srv
    return servers


def port(srv):
    return srv.sockets[0].getsockname()[1]


def test_session_delivers_between_stations(tmp_path):
    async def main():
        store = postoffice.Store(str(tmp_path / "po.sqlite"))
        servers = await run_server(store, ["W7DG", "N7DEM"])

        r, w = await asyncio.open_connection("127.0.0.1", port(servers["W7DG"]))
        c = Client(r, w)
        await c.to_prompt()
        c.send("[Test-1.0-B2FHM$]", "; N7DEM-11 DE W7DG")
        raw = message("MSG1", "W7DG", ["N7DEM"], "Meet", "At the hall at 7.")
        assert await c.propose([("MSG1", raw)]) == "FS +"
        assert await c.take() == ("FF", [])
        c.send("FQ")
        w.close()

        r, w = await asyncio.open_connection("127.0.0.1", port(servers["N7DEM"]))
        c = Client(r, w)
        await c.to_prompt()
        c.send("[Test-1.0-B2FHM$]", "FF")
        assert await c.take() == ("msgs", [raw])
        c.send("FF")
        assert await c.line() == "FQ"
        w.close()
        await asyncio.sleep(0.1)
        assert store.pending(["N7DEM"]) == []
        # The same message again is turned away as already here.
        r, w = await asyncio.open_connection("127.0.0.1", port(servers["W7DG"]))
        c = Client(r, w)
        await c.to_prompt()
        c.send("[Test-1.0-B2FHM$]")
        assert await c.propose([("MSG1", raw)]) == "FS -"
        w.close()
        for s in servers.values():
            s.close()

    asyncio.run(main())


@pytest.fixture(scope="module")
def b2fclient(tmp_path_factory):
    if not shutil.which("go"):
        pytest.skip("needs Go to build the wl2k-go test client")
    out = tmp_path_factory.mktemp("bin") / "b2fclient"
    subprocess.run(["go", "build", "-o", str(out), "."], cwd=f"{HERE}/b2fclient", check=True)
    return str(out)


async def client(exe, call, addr, mbox, *args):
    proc = await asyncio.create_subprocess_exec(
        exe, "-call", call, "-target", "N7DEM-11", "-addr", addr, "-mbox", mbox, *args,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )  # fmt: skip
    out, err = await asyncio.wait_for(proc.communicate(), 30)
    assert proc.returncode == 0, err.decode()
    return out.decode()


def test_wl2k_go_client_through_the_gateway(tmp_path, b2fclient):
    """Gateway.serve with the CMS down: wl2k-go stations swap mail via the post office."""

    class Writer:  # what ax253.link hands the gateway: peername is the callsign
        def __init__(self, w, call):
            self.w, self.call = w, call

        def __getattr__(self, name):
            return getattr(self.w, name)

        def get_extra_info(self, name, default=None):
            return self.call if name == "peername" else self.w.get_extra_info(name, default)

    async def main():
        args = gateway.parse_args(
            ["--call", "N7DEM-11", "--cms", "127.0.0.1:1", "--store", str(tmp_path / "po.sqlite")]
        )
        gw = gateway.Gateway(args, "secret")
        ports = {}
        for call in ("W7DG", "N7DEM", "KF7HVM"):

            async def handle(r, w, call=call):
                await gw.serve(r, Writer(w, call))

            srv = await asyncio.start_server(handle, "127.0.0.1", 0)
            ports[call] = f"127.0.0.1:{port(srv)}"
        out = await client(
            b2fclient, "W7DG", ports["W7DG"], str(tmp_path / "w7dg"),
            "-to", "N7DEM,SMTP:someone@example.com", "-subject", "Post office test",
        )  # fmt: skip
        assert "SENT 1 RECEIVED 0" in out
        out = await client(b2fclient, "KF7HVM", ports["KF7HVM"], str(tmp_path / "kf7hvm"))
        assert "RECEIVED 0" in out
        out = await client(b2fclient, "N7DEM", ports["N7DEM"], str(tmp_path / "n7dem"))
        assert "INBOX W7DG | Post office test | Hello from the test." in out
        out = await client(b2fclient, "N7DEM", ports["N7DEM"], str(tmp_path / "n7dem2"))
        assert "RECEIVED 0" in out
        # ;FW: KF7HVM asks for N7DEM's mail too (a second account on one radio).
        raw = message("MSG2", "W7DG", ["N7DEM"], "Second", "Again.")
        gw.store.add(raw, via="W7DG")
        out = await client(
            b2fclient, "KF7HVM", ports["KF7HVM"], str(tmp_path / "kf7hvm2"), "-fw", "N7DEM"
        )
        assert "INBOX W7DG | Second | Again." in out

    asyncio.run(main())


def test_cms_down_is_told_apart_from_a_refusal():
    async def main():
        with pytest.raises(cms.Unreachable):
            await cms.login([cms.CmsServer.parse("127.0.0.1:1")], "W7DG", "N7DEM-11", "x", 2)

    asyncio.run(main())


def test_parse_answers():
    assert postoffice.parse_answers("+-=", 3) == [("+", 0), ("-", 0), ("=", 0)]
    assert postoffice.parse_answers("!120+", 2) == [("+", 120), ("+", 0)]
    with pytest.raises(postoffice.ProtocolError):
        postoffice.parse_answers("+", 2)
