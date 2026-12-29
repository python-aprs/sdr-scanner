"""A station logs in to the gateway and sends data that the CMS echoes back,
between two of the real modems over a simulated radio. They run with the
settings in deploy/vara.env and deploy/modem73.env. About a minute each:

    WINLINK_XARA=/path/to/xara WINLINK_MODEM73=/path/to/modem73 \\
        uv run --extra test pytest -s tests/test_modems.py

WINLINK_NOISE is the noise under the audio, rms (100; a frame is near 5000).
"""

from __future__ import annotations

import asyncio
import os
import random
import re
import subprocess
import sys
import time
from pathlib import Path

import kiss
import pytest
from ax253.link import LinkEndpoint
from rms import RmsGateway, cli
from sim import PASSWORD, FakeCms, RadioRoom, VaraClient, free_port

GW, USER = "KF7HVM-10", "N0CAL-7"
DEPLOY = Path(__file__).parent.parent / "deploy"


def start_modem(mode: str, program: str, call: str, log, node: int, listen: int):
    """The mode's modem, as packet-mode would run it but on ports of its own.
    Returns it with its host port and the gateway's arguments."""
    text = (DEPLOY / f"{mode}.env").read_text().replace("@call@", call)
    port = free_port()
    text = text.replace(":34004", f":{free_port()}")
    text = re.sub(r"\b(8300|8001)\b", str(port), text)
    text = re.sub(r"/opt/winlink-gw/bin/\S+", program, text)
    env = dict(x.split("=", 1) for x in text.splitlines() if not x.startswith("#"))
    if mode == "vara" and call == GW:  # as packet-mode adds
        env["MODEM_ARGS"] = f"--cw-id {call} " + env["MODEM_ARGS"]
    args = env["MODEM_ARGS"].replace("--rx-feed 127.0.0.1:34002 ", "").split()
    cmd = [sys.executable, "-m", "winlink_gw.modem"]
    cmd += ["--listen", f"127.0.0.1:{listen}", "--node", f"127.0.0.1:{node}", *args]
    p = subprocess.Popen(cmd, stdout=log, stderr=subprocess.STDOUT)
    return p, port, cli.parse_args(["--call", GW, *env["GW_ARGS"].split()])


async def call_vara(port: int):
    client = VaraClient(port, USER)
    await client.open()
    client.command(f"CONNECT {USER} {GW}")
    assert (await client.wait_for("CONNECTED", "DISCONNECTED")).startswith("CONNECTED")
    client.data.client = client  # closing the command port ends the session
    return client.data_in, client.data


async def call_kiss(port: int, config):
    _, protocol = await kiss.create_tcp_connection("127.0.0.1", port)
    endpoint = LinkEndpoint(protocol, USER, config=config)

    async def pump():
        async for _ in protocol.read():
            pass

    task = asyncio.ensure_future(pump())
    reader, writer = await endpoint.connect(GW)
    writer.task = task  # keep it
    return reader, writer


@pytest.mark.parametrize(
    ("mode", "variable", "size"),
    [("vara", "WINLINK_XARA", 3000), ("modem73", "WINLINK_MODEM73", 1400)],
)
def test_session(mode, variable, size, tmp_path):
    program = os.environ.get(variable)
    if not program:
        pytest.skip(f"{variable} isn't set")
    nodes, listens = (free_port(), free_port()), (free_port(), free_port())
    room = RadioRoom(
        list(zip(nodes, listens, strict=True)), noise=float(os.environ.get("WINLINK_NOISE", "100"))
    )
    room.start()
    logs = [open(tmp_path / f"{x}.log", "w") for x in ("gateway", "station")]  # noqa: SIM115
    modems = [
        start_modem(mode, program, call, logs[i], nodes[i], listens[i])
        for i, call in enumerate((GW, USER))
    ]
    (_, _, args), (_, port, _) = modems
    rng = random.Random(7)
    payload = bytes(rng.choice(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 \r") for _ in range(size))
    payload += b"\rBYE\r"

    async def main() -> float:
        fake = FakeCms()
        cms = f"127.0.0.1:{await fake.start()}"
        gw = RmsGateway(GW, PASSWORD, cms_servers=[cms], grid="CN87")
        task = asyncio.ensure_future(cli.run(gw, args))
        try:
            while not gw.interface_up:
                await asyncio.sleep(0.1)
            await asyncio.sleep(1)
            if mode == "vara":
                reader, writer = await call_vara(port)
            else:
                config = cli.LinkConfig(n1=args.paclen, k=args.window, t1=args.t1, n2=args.retries)
                reader, writer = await call_kiss(port, config)
            await reader.readuntil(b"CMS via KF7HVM-10 >\r")
            assert fake.logins == [f"{USER} {GW}"]
            started = time.monotonic()
            writer.write(payload)
            assert await reader.readexactly(len(payload)) == payload
            return time.monotonic() - started
        finally:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)

    try:
        took = asyncio.run(asyncio.wait_for(main(), 150))
    finally:
        room.stop = True
        for p, *_ in modems:
            p.terminate()
            p.wait(10)
    bps = 2 * 8 * len(payload) / took
    air = ", ".join(f"{x:.0f}" for x in room.airtime)
    print(f"{mode}: {bps:.0f} bit/s, {air} s transmitted, {room.keyups} keyups")
