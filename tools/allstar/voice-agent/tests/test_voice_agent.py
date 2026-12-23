"""voice-agent against a stand-in Mistral, scanner, node-ctl and USRP channel."""

import base64
import importlib.machinery
import importlib.util
import io
import json
import math
import socket
import struct
import threading
import time
import tomllib
import wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

import pytest

HERE = Path(__file__).parent.parent
NOW_NS = time.time_ns()


def tone_wav(secs, rate=24000):
    f = io.BytesIO()
    with wave.open(f, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        n = int(secs * rate)
        w.writeframes(struct.pack(f"<{n}h", *(int(9000 * math.sin(i * 0.2)) for i in range(n))))
    return f.getvalue()


def rec(id, mhz, ago_s, secs=10, **more):
    return {
        "id": id,
        "freq_hz": mhz * 1e6,
        "channel": more.pop("channel", None),
        "mode": "nbfm",
        "start_ns": NOW_NS - int(ago_s * 1e9),
        "audio_secs": secs,
        "signal_secs": secs,
        **more,
    }


class World:
    """Everything the agent talks to over HTTP. `overs` are the transcripts to
    return in turn, `replies` the chat model's messages in turn."""

    def __init__(self):
        self.overs, self.replies, self.chats, self.spoken = [], [], [], []
        self.transcripts, self.asked, self.down = {}, [], False
        self.summed = []
        self.nets = []
        self.summary = {
            "summary": "Dan asked about the net.",
            "people": [
                {"callsign": "W7DG", "name": "Dan", "notes": "Has a new antenna."},
                {"callsign": "K7ZZZ", "name": "Nobody", "notes": "Never spoke."},
            ],
        }
        self.recs = [
            rec(3, 146.88, 100, channel="W7DG Longview, WA"),
            rec(2, 146.88, 130, 20, channel="W7DG Longview, WA"),
            rec(1, 146.52, 900, src_user={"callsign": "N7ABC"}),
        ]
        world = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def reply(self, body, code=200):
                data = json.dumps(body).encode()
                self.send_response(code)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):
                u = urlparse(self.path)
                q = {k: v[0] for k, v in parse_qs(u.query).items()}
                self.reply(world.scanner(u.path.removeprefix("/api/v1/"), q))

            def do_POST(self):
                body = self.rfile.read(int(self.headers["Content-Length"]))
                if world.down:
                    return self.reply({}, 401)
                if self.path == "/v1/audio/transcriptions":
                    assert b"RIFF" in body and b'name="model"' in body
                    return self.reply({"text": world.overs.pop(0)})
                body = json.loads(body)
                if self.path == "/v1/audio/speech":
                    world.spoken.append(body["input"])
                    audio = base64.b64encode(tone_wav(0.5)).decode()
                    return self.reply({"audio_data": audio})
                if self.path == "/v1/chat/completions":
                    if "response_format" in body:
                        world.summed.append(body["messages"][1]["content"])
                        answer = {"content": json.dumps(world.summary)}
                        return self.reply({"choices": [{"message": answer}]})
                    world.chats.append(body)
                    m = world.replies.pop(0)
                    m = m if isinstance(m, dict) else {"content": m}
                    return self.reply({"choices": [{"message": {"role": "assistant", **m}}]})
                assert self.path == "/api/v1/transcripts"
                assert self.headers["Authorization"] == "Bearer secret"
                world.asked += body["ids"]
                for i in body["ids"]:
                    world.transcripts[i] = {"id": i, "status": "done", "text": f"over {i}"}
                self.reply({"queued": len(body["ids"])})

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def scanner(self, path, q):
        near = [
            r
            for r in self.recs
            if float(q.get("freq_min", 0)) <= r["freq_hz"] <= float(q.get("freq_max", 1e12))
        ]
        if path == "recordings":
            since, until = (float(q.get(k, d)) * 1e9 for k, d in (("since", 0), ("until", 1e10)))
            rows = [r for r in near if since <= r["start_ns"] < until]
            rows.sort(key=lambda r: -r["start_ns"])
            if "before_id" in q:
                rows = rows[[r["id"] for r in rows].index(int(q["before_id"])) + 1 :]
            return {"items": rows[: int(q["limit"])]}
        if path == "nets":
            return {"nets": self.nets, "maybe": []}
        if path == "winlink":
            assert q["empty"] == "true"
            row = {"start_ns": NOW_NS, "freq_hz": 144.92e6, "refused": False}
            return {"items": [{**row, "caller": "K7X-1", "called": "N7Y-10", "transfers": [{}]}]}
        if path == "qsos":
            takes = [{"rec": r, "alts": []} for r in near]
            f = [r["freq_hz"] for r in near]
            return {"items": [{"freqs": f[:1], "talk_secs": 30, "takes": takes}] if near else []}
        if path == "transcripts":
            ids = [int(i) for i in q["ids"].split(",")]
            return {"items": [self.transcripts[i] for i in ids if i in self.transcripts]}
        if path == "channels":
            out = {"name": "W7DG Longview, WA", "freq_hz": 146.88e6, "kind": "repeater_output"}
            return [out, {**out, "freq_hz": 146.28e6, "kind": "repeater_input"}]
        if path == "packets":
            row = {"time_ns": NOW_NS, "freq_hz": 144.39e6, "text": "K7X>APRS:hi", "source": "K7X"}
            up = {**row, "freq_hz": 144.94e6, "source": "W7A", "dest": "W7B-10", "frame": "ack"}
            known = {**up, "freq_hz": 144.92e6, "source": "N7Y-10", "dest": "K7X-1"}
            return {"items": {"144395000.0": [up, up, known]}.get(q.get("freq_min"), [row])}
        if path == "node":
            t = {"tx": 4, "tx_secs": 125, "rx": 2, "rx_secs": 30, "links": 1}
            link = {"node": "2000", "up_ms": 0, "keyed": False}
            own = {**link, "node": "1997"}
            log = [{"node": "2000", "up_ms": 0, "down_ms": 60000}, {**own, "down_ms": None}]
            log += [{**log[0], "node": "W7DG"}, log[0]]
            return {
                "now": {
                    "ami": True,
                    "uptime_s": 7200,
                    "links": [link, own],
                    "network": ["T2000", "T1997"],
                },
                "history": {"hour": t, "day": t, "week": t, "link_log": log},
                "names": {"2000": {"callsign": "WB6NIL", "location": "Hub"}},
            }
        assert path == "status", path
        return {
            "uptime_s": 90000,
            "sample_rate": 8e6,
            "center_freq_hz": 146e6,
            "recorded": 5,
            "active": [{"freq_hz": 146.52e6}],
            "samples_dropped": 0,
            "source": "RSP1A",
        }


