"""radio-otp: passes digits to the scanner, and fails closed. The codes
themselves are tested in crates/web/src/otp.rs and commands.rs."""

import importlib.machinery
import importlib.util
import socket
import threading
from pathlib import Path
from types import SimpleNamespace

import pytest

HERE = Path(__file__).parent.parent


@pytest.fixture
def otp(tmp_path):
    loader = importlib.machinery.SourceFileLoader("radio_otp", str(HERE / "radio-otp"))
    spec = importlib.util.spec_from_loader("radio_otp", loader)
    m = importlib.util.module_from_spec(spec)
    loader.exec_module(m)
    m.SOCKET = str(tmp_path / "s")
    m.LOCK_CONF = str(tmp_path / "lock.conf")
    m.reload_node = lambda: None
    m.TIMEOUT = 1
    return m


@pytest.fixture
def scanner(otp):
    """A stand-in for `scanner node-code` behind its socket."""
    server = socket.socket(socket.AF_UNIX)
    server.bind(otp.SOCKET)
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


def say(otp, monkeypatch, capsys, digits):
    monkeypatch.setattr("sys.argv", ["radio-otp", "check", digits])
    assert otp.main() == 0
    return capsys.readouterr().out


def test_passes_digits_and_word_on(otp, scanner, monkeypatch, capsys):
    assert say(otp, monkeypatch, capsys, "12345684") == "ok"
    assert scanner.asked == [b"12345684\n"]
    scanner.answer = b"patch 5\n"
    assert say(otp, monkeypatch, capsys, "12345675") == "patch 5"


@pytest.mark.parametrize("answer", [b"", b"../../etc/x\n", b"ok\nok\n", b"\xff\n"])
def test_odd_answers_are_errors(otp, scanner, monkeypatch, capsys, answer):
    scanner.answer = answer
    assert say(otp, monkeypatch, capsys, "12345684") == "error"


def test_no_scanner_accepts_nothing(otp, monkeypatch, capsys):
    assert say(otp, monkeypatch, capsys, "12345684") == "error"


@pytest.mark.parametrize("digits", ["", "123456;84", "123456\n84", "٣", "1" * 41])
def test_only_digits_reach_the_scanner(otp, scanner, monkeypatch, capsys, digits):
    assert say(otp, monkeypatch, capsys, digits) == "unknown"
    assert scanner.asked == []


def test_lock_needs_the_scanner(otp, scanner):
    scanner.answer = b"error\n"
    with pytest.raises(ValueError):
        otp.lock()
    assert not Path(otp.LOCK_CONF).exists()
    scanner.answer = b"unknown\n"
    otp.lock()
    assert "link_functions = functions-locked" in Path(otp.LOCK_CONF).read_text()
    otp.unlock()
    assert not Path(otp.LOCK_CONF).exists()
