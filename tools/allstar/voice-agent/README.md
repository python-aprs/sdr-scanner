# Voice assistant on the AllStar node

`*86` puts a voice assistant on the node, and `*87` takes it off. Give your
call sign and ask it something:

- "What's been busy tonight?" "Any packets from W7ABC?" "What's on 146.52?"
- "How long has the node been up?" "Who was linked today?" "How much has it
  transmitted this week?"
- "What did they talk about on the 146.88 net?" It has the scanner transcribe
  the recordings if nobody has yet, and says to stand by.
- "Were there any nets last night?" "Was that a net?" "Any Winlink traffic?"
- "Link to node 2000." "Unlink it." "Send the ID." "Echo mode." These need a
  one-time code.

It works from the radio, linked nodes and phone apps. It signs off when told to
turn off or unlink itself (no code needed), after 10 minutes with no questions,
or after an hour.

```
radio ── node 41759 ══ link ══ node 1997 (chan_usrp) ── voice-agent ── Mistral
                                                          │   └─ radio-otp (actions)
                                                          └─ scanner's web API (questions)
```

## How it works

A turn is one over. The USRP channel says when someone keys and unkeys, so
the program records the over, has Voxtral transcribe it, asks the chat model,
and speaks the answer with Voxtral TTS. Mistral's own voice agent SDK isn't
used: it streams 48 kHz audio both ways for the whole session and guesses at
turns from pauses, and its phone (SIP) service can't call tools on this side.
Here nothing is sent between overs, and the Pi only waits on HTTP.

- If someone talks over it, it stops, and takes their over as the next one.
- It stays quiet when people are talking to each other. While other nodes are
  linked it answers only when called "assistant".
- If Mistral can't be reached it says so with pico2wave.
- An answer is at most 25 seconds, and it transmits at most 38 seconds and 5
  times in any minute, so the node's TX watchdog (50 s, 8 keyups) has room. A
  long answer to a quick follow-up may wait for that.
- It looks things up in the scanner's web API, with a login. So it tells
  anyone on the air about recordings that the web page may keep behind a login.
  Transcribing is limited to 10 minutes of audio a question and
  30 a session, for the site's data cap: about 1 MB a minute.

## Nets and other traffic

The scanner stores overs, not nets, so `find_nets` works out which long
conversations were nets. It groups the recordings by channel, talkgroup and
pauses, takes the conversations with 10 overs and 4 minutes of talk or more,
listens to 100 seconds of the five likeliest from where a net would open, and
looks for:

- net control, check-ins, roll call, naming or closing the net;
- a start on the hour or half hour;
- the same channel busy at that time 1, 7 or 14 days before;
- 8 or more different radios, on digital voice.

Opening the net, or two kinds of net talk, make it a net. One kind, or an on-time start with either of
the last two signs, makes it "probably" one. If less than half of the opening
is transcribed, it says it can't tell.

`winlink_activity` lists the Winlink sessions the scanner decoded, and other
packet connections, which may be Winlink whose start wasn't heard. It doesn't
read out mail.

What it gets wrong shows in `journalctl -u voice-agent`: each question, lookup
and answer. How to handle a kind of question belongs in `PROMPT`; facts about
local nets belong in `notes.txt` (below).

The regular nets come from the scanner's Nets page, with the dates each was
heard or missed. A net that is only in `notes.txt` counts as well.

## Memory

Conversations are kept word for word in `/var/lib/voice-agent/memory.sqlite`
for a year. That is one small write an over, and no log files.

- Turned on again within an hour, it carries on the last conversation.
- Otherwise the chat model sums up each past conversation the next time the
  assistant starts, and notes what it learned about each call sign: name,
  interests, equipment, things to remember.
- When someone gives their call sign, it gets what it knows of them, the
  summary of their last conversation and how that ended. It always sees
  summaries of its last six conversations, and can look up any older one word
  for word, by call sign or by a phrase.
