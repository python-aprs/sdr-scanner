"""node-ctl: passes digits to the scanner, and fails closed. The codes
themselves are tested in crates/web, in otp.rs and node/commands.rs."""

import importlib.machinery
import importlib.util
import socket
import threading
from pathlib import Path
from types import SimpleNamespace

import pytest

HERE = Path(__file__).parent.parent


@pytest.fixture
def ctl(tmp_path):
    loader = importlib.machinery.SourceFileLoader("node_ctl", str(HERE / "node-ctl"))
    spec = importlib.util.spec_from_loader("node_ctl", loader)
    m = importlib.util.module_from_spec(spec)
    loader.exec_module(m)
    m.SOCKET = str(tmp_path / "s")
    m.LOCK_CONF = str(tmp_path / "lock-{}.conf")
    m.reload_node = lambda: None
    m.TIMEOUT = 1
    return m


@pytest.fixture
def scanner(ctl):
    """A stand-in for `scanner node request` behind its socket."""
    server = socket.socket(socket.AF_UNIX)
    server.bind(ctl.SOCKET)
    server.listen()
    s = SimpleNamespace(answer=b"ok\n", asked=[])

    def serve():
        while True:
            try:
                conn, _ = server.accept()
            except OSError:
                return
            with conn:
                s.asked.append(conn.recv(100))
                conn.sendall(s.answer)

    threading.Thread(target=serve, daemon=True).start()
    yield s
    server.shutdown(socket.SHUT_RDWR)
    server.close()


def say(ctl, monkeypatch, capsys, digits):
    monkeypatch.setattr("sys.argv", ["node-ctl", "code", "41759", digits])
    assert ctl.main() == 0
    return capsys.readouterr().out


def test_passes_digits_and_word_on(ctl, scanner, monkeypatch, capsys):
    assert say(ctl, monkeypatch, capsys, "12345681") == "ok"
    assert scanner.asked == [b"code 41759 12345681\n"]
    scanner.answer = b"patch 5\n"
    assert say(ctl, monkeypatch, capsys, "12345675") == "patch 5"


@pytest.mark.parametrize("answer", [b"", b"../../etc/x\n", b"ok\nok\n", b"\xff\n"])
def test_odd_answers_are_errors(ctl, scanner, monkeypatch, capsys, answer):
    scanner.answer = answer
    assert say(ctl, monkeypatch, capsys, "12345681") == "error"


def test_no_scanner_accepts_nothing(ctl, monkeypatch, capsys):
    assert say(ctl, monkeypatch, capsys, "12345681") == "error"


@pytest.mark.parametrize("digits", ["", "123456;81", "123456\n81", "٣", "1" * 41])
def test_only_digits_reach_the_scanner(ctl, scanner, monkeypatch, capsys, digits):
    assert say(ctl, monkeypatch, capsys, digits) == "unknown"
    assert scanner.asked == []


def test_lock_needs_the_scanner(ctl, scanner):
    scanner.answer = b"error\n"
    with pytest.raises(ValueError):
        ctl.lock("41759")
    assert not Path(ctl.LOCK_CONF.format("41759")).exists()
    scanner.answer = b"unknown\n"
    ctl.lock("41759")
    assert "link_functions = functions-41759" in Path(ctl.LOCK_CONF.format("41759")).read_text()
    ctl.unlock("41759")
    assert not Path(ctl.LOCK_CONF.format("41759")).exists()


def test_open_commands_go_to_the_scanner(ctl, scanner, monkeypatch):
    monkeypatch.setattr("sys.argv", ["node-ctl", "open", "41759", "91"])
    assert ctl.main() == 0
    assert scanner.asked == [b"open 41759 91\n"]
    scanner.answer = b"error\n"
    assert ctl.main() == 1


def test_parrot_waits_for_the_call_to_end(ctl, monkeypatch):
    states = [("1", "1"), ("0", "1"), ("0", "0")]
    ran = []

    def run(cmd, **_):
        ran.append(cmd[-1])
        if "xnode" not in cmd[-1]:
            return SimpleNamespace(stdout="")
        tx, up = states.pop(0)
        return SimpleNamespace(stdout=f"RPT_TXKEYED={tx}\nRPT_AUTOPATCHUP={up}\n")

    monkeypatch.setattr(ctl.subprocess, "run", run)
    monkeypatch.setattr(ctl.time, "sleep", lambda s: None)
    ctl.parrot("41759")
    assert ran == ["rpt xnode 41759"] * 3 + ["rpt cmd 41759 cop 55"]


def test_speed_dials_are_named_by_their_comments(ctl, tmp_path, monkeypatch, capsys):
    conf = tmp_path / "phone-patch.conf"
    conf.write_text(
        """[phone-patch]
exten => 2,1,Goto(phone-patch-dial,2065550101,1)
exten => 1,1,Goto(phone-patch-dial,2065550100,1)       ; Weather line
;exten => 3,1,Goto(phone-patch-dial,2065550103,1)      ; off
exten => _X,1,Playback(pbx-invalid)                    ; digit not assigned
 same => n,Hangup()
[other]
exten => 4,1,Hangup()
"""
    )
    ctl.PHONE_PATCH = str(conf)
    monkeypatch.setattr("sys.argv", ["node-ctl", "speed-dials"])
    assert ctl.main() == 0
    assert capsys.readouterr().out == "1 Weather line\n2 2065550101\n"


def test_the_shipped_example_has_a_speed_dial(ctl):
    text = (HERE / "phone-patch/phone-patch.conf").read_text()
    assert ctl.speed_dials(text) == [("1", "example number")]