@pytest.fixture
def world():
    w = World()
    yield w
    w.server.shutdown()


@pytest.fixture
def va(world, tmp_path):
    loader = importlib.machinery.SourceFileLoader("voice_agent", str(HERE / "voice-agent"))
    spec = importlib.util.spec_from_loader("voice_agent", loader)
    m = importlib.util.module_from_spec(spec)
    loader.exec_module(m)
    m.MISTRAL, m.SCANNER, m.KEY, m.TOKEN = world.url + "/v1", world.url, "k", "secret"
    m.NOTES = str(tmp_path / "notes.txt")
    m.MEMORY = str(tmp_path / "memory.sqlite")
    m.checked = []
    m.otp = "ok"

    def check(digits):
        m.checked.append(digits)
        return m.otp

    m.otp_check = check
    return m


def calls(name, **args):
    f = {"name": name, "arguments": json.dumps(args)}
    return {"content": "", "tool_calls": [{"id": "abc123def", "type": "function", "function": f}]}


# ---- words ----


@pytest.mark.parametrize(
    "text, want",
    [
        ("KF7HVM, this is W7DG.", ["KF7HVM", "W7DG"]),
        ("this is kilo foxtrot seven hotel victor mike, what's busy?", ["KF7HVM"]),
        ("This is N7 Delta Echo Mike", ["N7DEM"]),
        ("K F 7 H V M testing", ["KF7HVM"]),
        ("This is West 7, ABC", ["W7ABC"]),
        ("double-u seven alpha bravo charlie", ["W7ABC"]),
        ("Seven miles west 7 of us talked.", []),
        ("What was on 146.52 at 7 tonight? I missed it.", []),
    ],
)
def test_find_calls(va, text, want):
    assert va.find_calls(text) == want


@pytest.mark.parametrize(
    "text, want",
    [
        ("The code is 1 2 3 4 5 6.", ["123456"]),
        ("123-456", ["123456"]),
        ("KF7HVM, one two tree, fower no, four five niner", ["123", "459"]),
        ("one two three for five six", ["123456"]),
        ("Kilo foxtrot seven hotel victor mike. Zero one two, three four five.", ["012345"]),
        ("this is W7DG, code 001122", ["001122"]),
    ],
)
def test_digit_runs(va, text, want):
    assert va.digit_runs(text) == want


