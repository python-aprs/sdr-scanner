#!/usr/bin/env python3
"""Find quiet repeater pairs: band-plan output/input pairs that no listed
repeater uses and on which the scanner heard little or nothing.

It walks the repeater pairs of a band plan (by default the Pacific Northwest
2 m plan: 145.11-145.49 MHz and 146.62-146.98 MHz with -600 kHz inputs,
147.00-147.38 MHz with +600 kHz inputs, every 20 kHz), then for each pair:

  * drops it when a repeater in the scanner config (every profile, includes
    too) or in a coordinator list given with --wwara/--orrc/--repeaterbook
    has its output or input within --guard of either side. Coordinator lists
    are read without a distance limit, since coordination covers more ground
    than the scanner hears;
  * counts what the scanner recorded on each side over the time window
    (transmissions and packets within --match of the frequency, from the
    recordings index), and the busiest neighbour one plan step away;
  * notes sides the scanner can't hear (outside the profile span, inside a
    lockout or a non-FM segment), where silence means nothing.

Pairs are ranked by airtime on both sides, then by transmission count, then
by neighbour airtime. Quiet here means quiet at the scanner's antenna: a
pair also needs a coordinator's check against users the scanner can't hear.

Example:
  quiet_pairs.py ~/out --config config/rainier.toml --days 14
  quiet_pairs.py index.sqlite --repeaterbook repeaterbook-100mi.json --top 10 --csv

Standard library only (Python 3.11+ for tomllib).
"""

from __future__ import annotations

import argparse
import csv
import json
import re
import sqlite3
import sys
import time
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from pathlib import Path

import tomllib

# (first output, last output, step, input offset), all in MHz. The Pacific
# Northwest (WWARA/ORRC) 2 m repeater sub-bands on a 20 kHz raster.
PNW_2M = [
    (145.11, 145.49, 0.02, -0.6),
    (146.62, 146.98, 0.02, -0.6),
    (147.00, 147.38, 0.02, +0.6),
]
PLANS = {"pnw-2m": PNW_2M}

# Scanner modes that are FM voice or data the detector records on any grid
# slot; a segment with another mode (USB, ...) is not watched for FM.
FM_MODES = {"nbfm", "fm", "auto", "afsk1200", "dmr", "ysf", "dstar"}


def parse_freq(value: object) -> float:
    """'145.1100 MHz', '-600 kHz', '16 kHz', 146520000 -> MHz."""
    if isinstance(value, (int, float)):
        return float(value) / 1e6
    m = re.fullmatch(r"\s*([-+]?[\d.]+)\s*([kMG]?Hz)?\s*", str(value))
    if not m:
        raise ValueError(f"not a frequency: {value!r}")
    num, unit = float(m.group(1)), m.group(2) or "Hz"
    return num * {"Hz": 1e-6, "kHz": 1e-3, "MHz": 1.0, "GHz": 1e3}[unit]


def parse_khz(value: str) -> float:
    """'7.5' or '7.5 kHz' -> MHz."""
    v = value.strip()
    return parse_freq(v if v.endswith("Hz") else v + " kHz")


@dataclass
class Known:
    """A listed repeater: blocks pairs touching its output or input."""

    output: float
    input: float
    name: str
    source: str


@dataclass
class Profile:
    name: str
    span: tuple[float, float] | None = None
    lockouts: list[tuple[float, float, str]] = field(default_factory=list)
    segments: list[tuple[float, float, str]] = field(default_factory=list)
    channels: list[tuple[float, str]] = field(default_factory=list)


def load_config(path: Path, seen: set[Path] | None = None) -> dict:
    """The config's `profiles` table with its includes merged in (lists
    concatenate, as the scanner merges them)."""
    path = path.resolve()
    seen = seen or set()
    if path in seen:
        raise ValueError(f"{path} includes itself")
    seen.add(path)
    with open(path, "rb") as f:
        data = tomllib.load(f)
    profiles: dict = data.get("profiles", {})
    for inc in data.get("include", []):
        for name, prof in load_config(path.parent / inc, seen).items():
            dst = profiles.setdefault(name, {})
            for key, val in prof.items():
                if isinstance(val, list):
                    dst.setdefault(key, []).extend(val)
                else:
                    dst.setdefault(key, val)
    return profiles


