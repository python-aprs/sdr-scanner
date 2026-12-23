# Voice assistant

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

It is part of `scanner serve`:

```
radio ── node 41759 ══ link ══ node 1997 (chan_usrp) ── scanner serve ── Mistral
```

A turn is one over. The USRP channel says when someone keys and unkeys, so the
scanner has the over transcribed, asks the chat model, and speaks the answer.
Nothing is sent to Mistral between overs. If someone talks over it, it stops
and takes their over as the next one. While other nodes are linked it answers
only when called "assistant". An answer is at most 25 seconds, and it transmits
at most 38 seconds and 5 times in any minute, so the node's transmit watchdog
(50 s, 8 keyups) has room.

## What it may tell

It asks the scanner's own web API and gets what the group **assistant** may
see: tick or untick that on the Admin page, under Groups. Whatever it may see
it tells anyone who can key the node, so a new installation has everything
that can be viewed but the DTMF digits. `transcripts.request` lets it have
recordings transcribed, at most 10 minutes of audio a question and 30 a
session.

The regular nets come from the Nets page. Others it tells by what was said
where a net would have opened, by a start on the hour or half hour, and by
whether the channel was busy at that time on other days. If too little is
transcribed, it says it can't tell.

## Actions need a one-time code

It offers the node's commands (`commands.toml`), reads the one asked for back,
and wants a [one-time code](otp/README.md), read out: "one two three, four five
six". The code's owner needs the permission for that command, and the lockout
after wrong codes holds as for keyed ones. The chat model can only propose a
command: the program words the question and takes the code from the next over
itself. The model never sees a code, and an answer in which it asks for one or
says one was refused isn't sent.

"Cancel" drops the command, as do two minutes without a code. Everyone hears
the code, but it is used up at once, unless it was misheard: then read out a
new one.

Turning the assistant on takes no code, as its command has `open = true`. To
require one, take that out: then `*88`, a code and `86` turns it on, for those
with `node.run.voice-on`. It also has a button on the Node page.

## Memory

Conversations are kept word for word for a year in `assistant.sqlite`, in the
recordings folder. Turned on again within an hour, it carries on the last
conversation. Otherwise it knows what it learned about each call sign, and
summaries of its last conversations, and can look up older ones. It can't tell
voices apart, so anyone who gives a call sign gets what it knows under that
one. Six-digit codes are left out. To make it forget, delete the file while the
scanner is stopped.

## Set up

1. `sudo apt install libttspico-utils`: its voice when Mistral can't be
   reached.
2. Give the node's file an `[assistant]` section, as in
   [nodes/41759.toml](nodes/41759.toml), and a `callsign`.
3. Set `MISTRAL_API_KEY` for `scanner serve`, as for transcripts.
4. `scanner node render` writes its private node into Asterisk's files. Put
   `load = chan_usrp.so` in `modules.conf`, and `linkunkeyct_1997 =` in the
   radio node's stanza of `rpt.conf` for no courtesy tone after its answers.
   Restart Asterisk; `rpt localnodes` should list 1997.

`notes` in that section names a text file about the station, which the chat
model gets as it is with every question.

Try it off the air, while the scanner runs:

```sh
scanner node ask 41759 --out ~/out "This is W7ABC, what's been busy?"
```

The scanner's log shows what it heard, looked up and said, so that is where to
see what it gets wrong. How to handle a kind of question belongs in
`crates/web/src/assistant/prompt.txt`.

### From the separate voice-agent program

Before this it was a program of its own. To move over: stop
`voice-agent.service`, copy `/var/lib/voice-agent/memory.sqlite` to
`assistant.sqlite` in the recordings folder (owned by the scanner's user), and
remove the service, `/usr/local/bin/voice-agent`, `/etc/voice-agent`,
`/etc/sudoers.d/voice-agent` and `/etc/asterisk/custom/rpt/voice-agent.conf`.
Its API token can be revoked.
