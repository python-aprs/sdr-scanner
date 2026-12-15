"""A station calls the gateway through two Dire Wolf modems and a lossy
simulated radio channel, logs in to a stand-in CMS, and sends data that the
CMS echoes back. Needs direwolf on PATH; takes a minute or two.

    WINLINK_E2E_LOSS=0.02 uv run --extra test pytest -s tests/test_e2e.py
"""

from __future__ import annotations

import argparse
import asyncio
import logging
import os
import random
import shutil
import subprocess
import sys

import pytest
from ax253.link import LinkConfig
from sim import PASSWORD, AgwClient, FakeCms, Room

from winlink_gw import cms
from winlink_gw.gateway import Gateway, run_kiss

pytestmark = pytest.mark.skipif(shutil.which("direwolf") is None, reason="needs direwolf")

GW = "KF7HVM-10"
USER = "N0CALL-7"
DIREWOLF = """\
ADEVICE stdin winlink_tx
ARATE 24000
ACHANNELS 1
CHANNEL 0
MYCALL {call}
MODEM 1200
TXDELAY 30
TXTAIL 5
KISSPORT {kiss}
AGWPORT {agw}
PACLEN 128
MAXFRAME 4
FRACK 4
RETRY 15
FULLDUP ON
"""


def free_port() -> int:
    """A free TCP port Dire Wolf accepts (1024-49151)."""
    import socket

    for port in random.sample(range(20000, 40000), 50):
        with socket.socket() as s:
            try:
                s.bind(("127.0.0.1", port))
            except OSError:
                continue
            return port
    raise RuntimeError("no free port")


def start_modem(tmp, name, call, kiss, agw, node, listen):
    conf = tmp / f"{name}.conf"
    conf.write_text(DIREWOLF.format(call=call, kiss=kiss, agw=agw))
    log = open(tmp / f"{name}.log", "w")  # noqa: SIM115 (the modem outlives this call)
    return subprocess.Popen(
        [
            sys.executable,
            "-m",
            "winlink_gw.modem",
            "--direwolf-conf",
            str(conf),
            "--listen",
            f"127.0.0.1:{listen}",
            "--node",
            f"127.0.0.1:{node}",
            "--tx-gain",
            "0.3",
        ],
        stdout=log,
        stderr=subprocess.STDOUT,
    )


async def call_gateway(agw_port: int, payload: bytes) -> tuple[bytes, bytes]:
    client = AgwClient(agw_port)
    for _ in range(50):
        try:
            await client.open()
            break
        except OSError:
            await asyncio.sleep(0.2)
    client.send(b"X", USER)
    client.send(b"C", USER, GW)
    received = b""
    connected = False
    sent = False
    while True:
        kind, data = await asyncio.wait_for(client.recv(), 600)
        if kind == b"C":
            connected = True
        elif kind == b"D":
            received += data
            if not sent and received.rstrip().endswith(b">"):
                banner = received
                received = b""
                for i in range(0, len(payload), 256):
                    client.send(b"D", USER, GW, payload[i : i + 256])
                sent = True
        elif kind == b"d":
            break
    assert connected
    return banner, received


def test_session_through_gateway(tmp_path):
    loss = float(os.environ.get("WINLINK_E2E_LOSS", "0.002"))
    handler = logging.FileHandler(tmp_path / "gateway.log")
    handler.setFormatter(logging.Formatter("%(asctime)s %(name)s %(message)s"))
    for name in ("winlink_gw", "ax253.link"):
        logging.getLogger(name).addHandler(handler)
        logging.getLogger(name).setLevel(logging.DEBUG)
    kiss, agw = free_port(), free_port()
    room = Room([(32101, 34101), (32102, 34102)], loss=loss)
    room.start()
    modems = [
        start_modem(tmp_path, "gw", GW, kiss, 0, 32101, 34101),
        start_modem(tmp_path, "user", USER, 0, agw, 32102, 34102),
    ]
    rng = random.Random(7)
    payload = bytes(rng.choice(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 \r") for _ in range(2500))
    payload += b"\rBYE\r"

    async def main():
        fake = FakeCms()
        port = await fake.start()
        args = argparse.Namespace(
            call=GW,
            cms=[f"127.0.0.1:{port}"],
            grid="CN87",
            banner=None,
            idle_exit=0,
            post_office="off",
        )
        gw = Gateway(args, PASSWORD)
        gw.servers = [cms.CmsServer("127.0.0.1", port)]
        config = LinkConfig(t1=6.0, n2=15)
        kiss_task = asyncio.ensure_future(run_kiss(gw, "127.0.0.1", kiss, config, retry=0.5))
        try:
            banner, echoed = await call_gateway(agw, payload)
        finally:
            kiss_task.cancel()
        return fake, banner, echoed

    try:
        fake, banner, echoed = asyncio.run(main())
    finally:
        room.stop = True
        for m in modems:
            m.terminate()
            m.wait(10)
    print(f"room: {room.packets} packets, {room.dropped} dropped")
    assert banner.startswith(f"{GW} - Winlink RMS gateway (CN87)\r".encode())
    assert b"[WL2K-5.0-B2FWIHJM$]" in banner and b";;;;;;" not in banner
    assert fake.refused == 0  # wl2k-go's byte order is tried first
    assert fake.logins == [f"{USER} {GW}"]
    assert echoed == payload