- It can also look up what people said on the node's own channel while it was
  off, from the scanner's recordings.
- It can't tell voices apart, so anyone who gives a call sign gets what it
  knows under that call sign. Six-digit codes are left out.

To make it forget: `sudo rm /var/lib/voice-agent/memory.sqlite` while it is
off, or delete rows from `conversations` and `people`.

## Actions need a one-time code

The assistant reads the action back and asks for a code from
[radio-otp](../otp/README.md), which you read out: "one two three, four five
six". The chat model can only propose an action. The program words the
read-back, takes the code from the next over, and gives both to `radio-otp
check`, so a model that misheard or was talked into something can't run it.
The model never sees a code, not even one read out when no action is waiting,
and an answer in which it asks for a code or says one was refused isn't sent.
All of radio-otp's rules hold, including the
lockout after 5 wrong codes, which also counts misheard ones.

- "Cancel" drops the action, as do two minutes without a code.
- As with DTMF, everyone hears the code. It is used up at once, unless it was
  misheard: then it stays good for up to a minute, so read out a new one.
- The actions are in `ACTIONS` in `voice-agent` and in `node-commands.toml`. The
  code's owner needs the permission for the one they ask for.
  The phone patch isn't one: key `*88`, the code, `7` and the digit.

Turning the assistant on takes no code. To require one, leave `86` out of the
function tables: `*88`, a code and `86` turns it on, for those with the
permission `node.run.voice-on`.

## Install

Needs radio-otp, `sox`, `libttspico-utils` and `load = chan_usrp.so` in
`modules.conf`.

```sh
sudo useradd --system --home-dir /nonexistent --shell /usr/sbin/nologin voice-agent
sudo install -m 755 voice-agent /usr/local/bin/
sudo install -d -m 755 /etc/voice-agent
sudo install -m 600 deploy/env.example /etc/voice-agent/env    # then fill in the keys
sudo install -m 440 deploy/sudoers /etc/sudoers.d/voice-agent
sudo install -m 644 deploy/voice-agent.service /etc/systemd/system/
sudo install -m 644 deploy/voice-agent.conf /etc/asterisk/custom/rpt/
sudo install -m 644 ../node-commands.toml /etc/scanner-node-commands.toml
sudo install -m 644 ../otp/rpt.conf /etc/asterisk/custom/rpt/radio-otp.conf
sudo install -m 755 ../winlink/deploy/packet-mode /usr/local/bin/
sudo systemctl daemon-reload
```

Add `linkunkeyct_1997 =` to the `[41759]` stanza of `rpt.conf` (no courtesy
tone after its answers), then restart Asterisk. `rpt localnodes` should list 1997.

`SCANNER_TOKEN` in `env` is an API token from the scanner's Account page. Tick
"Limit what it can do" and give it only the `.view` permissions it should answer
from, and `transcripts.request`. Without a token, lookups of recordings, packets and transcripts
fail unless the scanner shows them to everyone.

`/etc/voice-agent/notes.txt`, if there is one, is given to the model as it
is, and read again for every question. Without the scanner's Nets page, it can
list the local nets:

```
net: Example ARC | Mon Wed | 20:00 | 147.26
net: Example Traffic Net | daily | 19:30 | 146.72 and 147.04
```

Days are `Mon` to `Sun`, `weekdays` or `daily`. The assistant gets such lines
sorted by day, and `find_nets` names a net from them. Other lines are passed
on as they are.

## Try it off the air

```sh
sudo systemd-run --pty --quiet --collect -p User=voice-agent \
    -p EnvironmentFile=/etc/voice-agent/env -E MEMORY=:memory: \
    /usr/local/bin/voice-agent --ask "This is W7ABC, what's been busy?"
```

`journalctl -u voice-agent` shows what it heard, looked up and said.

Tests, with a stand-in Mistral, scanner and USRP channel: `uvx pytest tests`
(needs `sox`).
