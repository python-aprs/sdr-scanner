"""node-guard: stops Asterisk when a node transmits too much, whichever one."""

import os
import signal
import subprocess
import time
from pathlib import Path

import pytest

GUARD = Path(__file__).parent.parent / "node-guard"
ASTERISK = """#!/bin/bash
# "rpt stats <node>": the next line of that node's file, the last one for good.
f="$HERE/$(sed 's/.* //' <<<"$2")"
read -r keyups secs < "$f" || exit 1
[ "$(wc -l < "$f")" -gt 1 ] && sed -i 1d "$f"
[ "$keyups" = down ] && exit 1
printf 'Keyups since system initialization...............: %s\\n' "$keyups"
printf 'TX time since system initialization..............: 00:00:%02d:0\\n' "$secs"
"""
SYSTEMCTL = """#!/bin/bash
[ "$1" = is-active ] && { [ -e "$HERE/packet" ]; exit; }
echo "$@" >> "$HERE/did"
"""


@pytest.fixture
def guard(tmp_path):
    for name, text in (("asterisk", ASTERISK), ("systemctl", SYSTEMCTL)):
        (tmp_path / name).write_text(text)
        (tmp_path / name).chmod(0o755)

    def run(**nodes):
        for node, lines in nodes.items():
            (tmp_path / node[1:]).write_text("".join(f"{x}\n" for x in lines))
        path = f"{tmp_path}:{os.environ['PATH']}"
        env = {"PATH": path, "HERE": str(tmp_path), "NODE_GUARD_EVERY": "0.05"}
        env["PACKET_MODE_ENV"] = str(tmp_path / "mode")
        cmd = [GUARD, *(n[1:] for n in nodes)]
        p = subprocess.Popen(cmd, env=env, stdout=subprocess.DEVNULL, start_new_session=True)
        time.sleep(1)
        # With its children: a stray fake asterisk would eat the next run's lines.
        os.killpg(p.pid, signal.SIGKILL)
        p.wait()
        did = tmp_path / "did"
        return did.read_text().splitlines() if did.exists() else []

    run.here = tmp_path
    return run


def test_normal_use_is_left_alone(guard):
    assert guard(n1=["5 40", "12 58", "down 0", "3 20"], n2=["1 1"]) == []


def test_too_many_keyups_or_too_long_stops_asterisk(guard):
    assert guard(n1=["1 1"], n2=["1 1", "10 5"]) == ["stop asterisk"]


def test_too_long(guard):
    assert guard(n1=["1 1", "2 55"]) == ["stop asterisk"]


def test_what_was_before_the_guard_started_does_not_count(guard):
    assert guard(n1=["59 40", "60 45"]) == []
    assert guard(n1=["59 40", "68 45"]) == ["stop asterisk"]


def test_packets_key_often(guard):
    (guard.here / "packet").touch()
    assert guard(n1=["1 1", "50 20"]) == []


@pytest.mark.parametrize("mode", ["vara", "modem73"])
def test_other_modems_send_longer(guard, mode):
    (guard.here / "mode").write_text(f"MODE={mode}\nGW_ARGS=\n")
    assert guard(n1=["1 1", "9 56"]) == ["stop asterisk"]  # not running
    (guard.here / "did").unlink()
    (guard.here / "packet").touch()
    assert guard(n1=["1 1", "9 56"]) == []
    assert guard(n1=["1 0", "9 59"]) == ["stop asterisk"]


def test_packet_mode_does_not(guard):
    (guard.here / "mode").write_text("MODE=packet\n")
    (guard.here / "packet").touch()
    assert guard(n1=["1 1", "9 56"]) == ["stop asterisk"]
