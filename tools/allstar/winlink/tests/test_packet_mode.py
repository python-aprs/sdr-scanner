"""packet-mode: its usbradio.conf edits, packet tones in and normal ones back
out, and the choice of modem."""

import importlib.machinery
import importlib.util
import os
from pathlib import Path

import pytest

SCRIPT = Path(__file__).parent.parent / "deploy" / "packet-mode"

CONF = """[node-main](!)
rxctcssoverride = no        ; Set to yes to start out in carrier squelch mode
txoffdelay = 0

[41759](node-main)

ctcssfrom = dsp
rxctcssfreqs = 114.8
txctcssfreqs = 114.8
txctcssdefault = 114.8      ; normal tone
txoffdelay = 60
;;;;; ASL3 Tune settings ;;;;;
txctcssadj = 200
"""

RPT = """[node-main](!)
idtime = 300000
telemdefault = 2

[41759](node-main)
idrecording = |iKF7HVM
idtime = 540000         ; every 9 minutes
"""


def load(tmp_path):
    loader = importlib.machinery.SourceFileLoader("packet_mode", str(SCRIPT))
    spec = importlib.util.spec_from_loader("packet_mode", loader)
    pm = importlib.util.module_from_spec(spec)
    loader.exec_module(pm)
    pm.USBRADIO_CONF = str(tmp_path / "usbradio.conf")
    pm.RPT_CONF = str(tmp_path / "rpt.conf")
    Path(pm.RPT_CONF).write_text(RPT)
    pm.SAVED = str(tmp_path / "state" / "usbradio-normal")
    pm.RADIO = "41759"
    pm.MODES_DIR = str(tmp_path / "etc")
    pm.CHOSEN = str(tmp_path / "run" / "env")
    return pm


def test_round_trip(tmp_path):
    pm = load(tmp_path)
    conf = tmp_path / "usbradio.conf"
    conf.write_text(CONF)

    assert pm.configure("packet")
    on = pm.stanza_settings(conf.read_text(), "41759", pm.PACKET_SETTINGS)
    assert on == {
        "rxctcssoverride": "yes",
        "txctcssdefault": "167.9",
        "txctcssfreqs": "167.9",
        "txoffdelay": "15",
    }
    # No IDs or announcements.
    rpt = Path(pm.RPT_CONF)
    quiet = pm.stanza_settings(rpt.read_text(), "41759", pm.QUIET_SETTINGS)
    assert quiet == {"idtime": "0", "telemdefault": "0"}
    assert rpt.read_text().startswith(RPT.split("[41759]")[0])
    # The template keeps its own values.
    assert "rxctcssoverride = no" in conf.read_text()
    assert not pm.configure("packet")  # already on: no restart

    assert pm.configure(None)
    assert conf.read_text() == CONF and rpt.read_text() == RPT
    assert not Path(pm.SAVED).exists()
    assert not pm.configure(None)  # already off


def test_restore(tmp_path):
    """What a crash left behind goes before Asterisk starts, but its restart
    into a mode keeps it."""
    pm = load(tmp_path)
    conf = tmp_path / "usbradio.conf"
    conf.write_text(CONF)
    pm.configure("packet")
    pm.active = lambda: True
    pm.restore()
    assert conf.read_text() != CONF and Path(pm.RPT_CONF).read_text() != RPT
    pm.active = lambda: False
    pm.restore()
    assert conf.read_text() == CONF and Path(pm.RPT_CONF).read_text() == RPT
    pm.restore()


def test_switch_says_it_once(tmp_path, monkeypatch):
    pm = load(tmp_path)
    (tmp_path / "usbradio.conf").write_text(CONF)
    did = []
    monkeypatch.setattr(pm, "restart_asterisk", lambda: did.append("restart"))
    monkeypatch.setattr(pm, "speak", lambda text, _: did.append(text))
    monkeypatch.setattr(pm, "rpt", did.append)
    monkeypatch.setattr(pm, "chosen", lambda: "vara")
    pm.switch(True)
    said = ["restart", "Vara gateway active.", "status 11", "cop 19", "ilink 3 1998"]
    assert did == said


def test_between_modes(tmp_path):
    """VARA's filters don't stay for the next mode, nor get saved as normal."""
    pm = load(tmp_path)
    conf = tmp_path / "usbradio.conf"
    conf.write_text(CONF.replace("[41759](node-main)\n", "[41759](node-main)\nrxlpf = 0\n"))
    before = conf.read_text()

    def lpf():
        s = pm.stanza_settings(conf.read_text(), "41759", pm.RADIO_KEYS)
        return s["rxlpf"], s["txlpf"], s["txctcssdefault"]

    assert pm.configure("vara") and lpf() == ("1", "1", "167.9")
    assert pm.configure("modem73") and lpf() == ("0", None, "167.9")
    assert not pm.configure("packet")  # the same radio settings: no restart
    assert pm.configure("vara") and lpf() == ("1", "1", "167.9")
    assert pm.configure(None) and conf.read_text() == before


@pytest.fixture
def pm(tmp_path):
    """packet-mode with the repo's mode files and stand-ins for the modems."""
    pm = load(tmp_path)
    etc = tmp_path / "etc"
    etc.mkdir()
    (etc / "env").write_text("WINLINK_GW_PASSWORD=x\nGW_CALL=N0CALL-10\n")
    for mode in ("vara", "modem73"):
        text = (SCRIPT.parent / f"{mode}.env").read_text()
        (etc / f"{mode}.env").write_text(text.replace("/opt/winlink-gw/bin", str(tmp_path)))
    for modem in ("xara", "modem73"):
        (tmp_path / modem).touch(0o755)
    pm.did = []
    pm.running = False
    pm.active = lambda: pm.running
    pm.systemctl = lambda *args: pm.did.append(args)
    return pm


@pytest.mark.parametrize("mode", ["vara", "modem73"])
def test_select(pm, mode, tmp_path):
    from rms import cli

    from winlink_gw import modem

    assert pm.chosen() == "packet"
    assert pm.select(mode) == 0
    assert pm.chosen() == mode and pm.did == []
    env = dict(
        line.split("=", 1)
        for line in Path(pm.CHOSEN).read_text().splitlines()
        if not line.startswith("#")
    )
    # Both programs take what is in it.
    m = modem.parse_args(env["MODEM_ARGS"].split())
    assert m.cw_id == ("N0CALL-10" if mode == "vara" else None)
    assert "N0CALL-10" in m.command and m.audio_listen in " ".join(m.command)
    gw = cli.parse_args(["--call", "N0CALL-10", *env["GW_ARGS"].split()])
    port = str((gw.vara or gw.kiss)[0].port)
    assert port in m.command

    pm.running = True
    assert pm.select(mode) == 0 and pm.did == []  # it already runs
    assert pm.select("packet") == 0 and pm.did == [("stop", pm.TARGET, *pm.UNITS)]
    assert pm.chosen() == "packet"


def test_select_without_the_modem(pm, tmp_path, capsys):
    os.unlink(tmp_path / "xara")
    pm.running = True
    assert pm.select("vara") == 1
    assert "xara isn't installed" in capsys.readouterr().err
    assert pm.did == [] and pm.chosen() == "packet"  # what runs goes on
    assert pm.on("ardop") == 2