def test_spoken(va):
    s = va.spoken("**W7DG** had a net on 146.880 and node 2000 was linked for 12 minutes.")
    assert s == "W 7 D G had a net on 1 46 point 8 8 and node 2 0 0 0 was linked for 12 minutes."


def test_clip(va):
    assert va.clip("One net. Two on 147.26, three on 146.88.", 24) == "One net."
    assert va.clip("Nets on 147.04, 147.26 and 146.88", 20) == "Nets on 147.04"
    assert va.clip("All of it. Fits.", 16) == "All of it. Fits."


# ---- turns ----


def test_answers_from_a_tool_and_tracks_call_signs(va, world):
    a = va.Agent()
    world.replies = [calls("busy_channels", hours=3), "146.88 is busiest."]
    assert a.answer("What's busy? This is W7DG.") == "146.88 is busiest."
    result = json.loads(world.chats[1]["messages"][-1]["content"])
    assert result["busiest"][0]["channel"] == "W7DG Longview, WA"
    system = world.chats[1]["messages"][0]["content"]
    assert "W7DG" in system and "Nodes linked now: 2000." in system
    world.replies = ["SILENT"]
    assert a.answer("Bob, are you there?") == ""


def test_every_tool_answers(va, world):
    s = va.Scanner()
    assert s.recent_transmissions()["count"] == 3
    assert s.recent_transmissions(channel="w7dg")["count"] == 2
    assert s.recent_transmissions(frequency_mhz=147.0)["last_heard"] == "never"
    assert s.recent_packets()["busiest_stations"] == {"K7X": 1}
    assert s.scanner_status()["covers_mhz"] == [142.0, 150.0]
    n = s.node_status()
    assert [k["node"] for k in n["linked_now"]] == ["2000 WB6NIL Hub"]
    assert n["nodes_in_network"] == 1
    recent = n["stations_that_linked_to_this_node_lately"]
    assert [(k["who"], k["times"]) for k in recent] == [
        ("2000 WB6NIL Hub", 2),
        ("a phone app logged in as W7DG", 1),
    ]
    assert "1969" not in recent[0]["last_until"]
    assert n["airtime"]["day"]["transmit_time"] == "2 minutes"


def test_a_failing_tool_is_reported_to_the_model(va, world):
    a = va.Agent()
    assert "error" in json.loads(a.call("what_was_said", "{}"))
    assert "error" in json.loads(a.call("nonsense", "{}"))
    assert "error" in json.loads(a.call("busy_channels", '{"bad": 1}'))
    va.SCANNER = "http://127.0.0.1:1"
    assert "did not answer" in a.call("scanner_status", "{}")


def test_what_was_said_transcribes_within_its_budget(va, world):
    s = va.Scanner()
    world.transcripts[3] = {"id": 3, "status": "done", "text": "already here"}
    said = s.what_was_said(channel="W7DG")
    assert world.asked == [2] and s.transcribed == 20
    assert [x.split(": ")[1] for x in said["said"]] == ["over 2", "already here"]
    va.TRANSCRIBE_S = 5
    world.transcripts.clear()
    assert s.what_was_said(frequency_mhz=146.88)["not_transcribed"] == 2
    va.TRANSCRIBE_S, va.TOKEN = 600, ""  # reading only
    assert s.what_was_said(frequency_mhz=146.88)["not_transcribed"] == 2
    assert world.asked == [2]


def test_what_was_said_keeps_to_its_window(va, world):
    at = [va.datetime.datetime.fromtimestamp(NOW_NS / 1e9 - s) for s in (115, 0)]
    start, end = (f"{t:%Y-%m-%d %H:%M:%S}" for t in at)
    said = va.Scanner().what_was_said(146.88, start=start, end=end)
    assert said["overs"] == 1 and world.asked == [3]
    # From the start on when there is one, else the latest.
    va.TRANSCRIBE_S = 20
    for args, first in (({}, 3), ({"start": f"{at[1] - va.datetime.timedelta(hours=1)}"[:16]}, 2)):
        world.asked, world.transcripts = [], {}
        va.Scanner().what_was_said(146.88, **args)
        assert world.asked == [first]


# ---- nets ----


def talk_at(at, mhz=147.26, overs=20, first=100, every=40, **more):
    """A conversation of 30 s overs, from the datetime `at`."""
    start = at.timestamp()
    return [
        {**rec(first + i, mhz, 0, 30, channel="N7DEM", **more)}
        | {"start_ns": int((start + every * i) * 1e9)}
        for i in range(overs)
    ]


