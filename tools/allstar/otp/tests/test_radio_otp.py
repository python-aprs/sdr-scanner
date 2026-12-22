"""radio-otp: codes work once, survive a wrong clock, and lock out guessing."""

import base64
import importlib.machinery
import importlib.util
import json
from pathlib import Path

import pytest

HERE = Path(__file__).parent.parent
KEY = b"12345678901234567890"  # the RFCs' test key
NOW = 1_800_000_000


@pytest.fixture
def otp(tmp_path):
    loader = importlib.machinery.SourceFileLoader("radio_otp", str(HERE / "radio-otp"))
    spec = importlib.util.spec_from_loader("radio_otp", loader)
    m = importlib.util.module_from_spec(spec)
    loader.exec_module(m)
    conf = (HERE / "radio-otp.conf").read_text().replace("#7X", "7X")
    (tmp_path / "radio-otp.conf").write_text(conf)
    m.CONF = str(tmp_path / "radio-otp.conf")
    m.STATE_DIR = m.RUN_DIR = str(tmp_path)
    m.LOCK_CONF = str(tmp_path / "lock.conf")
    m.clock_ok = lambda: m.synced
    m.synced = True
    state = {
        "totp_secret": base64.b32encode(KEY).decode(),
        "totp_last": 0,
        "backup_secret": base64.b32encode(b"another key, 20 byte").decode(),
        "backup_next": 0,
    }
    (tmp_path / "state.json").write_text(json.dumps(state))
    m.ran = []
    m.go = lambda digits, now=NOW, up=1000: m.check(digits, now, up, m.ran.append)
    m.totp = lambda now=NOW: m.hotp(KEY, now // 30)
    m.backup_code = lambda n: m.hotp(b"another key, 20 byte", n)
    return m


def wrong(m, now=NOW):
    good = {m.hotp(KEY, now // 30 + d) for d in (-1, 0, 1)} | {m.backup_code(n) for n in range(20)}
    return next(c for c in ("000000", "111111", "222222") if c not in good)


def test_rfc_vectors(otp):
    assert [otp.hotp(KEY, n) for n in range(3)] == ["755224", "287082", "359152"]  # RFC 4226
    for t, code in [(59, "287082"), (1111111109, "081804"), (20000000000, "353130")]:  # RFC 6238
        assert otp.hotp(KEY, t // 30) == code


def test_runs_the_command_once(otp):
    code = otp.totp()
    assert otp.go(code + "84") == "ok"
    assert otp.ran == [["/usr/local/bin/packet-mode", "on"]]
    assert otp.go(code + "84") == "bad"
    assert otp.go(code + "71") == "bad"  # nor any other command
    assert len(otp.ran) == 1


def test_window(otp):
    assert otp.go(otp.totp(NOW - 60) + "84") == "bad"
    assert otp.go(otp.totp(NOW + 30) + "84") == "ok"
    # Codes older than the newest one used are gone too: they may have been overheard.
    assert otp.go(otp.totp(NOW) + "84") == "bad"


def test_commands(otp):
    assert otp.go(otp.totp() + "32560") == "ok"
    assert otp.ran == [["/usr/sbin/asterisk", "-rx", "rpt cmd 41759 ilink 3 2560"]]
    assert otp.go(otp.totp(NOW + 90) + "75", NOW + 90) == "patch 5"
    assert len(otp.ran) == 1


@pytest.mark.parametrize("tail", ["85", "712", "7", "", "3", "3;id", "84x", "٣"])
def test_unknown_commands_keep_the_code(otp, tail):
    assert otp.go(otp.totp() + tail) == "unknown"
    assert otp.go(otp.totp() + "84") == "ok"


def test_unset_clock_needs_a_backup_code(otp):
    otp.synced = False
    assert otp.go(otp.totp() + "84") == "clock"
    assert otp.go(otp.backup_code(0) + "84") == "ok"
    assert otp.go(otp.backup_code(0) + "84") == "clock"
    assert otp.go(otp.backup_code(2) + "84") == "ok"  # skipping one is fine
    assert otp.go(otp.backup_code(1) + "84") == "clock"  # and drops it
    otp.synced = True
    assert otp.go(otp.backup_code(3) + "84") == "ok"


def test_backup_list_ends(otp):
    for n in range(20):
        assert otp.go(otp.backup_code(n) + "84") == "ok"
    assert otp.go(otp.backup_code(20) + "84") == "bad"


def test_lockout_doubles_and_resets(otp):
    up = 1000
    for lockout in (300, 600, 1200, 2400, 3600, 3600):
        for _ in range(4):
            assert otp.go(wrong(otp) + "84", up=up) == "bad"
        assert otp.go(wrong(otp) + "84", up=up) == "locked"
        assert otp.go(otp.totp() + "84", up=up + lockout - 1) == "locked"
        up += lockout
    assert otp.go(otp.totp() + "84", up=up) == "ok"
    for _ in range(4):
        assert otp.go(wrong(otp) + "84", up=up) == "bad"
    assert otp.go(wrong(otp) + "84", up=up) == "locked"
    assert otp.go(otp.backup_code(0) + "84", up=up + 300) == "ok"


def test_nothing_runs_unless_the_use_is_saved(otp):
    def full(path, data):
        raise OSError("no space left on device")

    otp.save = full
    with pytest.raises(OSError):
        otp.go(otp.totp() + "84")
    assert otp.ran == []


def test_lock_needs_a_secret(otp, tmp_path):
    otp.reload_node = lambda: None
    otp.lock()
    assert "\nfunctions = functions-locked\n" in Path(otp.LOCK_CONF).read_text()
    otp.unlock()
    (tmp_path / "state.json").unlink()
    with pytest.raises(otp.Error):
        otp.lock()
    assert not Path(otp.LOCK_CONF).exists()


def add_user(m, name, key):
    m.update_users(
        lambda users: users.update(
            {
                name: {
                    "totp_secret": base64.b32encode(key).decode(),
                    "totp_last": 0,
                    "backup_secret": base64.b32encode(key[::-1]).decode(),
                    "backup_next": 0,
                }
            }
        )
    )


def test_users_are_separate(otp, tmp_path):
    """The fixture's state is the old single-user file; it becomes masen's."""
    key = b"a third key, 20 byte"
    old = otp.totp()
    assert otp.go(old + "84") == "ok"
    add_user(otp, "sam", key)
    assert otp.go(old + "84") == "bad"  # still used up
    assert otp.go(otp.hotp(key, NOW // 30) + "84") == "ok"  # sam's own, same half minute
    assert otp.go(otp.hotp(key, NOW // 30) + "84") == "bad"
    assert otp.go(otp.hotp(key[::-1], 0) + "84") == "ok"
    assert otp.go(otp.backup_code(0) + "84") == "ok"
    users = json.loads((tmp_path / "state.json").read_text())["users"]
    assert [u["backup_next"] for u in users.values()] == [1, 1]


def test_removed_user(otp, tmp_path):
    key = b"a third key, 20 byte"
    add_user(otp, "sam", key)
    with pytest.raises(otp.Error):
        otp.remove("alex")
    otp.remove("sam")
    assert otp.go(otp.hotp(key, NOW // 30) + "84") == "bad"
    assert otp.go(otp.totp() + "84") == "ok"
    with pytest.raises(otp.Error):
        otp.remove("masen")


def test_new_backup_list(otp, tmp_path):
    add_user(otp, "sam", b"a third key, 20 byte")
    old = otp.backup_code(0)
    otp.backup("masen")
    assert otp.go(old + "84") == "bad"
    assert otp.go(otp.totp() + "84") == "ok"