def config_repeaters(profiles: dict) -> list[Known]:
    out = []
    for prof in profiles.values():
        for r in prof.get("repeaters", []):
            f_out = parse_freq(r["output"])
            out.append(Known(f_out, f_out + parse_freq(r["offset"]), r.get("name", ""), "config"))
    return out


def config_profile(profiles: dict, name: str | None, around: float) -> Profile:
    """The named profile, or the one whose span covers `around` MHz."""
    if name is None:
        for n, p in profiles.items():
            span = p.get("span")
            if span and parse_freq(span["start"]) <= around <= parse_freq(span["stop"]):
                name = n
                break
        else:
            return Profile("(none)")
    if name not in profiles:
        raise SystemExit(f"no profile {name!r} in config (have: {', '.join(profiles)})")
    p = profiles[name]
    prof = Profile(name)
    if span := p.get("span"):
        prof.span = (parse_freq(span["start"]), parse_freq(span["stop"]))
    for lo in p.get("lockouts", []):
        start = parse_freq(lo["start"])
        stop = parse_freq(lo["stop"]) if "stop" in lo else start
        prof.lockouts.append((start, stop, lo.get("reason", "lockout")))
    for seg in p.get("segments", []):
        mode = str(seg.get("mode", "")).lower()
        if mode not in FM_MODES:
            prof.segments.append((parse_freq(seg["start"]), parse_freq(seg["stop"]), seg.get("name") or mode))
    for ch in p.get("channels", []):
        prof.channels.append((parse_freq(ch["freq"]), ch.get("name", "")))
    return prof


def list_repeaters(wwara: list[str], orrc: list[str], repeaterbook: list[str]) -> list[Known]:
    """Every entry of the coordinator lists, any distance."""
    if not (wwara or orrc or repeaterbook):
        return []
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import import_repeaters as ir

    def read(p: str) -> str:
        with open(p, encoding="utf-8", errors="replace") as f:
            return f.read()

    out = []
    for p in wwara:
        out += [Known(r.output_mhz, r.input_mhz, f"{r.call} {r.location}", "WWARA") for r in ir.parse_wwara(read(p))]
    for p in orrc:
        out += [Known(r.output_mhz, r.input_mhz, f"{r.call} {r.location}", "ORRC") for r, _ in ir.parse_orrc(read(p))]
    for p in repeaterbook:
        out += [
            Known(r.output_mhz, r.input_mhz, f"{r.call} {r.location}", "RepeaterBook")
            for r in ir.parse_repeaterbook(read(p))
        ]
    return out


def plan_pairs(segments: list[tuple[float, float, float, float]]) -> list[tuple[float, float, float]]:
    """(output, input, step) for each pair of the plan, rounded to 1 Hz."""
    pairs = []
    for first, last, step, offset in segments:
        n = round((last - first) / step)
        for i in range(n + 1):
            f = round(first + i * step, 6)
            pairs.append((f, round(f + offset, 6), step))
    return pairs


def parse_segment(text: str) -> tuple[float, float, float, float]:
    """'146.62:146.98:20:-600' (MHz, MHz, kHz, kHz)."""
    try:
        a, b, step, off = text.split(":")
        return float(a), float(b), float(step) / 1000, float(off) / 1000
    except ValueError as e:
        raise argparse.ArgumentTypeError(f"segment must be FIRST:LAST:STEP_KHZ:OFFSET_KHZ, got {text!r}") from e