@pytest.fixture
def eight(va):
    """8:01 PM yesterday, and that evening's window."""
    day = va.datetime.datetime.now().replace(hour=20, minute=1, second=0, microsecond=0)
    day -= va.datetime.timedelta(days=1)
    return day, {"start": f"{day:%Y-%m-%d} 17:00", "end": f"{day:%Y-%m-%d} 23:59"}


def test_a_net_is_told_by_what_was_said_at_its_opening(va, world, eight):
    at, evening = eight
    world.recs = talk_at(at) + talk_at(at, 146.52, overs=5, first=900)
    s = va.Scanner()
    transcripts = s.transcripts

    def opening(recs):
        got = transcripts(recs)
        if 100 in got:
            got[100]["text"] = "This is the Monday Night Net, W7DG is net control. Check-ins?"
        return got

    s.transcripts = opening
    found = s.find_nets(**evening)
    [net] = found["long_conversations"]
    assert found["nets"][0].startswith("Monday Night Net on 147.26 at ")
    assert world.asked == [100, 101, 102]  # its opening only
    assert net["verdict"] == "a net, going by what was said"
    assert net["channel"] == "N7DEM" and net["call_signs"] == ["W7DG"]
    assert net["opened_about"].endswith("8:00 PM") and net["name"] == "Monday Night Net"


def test_a_net_that_nobody_transcribed(va, world, eight):
    at, evening = eight
    va.TOKEN = ""
    world.recs = talk_at(at)
    [net] = va.Scanner().find_nets(**evening)["long_conversations"]
    assert net["verdict"].startswith("can't tell")
    # The same time a week earlier makes it likely, as do many radios.
    week = va.datetime.timedelta(days=7)
    world.recs = talk_at(at) + talk_at(at - week, first=300)
    [net] = va.Scanner().find_nets(147.26, **evening)["long_conversations"]
    assert net["verdict"].startswith("probably") and len(net["also_busy_at_this_time_on"]) == 1
    world.recs = talk_at(at)
    for i, r in enumerate(world.recs):
        r["src_id"] = 3141000 + i
    [net] = va.Scanner().find_nets(**evening)["long_conversations"]
    assert net["verdict"].startswith("probably") and net["different_radios"] == 20


def test_nets_at_the_same_time_stay_apart(va, world, eight):
    at, evening = eight
    world.recs = talk_at(at) + talk_at(at, 146.73, first=200, every=43)
    # Two talkgroups on one repeater, and more than a page of recordings.
    more = {"mhz": 146.5, "overs": 300, "every": 6}
    world.recs += talk_at(at, first=1000, dst_id=1, talkgroup={"name": "One"}, **more)
    world.recs += talk_at(at, first=2000, dst_id=2, talkgroup={"name": "Two"}, **more)
    # One of them on another repeater too, a little later.
    lag = at + va.datetime.timedelta(seconds=2)
    world.recs += talk_at(lag, 146.85, first=4000, dst_id=2, overs=200, every=6)
    # The same talk on a linked repeater.
    link = at + va.datetime.timedelta(milliseconds=300)
    world.recs += talk_at(link, 147.04, first=3000, overs=19)
    found = va.Scanner().find_nets(**evening)["long_conversations"]
    assert sorted((x["mhz"], x.get("talkgroup"), x["overs"]) for x in found) == [
        ([146.5], "One", 300),
        ([146.5, 146.85], "Two", 300),
        ([146.73], None, 20),
        ([147.26, 147.04], None, 20),
    ]


def test_a_repeaters_input_and_a_pause(va, world, eight):
    at, evening = eight
    world.recs = talk_at(at, overs=8)  # then five minutes of nothing
    world.recs += talk_at(at + va.datetime.timedelta(seconds=620), first=200)
    world.recs += talk_at(at, 147.86, overs=4, first=300)
    world.recs += talk_at(at + va.datetime.timedelta(seconds=620), 147.86, first=400)
    [net] = va.Scanner().find_nets(**evening)["long_conversations"]
    assert net["mhz"] == [147.26, 147.86] and net["overs"] == 28


