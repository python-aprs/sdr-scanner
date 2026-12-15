"""packet-mode's usbradio.conf edits: packet tones in, normal ones back out."""

import importlib.machinery
import importlib.util
from pathlib import Path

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


def load(tmp_path):
    loader = importlib.machinery.SourceFileLoader("packet_mode", str(SCRIPT))
    spec = importlib.util.spec_from_loader("packet_mode", loader)
    pm = importlib.util.module_from_spec(spec)
    loader.exec_module(pm)
    pm.USBRADIO_CONF = str(tmp_path / "usbradio.conf")
    pm.SAVED = str(tmp_path / "state" / "usbradio-normal")
    pm.RADIO = "41759"
    return pm


def test_round_trip(tmp_path):
    pm = load(tmp_path)
    conf = tmp_path / "usbradio.conf"
    conf.write_text(CONF)

    assert pm.configure(True)
    on = pm.stanza_settings(conf.read_text(), "41759", pm.PACKET_SETTINGS)
    assert on == {
        "rxctcssoverride": "yes",
        "txctcssdefault": "167.9",
        "txctcssfreqs": "167.9",
        "txoffdelay": "15",
    }
    # The template keeps its own values.
    assert "rxctcssoverride = no" in conf.read_text()
    assert not pm.configure(True)  # already on: no restart

    assert pm.configure(False)
    assert conf.read_text() == CONF
    assert not Path(pm.SAVED).exists()
    assert not pm.configure(False)  # already off