@dataclass
class Activity:
    count: int = 0
    airtime: float = 0.0
    packets: int = 0
    days: set = field(default_factory=set)
    last_ns: int | None = None
    peak_snr: float | None = None

    def add(self, start_ns: int, secs: float, snr: float | None, packet: bool = False) -> None:
        if packet:
            self.packets += 1
        else:
            self.count += 1
            self.airtime += secs
        self.days.add(start_ns // 86_400_000_000_000)
        self.last_ns = start_ns if self.last_ns is None else max(self.last_ns, start_ns)
        if snr is not None:
            self.peak_snr = snr if self.peak_snr is None else max(self.peak_snr, snr)


def open_index(path: Path) -> sqlite3.Connection:
    if path.is_dir():
        path = path / "index.sqlite"
    if not path.exists():
        raise SystemExit(f"no recordings index at {path}")
    return sqlite3.connect(f"file:{path}?mode=ro", uri=True)


def load_events(
    db: sqlite3.Connection, since_ns: int | None, until_ns: int | None
) -> list[tuple[float, int, float, float | None, bool]]:
    """(freq MHz, start ns, airtime s, peak SNR, is packet) in the window."""
    where, args = [], []
    if since_ns is not None:
        where.append("start_ns >= ?")
        args.append(since_ns)
    if until_ns is not None:
        where.append("start_ns < ?")
        args.append(until_ns)
    cond = ("WHERE " + " AND ".join(where)) if where else ""
    rows = db.execute(
        "SELECT freq_hz, start_ns, COALESCE(signal_secs, audio_secs, (end_ns - start_ns) / 1e9, 0), peak_snr_db "
        f"FROM transmissions {cond}",
        args,
    ).fetchall()
    events = [(f / 1e6, s, max(float(secs or 0), 0.0), snr, False) for f, s, secs, snr in rows]
    has_packets = db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='packets'").fetchone()
    if has_packets:
        pcond = cond.replace("start_ns", "time_ns")
        rows = db.execute(f"SELECT freq_hz, time_ns FROM packets {pcond}", args).fetchall()
        events += [(f / 1e6, t, 0.0, None, True) for f, t in rows]
    return events


class Heard:
    """Activity lookup by frequency over a sorted event list."""

    def __init__(self, events: list[tuple[float, int, float, float | None, bool]], match: float):
        self.events = sorted(events)
        self.freqs = [e[0] for e in self.events]
        self.match = match
        self.cache: dict[float, Activity] = {}

    def at(self, f: float) -> Activity:
        if f in self.cache:
            return self.cache[f]
        import bisect

        act = Activity()
        lo = bisect.bisect_left(self.freqs, f - self.match - 1e-9)
        hi = bisect.bisect_right(self.freqs, f + self.match + 1e-9)
        for _, start, secs, snr, packet in self.events[lo:hi]:
            act.add(start, secs, snr, packet)
        self.cache[f] = act
        return act


def unmonitored(f: float, prof: Profile) -> str | None:
    if prof.span and not prof.span[0] <= f <= prof.span[1]:
        return "outside span"
    for start, stop, reason in prof.lockouts:
        if start - 1e-6 <= f <= stop + 1e-6:
            return f"lockout: {reason}"
    for start, stop, name in prof.segments:
        if start <= f <= stop:
            return f"segment: {name}"
    return None


@dataclass
class Pair:
    output: float
    input: float
    out: Activity
    inp: Activity
    neighbour: float
    neighbour_freq: float | None
    blocked: list[str] = field(default_factory=list)
    notes: list[str] = field(default_factory=list)

    @property
    def airtime(self) -> float:
        return self.out.airtime + self.inp.airtime

    @property
    def count(self) -> int:
        return self.out.count + self.inp.count + self.out.packets + self.inp.packets

    def key(self) -> tuple:
        return (bool(self.blocked), self.airtime, self.count, self.neighbour, self.output)


def evaluate(
    pairs: list[tuple[float, float, float]],
    known: list[Known],
    heard: Heard,
    prof: Profile,
    guard: float,
) -> list[Pair]:
    out = []
    for f_out, f_in, step in pairs:
        p = Pair(f_out, f_in, heard.at(f_out), heard.at(f_in), 0.0, None)
        for k in known:
            for side, f in (("output", f_out), ("input", f_in)):
                for kside, kf in (("output", k.output), ("input", k.input)):
                    d = abs(f - kf)
                    if d <= guard + 1e-9:
                        p.blocked.append(f"{side} on {k.name} {kside} {kf:.4f} ({k.source})")
                    elif d < step - 1e-9:
                        p.notes.append(f"{side} {d * 1000:g} kHz from {k.name} {kside} {kf:.4f} ({k.source})")
        # dedupe while keeping order (the same repeater in config and a list)
        p.blocked = list(dict.fromkeys(p.blocked))
        p.notes = list(dict.fromkeys(p.notes))
        for side, f in (("output", f_out), ("input", f_in)):
            if why := unmonitored(f, prof):
                p.notes.append(f"{side} not monitored ({why})")
            for cf, name in prof.channels:
                if abs(cf - f) <= guard + 1e-9:
                    p.notes.append(f"{side} near channel {name} {cf:.4f}")
            for nf in (round(f - step, 6), round(f + step, 6)):
                a = heard.at(nf).airtime
                if a > p.neighbour:
                    p.neighbour, p.neighbour_freq = a, nf
        out.append(p)
    out.sort(key=Pair.key)
    return out


def fmt_secs(s: float) -> str:
    if s < 60:
        return f"{s:.0f}s"
    if s < 3600:
        return f"{s / 60:.1f}m"
    return f"{s / 3600:.1f}h"


def fmt_time(ns: int | None) -> str:
    if ns is None:
        return "-"
    return datetime.fromtimestamp(ns / 1e9, UTC).strftime("%Y-%m-%d %H:%MZ")


def side_text(a: Activity) -> str:
    if not a.count and not a.packets:
        return "silent"
    parts = [f"{a.count} tx {fmt_secs(a.airtime)}"]
    if a.packets:
        parts.append(f"{a.packets} pkt")
    parts.append(f"{len(a.days)}d")
    return ", ".join(parts)


def coverage(events: list, since_ns: int | None, until_ns: int | None) -> tuple[int, int, int, int]:
    """(first ns, last ns, hours in window, hours with anything heard)."""
    if not events:
        return 0, 0, 0, 0
    starts = [e[1] for e in events]
    first = since_ns if since_ns is not None else min(starts)
    last = until_ns if until_ns is not None else max(starts)
    hour = 3_600_000_000_000
    hours = last // hour - first // hour + 1
    heard = len({s // hour for s in starts if first <= s <= last})
    return first, last, hours, heard


def row(p: Pair) -> dict:
    return {
        "output_mhz": round(p.output, 4),
        "input_mhz": round(p.input, 4),
        "offset_khz": round((p.input - p.output) * 1000),
        "blocked": "; ".join(p.blocked),
        "out_tx": p.out.count,
        "out_airtime_s": round(p.out.airtime, 1),
        "out_packets": p.out.packets,
        "out_days": len(p.out.days),
        "out_last": fmt_time(p.out.last_ns),
        "out_peak_snr_db": p.out.peak_snr,
        "in_tx": p.inp.count,
        "in_airtime_s": round(p.inp.airtime, 1),
        "in_packets": p.inp.packets,
        "in_days": len(p.inp.days),
        "in_last": fmt_time(p.inp.last_ns),
        "in_peak_snr_db": p.inp.peak_snr,
        "neighbour_mhz": p.neighbour_freq and round(p.neighbour_freq, 4),
        "neighbour_airtime_s": round(p.neighbour, 1),
        "notes": "; ".join(p.notes),
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("recordings", type=Path, help="recordings folder (holding index.sqlite) or the index file")
    ap.add_argument("--config", type=Path, default=Path("config/rainier.toml"), help="scanner config (repeaters)")
    ap.add_argument("--profile", help="profile for span/lockouts/segments (default: the one covering the plan)")
    ap.add_argument("--plan", choices=sorted(PLANS), default="pnw-2m", help="band plan (default pnw-2m)")
    ap.add_argument(
        "--segment",
        action="append",
        type=parse_segment,
        default=[],
        metavar="FIRST:LAST:STEP:OFFSET",
        help="plan segment instead of --plan: first/last output MHz, step and input offset kHz, "
        "e.g. 146.62:146.98:20:-600 (repeatable)",
    )
    ap.add_argument("--wwara", action="append", default=[], metavar="CSV", help="WWARA list: its pairs are taken")
    ap.add_argument("--orrc", action="append", default=[], metavar="XLS", help="ORRC list: its pairs are taken")
    ap.add_argument(
        "--repeaterbook", action="append", default=[], metavar="JSON", help="RepeaterBook export: its pairs are taken"
    )
    ap.add_argument(
        "--guard", type=parse_khz, default=parse_khz("7.5"), help="kHz: a listed repeater this close takes a side"
    )
    ap.add_argument(
        "--match", type=parse_khz, default=parse_khz("5"), help="kHz: recordings this close count as on a side"
    )
    ap.add_argument("--days", type=float, help="only the last N days of recordings")
    ap.add_argument("--since", help="start of window (ISO date/time, UTC)")
    ap.add_argument("--until", help="end of window (ISO date/time, UTC)")
    ap.add_argument("--top", type=int, default=20, help="pairs to show (0 = all)")
    ap.add_argument("--all", action="store_true", help="also list pairs a listed repeater takes")
    fmt = ap.add_mutually_exclusive_group()
    fmt.add_argument("--csv", action="store_true", help="CSV output")
    fmt.add_argument("--json", action="store_true", help="JSON output")
    args = ap.parse_args(argv)

    def ts(text: str) -> int:
        d = datetime.fromisoformat(text)
        if d.tzinfo is None:
            d = d.replace(tzinfo=UTC)
        return int(d.timestamp() * 1e9)

    until_ns = ts(args.until) if args.until else None
    since_ns = ts(args.since) if args.since else None
    if args.days is not None:
        end = until_ns if until_ns is not None else time.time_ns()
        since_ns = end - int(timedelta(days=args.days).total_seconds() * 1e9)

    segments = args.segment or PLANS[args.plan]
    pairs = plan_pairs(segments)
    profiles = load_config(args.config) if args.config and args.config.exists() else {}
    if not profiles and args.config and not args.config.exists():
        print(f"warning: no config at {args.config}; only the lists given are taken as used", file=sys.stderr)
    known = config_repeaters(profiles) + list_repeaters(args.wwara, args.orrc, args.repeaterbook)
    prof = config_profile(profiles, args.profile, pairs[0][0]) if profiles else Profile("(none)")

    db = open_index(args.recordings)
    events = load_events(db, since_ns, until_ns)
    result = evaluate(pairs, known, Heard(events, args.match), prof, args.guard)
    shown = result if args.all else [p for p in result if not p.blocked]
    if args.top:
        shown = shown[: args.top]

    if args.json:
        json.dump([row(p) for p in shown], sys.stdout, indent=1)
        print()
        return 0
    if args.csv:
        rows = [row(p) for p in shown]
        w = csv.DictWriter(sys.stdout, fieldnames=list(row(result[0]).keys()) if result else ["output_mhz"])
        w.writeheader()
        w.writerows(rows)
        return 0

    first, last, hours, heard_hours = coverage(events, since_ns, until_ns)
    free = sum(1 for p in result if not p.blocked)
    print(f"Plan: {len(pairs)} pairs, {free} not taken by a listed repeater ({len(known)} listed, profile {prof.name})")
    if events:
        print(
            f"Window: {fmt_time(first)} to {fmt_time(last)}, {len(events)} recordings; "
            f"something heard in {heard_hours} of {hours} hours"
        )
        if heard_hours < 0.5 * hours:
            print("  (fewer than half the hours have any recording: the scanner may have been off, so quiet")
            print("   pairs may just be unheard)")
    else:
        print("Window: no recordings in the index for this window")
    print()
    print(f"{'output':>9} {'input':>9}  {'output side':<24} {'input side':<24} {'busiest neighbour':<20} notes")
    for p in shown:
        nb = f"{p.neighbour_freq:.3f} {fmt_secs(p.neighbour)}" if p.neighbour_freq else "-"
        notes = "; ".join(p.blocked + p.notes)
        print(f"{p.output:9.4f} {p.input:9.4f}  {side_text(p.out):<24} {side_text(p.inp):<24} {nb:<20} {notes}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