def test_the_operators_list_of_nets(va, world, eight):
    at, evening = eight
    day = va.DAYS[at.weekday()]
    with open(va.NOTES, "w") as f:
        f.write(f"Coffee is on.\nnet: Example ARC | {day[:3]} | 20:00 | 147.26\n")
        f.write("net: Every Day | daily | 19:30 | 146.72 and 147.04\nnet: broken | Mon\n")
        f.write("net: Work | weekdays | 10:00 | 145.41\n")
    text, nets = va.notes()
    assert text == "Coffee is on.\nnet: broken | Mon" and len(nets) == 3
    lines = va.schedule(nets).splitlines()
    want = "Every Day at 7:30 PM on 146.72 and 147.04; Example ARC at 8:00 PM on 147.26"
    assert want in lines[at.weekday()] and "(yesterday)" in lines[at.weekday()]
    assert lines[-1].startswith(
        f"Still to come today and tonight, {va.DAYS[(at.weekday() + 1) % 7]}:"
    )
    assert "Work" in lines[4] and "Work" not in lines[5]
    va.TOKEN = ""
    world.recs = talk_at(at)
    found = va.Scanner().find_nets(**evening)["nets"]
    assert len(found) == 1 and found[0].startswith("Example ARC on 147.26 at ")
    world.replies = ["Two."]
    va.Agent().answer("W7DG, which nets are on?")
    system = world.chats[-1]["messages"][0]["content"]
    assert want in system and "Coffee is on." in system


def test_the_scanners_list_of_nets(va, world, eight):
    at, evening = eight
    ms = int(at.timestamp() * 1000)
    week = {"due_ms": ms - 7 * 86400000, "start_ms": None, "end_ms": None, "overs": 0}
    net = {
        "id": 1,
        "name": "County ACS",
        "is_net": True,
        "days": 1 << at.weekday(),
        "start_min": 20 * 60,
        "freqs": [147.26e6],
        "talkgroup": None,
        "on_now": False,
        "next_ms": ms + 7 * 86400000,
        "sessions": [
            {"due_ms": ms, "start_ms": ms, "end_ms": ms + 900000, "overs": 40, "heard": "yes"},
            {**week, "heard": "no"},
        ],
    }
    world.nets = [net, {**net, "name": "Music", "is_net": False, "freqs": [147.24e6]}]
    with open(va.NOTES, "w") as f:
        f.write("net: Same one | daily | 20:00 | 147.26\nnet: Another | daily | 21:00 | 146.96\n")
    s = va.Scanner()
    assert [n["name"] for n in s.known_nets()] == ["County ACS", "Another"]
    assert s.known_nets()[0]["days"] == {at.weekday()}
    for name in ("the county net", "147.26"):
        [got] = s.net_history(name)
        assert [x["result"] for x in got["sessions"]] == ["heard", "not heard"]
        assert got["sessions"][0]["overs"] == 40 and "from" not in got["sessions"][1]
    with pytest.raises(ValueError):
        s.net_history("nothing")
    ago = at - va.datetime.timedelta(days=7)
    assert s.net_history() == {
        "answer_with": f"Not heard in the last two weeks: County ACS on {ago:%A %B %-d}."
    }
    for x, heard in zip(net["sessions"], ("little", "yes"), strict=True):
        x["heard"] = heard
    quiet = "In the last two weeks no net on the list was missed. Barely heard: County ACS 1 time."
    s = va.Scanner()  # it keeps the list for a minute
    assert s.missed() == quiet
    net["sessions"][0]["heard"] = "yes"
    s = va.Scanner()
    assert s.last_night() == (
        f"Nets on the list last night, {va.DAYS[at.weekday()]}, heard: County ACS at 8:01 PM"
    )
    va.TOKEN = ""
    world.recs = talk_at(at)
    assert va.Scanner().find_nets(**evening)["nets"][0].startswith("County ACS on 147.26")


def test_a_name_from_the_opening(va, world, eight):
    at, evening = eight
    world.recs = talk_at(at, overs=30)
    said = {100: "Welcome to the County ACS net.", 125: "The 44 Net. The Other Net. The Other Net."}
    for i, text in said.items():
        world.transcripts[i] = {"id": i, "status": "done", "text": text}
    [net] = va.Scanner().find_nets(**evening)["long_conversations"]
    assert net["name"] == "County ACS net" and "other_names_heard" not in net


def test_a_time_still_to_come(va):
    later = va.datetime.datetime.now() + va.datetime.timedelta(hours=3)
    with pytest.raises(ValueError, match="hasn't happened yet"):
        va.Scanner().find_nets(start=f"{later:%Y-%m-%d %H:%M}")


@pytest.mark.parametrize(
    "text, net",
    [
        ("I'm opening the 529 Technical Discussion Net.", True),
        ("Welcome to the Happy Hour Net, every weekday.", True),
        ("I have to run the net later.", False),
    ],
)
def test_how_a_net_opens(va, text, net):
    opens = va.NET_TALK_OF[va.NET_OPENS]
    assert bool(va.re.search(opens, text, va.re.IGNORECASE)) == net


