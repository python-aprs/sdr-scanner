import sqlite3
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import quiet_pairs as qp

CONFIG = """
include = ["extra.toml"]

[profiles.test-2m]
span = { start = "144.000 MHz", stop = "147.300 MHz" }

[[profiles.test-2m.lockouts]]
start = "146.020 MHz"
stop = "146.050 MHz"
reason = "test lockout"

[[profiles.test-2m.repeaters]]
name = "W1AAA Here"
output = "146.6600 MHz"
offset = "-600 kHz"
"""

EXTRA = """
[[profiles.test-2m.repeaters]]
name = "W1BBB There"
output = "147.0400 MHz"
offset = "600 kHz"

[[profiles.test-2m.repeaters]]
name = "W1CCC Split"
output = "146.8300 MHz"
offset = "-600 kHz"

[[profiles.test-2m.channels]]
freq = "146.6400 MHz"
name = "odd simplex"
"""


def make_index(path: Path, rows: list[tuple[float, int, float]], packets: list[tuple[float, int]] = ()) -> None:
    db = sqlite3.connect(path)
    db.execute(
        "CREATE TABLE transmissions (id INTEGER PRIMARY KEY, freq_hz REAL, start_ns INTEGER, end_ns INTEGER, "
        "audio_secs REAL, signal_secs REAL, peak_snr_db REAL)"
    )
    db.execute("CREATE TABLE packets (id INTEGER PRIMARY KEY, time_ns INTEGER, freq_hz REAL)")
    for f, start, secs in rows:
        db.execute(
            "INSERT INTO transmissions (freq_hz, start_ns, end_ns, signal_secs, peak_snr_db) VALUES (?,?,?,?,?)",
            (f * 1e6, start, start + int(secs * 1e9), secs, 20.0),
        )
    for f, t in packets:
        db.execute("INSERT INTO packets (freq_hz, time_ns) VALUES (?,?)", (f * 1e6, t))
    db.commit()
    db.close()


def setup(tmp_path: Path, rows, packets=()) -> tuple[Path, Path]:
    (tmp_path / "rainier.toml").write_text(CONFIG)
    (tmp_path / "extra.toml").write_text(EXTRA)
    rec = tmp_path / "out"
    rec.mkdir()
    make_index(rec / "index.sqlite", rows, packets)
    return tmp_path / "rainier.toml", rec


def test_plan_pairs():
    pairs = qp.plan_pairs(qp.PNW_2M)
    outs = [p[0] for p in pairs]
    assert len(pairs) == 20 + 19 + 20
    assert outs[0] == 145.11 and 145.49 in outs and 146.98 in outs and 147.38 in outs
    assert (146.62, 146.02, 0.02) in pairs
    assert (147.0, 147.6, 0.02) in pairs


def test_parse_freq():
    assert qp.parse_freq("145.1100 MHz") == 145.11
    assert abs(qp.parse_freq("-600 kHz") + 0.6) < 1e-12
    assert qp.parse_khz("7.5") == qp.parse_freq("7.5 kHz")


def test_rank_and_block(tmp_path):
    t0 = 1_795_000_000_000_000_000
    rows = [
        (146.62, t0, 30.0),  # busy-ish output
        (146.6215, t0 + 10**12, 30.0),  # within --match of 146.62
        (146.08, t0, 5.0),  # input of 146.68
        (146.70, t0, 600.0),  # neighbour of 146.68
    ]
    cfg, rec = setup(tmp_path, rows, packets=[(146.32, t0)])
    profiles = qp.load_config(cfg)
    known = qp.config_repeaters(profiles)
    assert {k.name for k in known} == {"W1AAA Here", "W1BBB There", "W1CCC Split"}
    prof = qp.config_profile(profiles, None, 146.62)
    assert prof.name == "test-2m" and prof.channels == [(146.64, "odd simplex")]

    events = qp.load_events(qp.open_index(rec), None, None)
    res = {
        round(p.output, 4): p
        for p in qp.evaluate(qp.plan_pairs(qp.PNW_2M), known, qp.Heard(events, 0.005), prof, 0.0075)
    }

    # listed repeaters take their pairs; a repeater's input blocks too
    assert res[146.66].blocked and res[147.04].blocked
    assert not res[146.64].blocked
    assert any("near channel odd simplex" in n for n in res[146.64].notes)
    # a listing 10 kHz off is a note on both neighbours, not a block
    assert not res[146.82].blocked and not res[146.84].blocked
    assert any("10 kHz from W1CCC Split output 146.8300" in n for n in res[146.84].notes)
    assert res[146.62].out.count == 2 and res[146.62].out.airtime == 60.0
    assert res[146.68].inp.count == 1 and res[146.68].neighbour == 600.0
    assert res[146.92].inp.packets == 1
    # 146.02-146.05 lockout, and 147.x inputs above the 147.3 span
    assert any("lockout" in n for n in res[146.62].notes)
    assert any("outside span" in n for n in res[147.10].notes)

    ranked = [p for p in qp.evaluate(qp.plan_pairs(qp.PNW_2M), known, qp.Heard(events, 0.005), prof, 0.0075)]
    free = [p for p in ranked if not p.blocked]
    assert all(p.count == 0 for p in free[:5])
    assert free.index(next(p for p in free if p.output == 146.62)) > free.index(
        next(p for p in free if p.output == 146.72)
    )


def test_main_outputs(tmp_path, capsys):
    t0 = 1_795_000_000_000_000_000
    cfg, rec = setup(tmp_path, [(146.62, t0, 30.0), (147.2, t0 + 3600 * 10**9, 3.0)])
    assert qp.main([str(rec), "--config", str(cfg), "--top", "3"]) == 0
    out = capsys.readouterr().out
    assert "Plan: 59 pairs, 57 not taken" in out
    assert "silent" in out
    assert qp.main([str(rec / "index.sqlite"), "--config", str(cfg), "--csv", "--all", "--top", "0"]) == 0
    lines = capsys.readouterr().out.strip().splitlines()
    assert lines[0].startswith("output_mhz,input_mhz") and len(lines) == 60
    assert qp.main([str(rec), "--config", str(cfg), "--segment", "146.62:146.64:20:-600", "--json"]) == 0
    assert '"output_mhz": 146.62' in capsys.readouterr().out


def test_window(tmp_path):
    t0 = 1_795_000_000_000_000_000
    _, rec = setup(tmp_path, [(146.62, t0, 30.0), (146.62, t0 + 10 * 86_400 * 10**9, 30.0)])
    db = qp.open_index(rec)
    assert len(qp.load_events(db, t0 + 1, None)) == 1
    assert len(qp.load_events(db, None, t0 + 1)) == 1


def test_coverage_hours():
    h = 3_600_000_000_000
    ev = [(146.0, 10 * h + 5, 1.0, None, False), (146.0, 12 * h - 1, 1.0, None, False)]
    assert qp.coverage(ev, None, None)[2:] == (2, 2)
    assert qp.coverage(ev, 10 * h, 13 * h)[2:] == (4, 2)
