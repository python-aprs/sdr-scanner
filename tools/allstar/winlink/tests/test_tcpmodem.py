"""winlink-modem --audio-listen with a stand-in for the modem and the node."""

import socket
import subprocess
import sys
import time

import numpy as np
import pytest
from sim import free_port

from winlink_gw.modem import HEADER

# Takes 20 ms, gives 20 ms back, as modem73 and xara do: silence, but half a
# second of a tone once it has heard one end. Says how long the one was.
MODEM = """
import socket, sys
import numpy as np
s = socket.create_connection(("127.0.0.1", int(sys.argv[1])))
f = s.makefile("rb")
heard, quiet, sending, t = 0, 0, 0, np.arange(960) / 48000
tone = (9000 * np.sin(2 * np.pi * 1000 * t)).astype("<i2").tobytes()
while data := f.read(1920):
    if np.abs(np.frombuffer(data, "<i2").astype(int)).max() > 2000:
        heard, quiet = heard + 1, 0
    elif heard:
        quiet += 1
        if quiet == 5:
            print("heard", heard, flush=True)
            heard, sending = 0, 25
    s.sendall(tone if sending else bytes(1920))
    sending = max(0, sending - 1)
"""


@pytest.fixture
def bridge(tmp_path):
    node = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    node.bind(("127.0.0.1", 0))
    node.settimeout(0.3)
    audio, listen = free_port(), free_port()
    (tmp_path / "modem.py").write_text(MODEM)
    cmd = [sys.executable, "-m", "winlink_gw.modem", "--audio-listen", f"127.0.0.1:{audio}"]
    cmd += ["--listen", f"127.0.0.1:{listen}", "--node", f"127.0.0.1:{node.getsockname()[1]}"]
    cmd += ["--tx-gain", "0.5", "--", sys.executable, str(tmp_path / "modem.py"), str(audio)]
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    for line in p.stdout:
        if "the modem is connected" in line:
            break
    yield p, node, ("127.0.0.1", listen)
    p.terminate()
    p.wait(10)
    node.close()


def test_a_burst_each_way(bridge):
    p, node, to = bridge
    tone = 6000 * np.sin(2 * np.pi * 1000 * np.arange(160) / 8000)
    for i in range(30):  # 0.6 s, as app_rpt sends it
        header = HEADER.pack(b"USRP", i, 0, 1, 0, 0, 0, 0)
        node.sendto(header + tone.astype("<i2").tobytes(), to)
        time.sleep(0.02)
    packets, end = [], time.monotonic() + 5
    while time.monotonic() < end:
        try:
            packets.append(node.recv(2048))
        except TimeoutError:
            if packets:
                break
    audio = [x[HEADER.size :] for x in packets if len(x) > HEADER.size]
    loud = [np.abs(np.frombuffer(a, "<i2").astype(int)).max() > 500 for a in audio]
    first, last = loud.index(True), len(loud) - 1 - loud[::-1].index(True)
    assert 24 <= last - first + 1 <= 27 and all(loud[first : last + 1])
    assert first >= 5  # --tx-lead: the radio keys up on silence
    assert len(loud) - 1 - last >= 8  # --tx-tail: what app_rpt cuts is silence
    peak = np.abs(np.frombuffer(audio[first + 5], "<i2").astype(int)).max()
    assert 4300 < peak < 4700  # --tx-gain
    assert len(packets[-1]) == HEADER.size  # and then it unkeys
    p.terminate()
    out = p.stdout.read()
    assert "heard 30" in out or "heard 31" in out or "heard 32" in out, out
    assert p.wait(10) == 0


def test_the_modem_ends(tmp_path):
    cmd = [sys.executable, "-m", "winlink_gw.modem", "--listen", f"127.0.0.1:{free_port()}"]
    cmd += ["--audio-listen", f"127.0.0.1:{free_port()}", "--", sys.executable, "-c", "exit(3)"]
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=20, check=False)
    assert r.returncode == 1 and "exited with 3" in r.stderr  # systemd restarts it