def test_a_chat_is_not_a_net(va, world, eight):
    at, evening = eight
    world.recs = talk_at(at + va.datetime.timedelta(minutes=9))
    [chat] = va.Scanner().find_nets(**evening)["long_conversations"]
    assert chat["verdict"].startswith("no sign") and "opened_about" not in chat
    world.recs = talk_at(at, va.NODE_MHZ)  # the node's own channel
    assert "none" in va.Scanner().find_nets(**evening)["long_conversations"]


def test_winlink_is_more_than_the_word(va, world):
    w = va.Scanner().winlink_activity(hours=48)
    assert w["sessions_by_mhz"] == {"144.92": 1} and w["latest"][0]["messages"] == 1
    pair = {"mhz": 144.94, "stations": "W7A and W7B-10", "packets": 2}
    assert w["other_packet_connections"] == [pair]


# ---- memory ----


def talk(a, world, text, reply):
    world.replies = [reply]
    got = a.answer(text)
    if got:
        a.remember("you", got)
    return got


def age(a, minutes):
    """Move everything remembered into the past."""
    ms = minutes * 60000
    a.memory.run("UPDATE conversations SET start_ms = start_ms - ?1, end_ms = end_ms - ?1", ms)


def test_carries_on_a_recent_conversation(va, world):
    a = va.Agent()
    talk(a, world, "This is W7DG, my new antenna is a J-pole.", "Nice, W7DG.")
    talk(a, world, "Bob, are you there?", "SILENT")
    age(a, 20)
    b = va.Agent()
    assert b.conversation == a.conversation
    talk(b, world, "What antenna did I say?", "A J-pole.")
    sent = world.chats[-1]["messages"]
    assert [m["role"] for m in sent] == ["system", "user", "assistant", "user", "assistant", "user"]
    assert "J-pole" in sent[1]["content"] and "W7DG 20 minutes ago" in sent[0]["content"]
    assert len(b.memory.find()) == 1


def test_remembers_people_and_reloads_older_conversations(va, world):
    a = va.Agent()
    talk(a, world, "This is W7DG, Dan here. When is the net?", "Seven tonight, Dan.")
    age(a, 3 * 24 * 60)
    b = va.Agent()
    assert b.conversation is None and b.turns == []
    for _ in range(50):
        if b.memory.person("W7DG"):
            break
        time.sleep(0.05)
    assert "When is the net?" in world.summed[0]
    assert b.memory.person("K7ZZZ") is None  # wasn't in it
    talk(b, world, "Hello, anyone home?", "Hi, your call sign?")
    system = world.chats[-1]["messages"][0]["content"]
    assert "Dan asked about the net." in system and "Has a new antenna" not in system
    world.replies = [calls("recall_conversation", callsign="w7dg"), "The net, Dan."]
    assert b.answer("W7DG. What did I ask you last time?") == "The net, Dan."
    system = world.chats[-1]["messages"][0]["content"]
    assert "Dan. Has a new antenna." in system and "Seven tonight, Dan." in system
    words = json.loads(world.chats[-1]["messages"][-1]["content"])["words"]
    assert "When is the net?" in words
    assert b.recall_conversation(about="antenna farm") == {"found": 0}


def test_a_call_sign_only_the_model_made_out(va, world):
    a = va.Agent()
    world.replies = [calls("caller_is", callsign="w7dg"), "Hello W7DG."]
    a.answer("This is whiskey, the seventh, DG")
    assert list(a.calls) == ["W7DG"]
    assert "ask" in a.call("caller_is", '{"callsign": "BOB"}')
    assert "end by asking for theirs" in world.chats[0]["messages"][0]["content"]
    assert "end by asking for theirs" not in world.chats[1]["messages"][0]["content"]


def test_codes_are_not_kept(va, world):
    a = va.Agent()
    talk(a, world, "W7DG, link node 2000, code one two three four five six", "First things first.")
    talk(a, world, "I mean 654 321. The net is on 146.520 and 146.880.", "OK.")
    said = json.dumps(a.said)
    assert "one two" not in said and "654" not in said
    assert "146.520 and 146.880" in said and "2000" in said


def test_works_without_a_disk(va, world):
    va.MEMORY = "/nonexistent/memory.sqlite"
    assert talk(va.Agent(), world, "Hello", "Hi.") == "Hi."


# ---- actions ----


def propose(a, world, **args):
    world.replies = [calls("do_action", **args)]
    return a.answer("please do that")


def test_an_action_needs_a_code_and_the_model_never_sees_it(va, world):
    a = va.Agent()
    assert propose(a, world, action="link", node="2000") == (
        "Link to node 2000? Read me a one-time code to confirm."
    )
    assert va.checked == []
    assert a.answer("one two three four five six") == "Linking to node 2000."
    assert va.checked == ["12345632000"]
    # Used up: the next one is for nothing, and stays away from the model too.
    asked = len(world.chats)
    assert "Nothing is waiting" in a.answer("The code is one two three four five six")
    assert va.checked == ["12345632000"] and len(world.chats) == asked
    world.replies = ["What would you like?"]
    a.answer("Okay, please try to unlink that other node with the code 123 456")
    sent = json.dumps(world.chats)
    assert "one two three" not in sent and "123 456" not in sent
    assert "with the code (six digits)" in sent


@pytest.mark.parametrize(
    "text, hidden",
    [
        ("one two three for five six", True),
        ("123. 456.", True),
        ("It's 1, 2, 3, 4, 5, 6", True),
        ("Link to node 590123", False),
        ("What's busy between 144 and 148?", False),
        ("146.520 or 146.880, 7 30 to 8 30", False),
        ("from 146 to 147", False),
    ],
)
def test_hide_codes(va, text, hidden):
    assert (va.HIDDEN in va.hide_codes(text)) == hidden


def test_the_model_can_not_ask_for_or_judge_codes(va, world):
    a = va.Agent()
    world.replies = ["Unlink 2000? Read me the one-time code to confirm."]
    world.replies += [calls("do_action", action="unlink", node="2000")]
    assert a.answer("Unlink node 2000") == "Unlink node 2000? Read me a one-time code to confirm."
    assert "Only the program does that" in world.chats[1]["messages"][0]["content"]
    a.pending = None
    world.replies = ["Unlink 2000 not done. Code not accepted."] * 2
    assert a.answer("Did that work?").startswith("Tell me again")
    for fine in ("Key star 8 8, the code, then 7. Give the code by DTMF.", "The Q code QTH."):
        assert not a.oversteps(fine)


def test_turns_itself_off_without_a_code(va, world):
    a = va.Agent()
    world.replies = [calls("sign_off")]
    assert a.answer("You can turn off now.") == "Voice assistant off." and a.leaving
    world.replies = [calls("do_action", action="unlink", node="1997")]
    assert a.answer("Unlink 1997.") == "Voice assistant off." and a.leaving
    assert a.pending is None and va.checked == []
    world.replies = ["Still here."]
    a.answer("Are you there?")
    assert not a.leaving


def test_wrong_cancelled_and_expired_codes(va, world):
    a = va.Agent()
    propose(a, world, action="identify")
    va.otp = "bad"
    assert "not accepted" in a.answer("999999")
    assert "six digits" in a.answer("one two three four")
    va.otp = "ok"
    assert a.answer("123456") == ""  # the ID is heard for itself
    assert va.checked == ["999999711", "123456711"]
    propose(a, world, action="time")
    assert a.answer("Never mind.") == "Cancelled."
    propose(a, world, action="time")
    a.pending = (*a.pending[:2], 0.0)
    assert "Nothing is waiting" in a.answer("123456")
    assert len(va.checked) == 2


def test_a_corrected_node_number_is_not_a_code(va, world):
    a = va.Agent()
    propose(a, world, action="link", node="2000")
    world.replies = [calls("do_action", action="link", node="590123")]
    assert "590123" in a.answer("No, I said node 590123")
    assert va.checked == []


def test_only_real_nodes(va, world):
    a = va.Agent()
    for node in ("", "41759", "1997", "12; reboot"):
        with pytest.raises(ValueError):
            a.do_action("link", node)
    with pytest.raises(ValueError):
        a.do_action("reboot")
    assert a.pending is None


def test_actions_are_in_the_nodes_commands(va):
    table = tomllib.loads((HERE / "../commands.toml").read_text())["command"]

    def find(digits):
        for c in table:
            stem = c.get("dtmf", "-").rstrip("NX")
            if digits == stem or ("arg" in c and digits.startswith(stem)):
                words = [c["rpt"].replace(",", " "), "{N}"] if "rpt" in c else c.get("run", ["-"])
                return " ".join(words).replace("{N}", digits[len(stem) :]).strip()

    got = {a: find(c[0].format(node="2000")) for a, c in va.ACTIONS.items()}
    assert got["link"] == "ilink 3 2000"
    assert got["monitor"] == "ilink 2 2000"
    assert got["unlink"] == "ilink 1 2000"
    assert got["identify"] == "status 11"
    assert got["phone_report"].endswith(" phone")
    assert all(got.values())


# ---- on the air ----


class Radio:
    """The node's end of the USRP channel."""

    def __init__(self, va):
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(("127.0.0.1", 0))
        mine = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        mine.bind(("127.0.0.1", 0))
        self.to = mine.getsockname()
        mine.close()
        va.LISTEN = f"127.0.0.1:{self.to[1]}"
        va.USRP_NODE = f"127.0.0.1:{self.sock.getsockname()[1]}"
        self.header = va.HEADER
        self.sock.settimeout(0.2)

    def key(self, secs):
        audio = struct.pack("<160h", *(int(8000 * math.sin(i * 0.3)) for i in range(160)))
        for i in range(int(secs / 0.02)):
            self.sock.sendto(self.header.pack(b"USRP", i, 0, 1, 0, 0, 0, 0) + audio, self.to)
            time.sleep(0.02)
        self.sock.sendto(self.header.pack(b"USRP", 0, 0, 0, 0, 0, 0, 0), self.to)

    def listen(self, timeout=8):
        """Seconds of the next transmission, 0 if there is none."""
        n, end = 0, time.monotonic() + timeout
        while time.monotonic() < end:
            try:
                pkt = self.sock.recv(2048)
            except TimeoutError:
                continue
            if self.header.unpack_from(pkt)[3]:
                n += 1
            elif n:
                break
        return n * 0.02


@pytest.fixture
def on_air(va, world):
    radio = Radio(va)
    link = va.Link()
    link.stop.wait = lambda s: False
    thread = threading.Thread(target=link.run, daemon=True)
    thread.start()
    agent = va.Agent(link)
    main = threading.Thread(target=agent.run, daemon=True)
    main.start()
    assert radio.listen() > 1  # "Voice assistant on..."
    yield radio, agent
    link.stop.set()
    main.join(5)
    thread.join(5)
    assert not main.is_alive()
    link.sock.close()


def test_an_over_is_answered(on_air, world):
    radio, _ = on_air
    world.overs, world.replies = ["W7DG, is the scanner up?"], ["Yes, W7DG."]
    radio.key(1.0)
    assert 0.8 < radio.listen() < 1.2  # lead-in and half a second of speech
    assert world.spoken[-1] == "Yes, W 7 D G."
    radio.key(0.2)  # a kerchunk
    assert radio.listen(2) == 0


def test_signs_off_on_the_air(on_air, world):
    radio, agent = on_air
    world.overs, world.replies = ["Assistant, turn off"], [calls("sign_off")]
    radio.key(1.0)
    assert radio.listen()
    assert world.spoken[-1] == "Voice assistant off." and agent.leaving


def test_echo_mode_plays_the_over_back(on_air, world, va):
    radio, agent = on_air
    world.overs = ["Echo mode please", "123456", "testing one two", "Stop echo"]
    world.replies = [calls("do_action", action="echo")]
    radio.key(1.0)
    assert radio.listen()
    radio.key(1.0)
    assert radio.listen()
    assert va.checked == ["12345690"]
    radio.key(2.0)
    assert 2.2 < radio.listen() < 2.6
    radio.key(1.0)
    assert radio.listen()
    assert world.spoken[-1] == "Echo mode off."
    assert agent.echo_left == 0


def test_stops_when_talked_over(on_air, world, va):
    radio, agent = on_air
    agent.link.say(bytes(va.RATE * 2 * 10))
    world.overs = [""]
    threading.Timer(0.5, radio.key, [1.5]).start()
    assert radio.listen() < 3


def test_leaves_room_under_the_tx_watchdog(va, world):
    Radio(va)
    link = va.Link()
    secs = 0
    link.send = lambda keyed, audio: None
    now = 1000.0
    start = now
    while now < start + 60:  # it always has more to say
        if link.idle.is_set():
            link.say(bytes(va.RATE * 2 * 20))
        link.transmit(now)
        secs += link.sending * va.TICK
        now += va.TICK
    assert 19 < secs <= va.AIRTIME
    while now < start + 110:
        link.transmit(now)
        now += va.TICK
    assert link.idle.is_set()  # what had to wait went out later
    link.sock.close()


def test_survives_mistral_being_down(on_air, world):
    radio, _ = on_air
    world.down = True
    radio.key(1.0)
    time.sleep(1.5)
    world.down = False
    world.overs, world.replies = ["hello"], ["Hi. Your call sign?"]
    radio.key(1.0)
    assert radio.listen()
