# Development

The design and roadmap live in [PLAN.md](PLAN.md). This page is how to build
and test what exists so far (Phase 0, Phase 1 offline core).

## Layout

```
crates/
  core/      band-profile config, sample-counter clock, PSD + peak finding,
             DSP (dsp.rs), fast-convolution channelizer (channelizer.rs),
             detector + slot state machine (detector.rs), pipeline (scanner.rs)
  sources/   Source trait, SigMF FileSource, SDRplay and Airspy radios
  store/     WAV and Ogg Opus writers, SQLite databases, recorder thread
  decode/    decoders that work on recordings (SSTV), and the queue's worker
  cli/       the `scanner` binary
  web/       HTTP API (axum): status, recordings search, audio; accounts and permissions
tools/synth/ Python synthetic IQ generator + reference DSP
config/      example band profiles
```

## Rust

Requires stable Rust 1.85+ (edition 2024).

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
cargo build --release
```

`scanner` subcommands available now:

```sh
scanner info  <recording>            # SigMF metadata, level, peak
scanner peaks <recording> [--json]   # averaged spectrum peaks, RF frequencies
scanner config check config/example-2m.toml [--profile 2m-25k] [--slots]
scanner config export config/rainier.toml out/ > list.toml   # the channel list, see below
scanner config import list.toml out/ [--mode update] [-n]
scanner run <recording> --config config/rainier.toml --profile rainier-2m \
    --out out/ [--open-db 6 --close-db 3 --hang 1.5 --min-len 0.3] [--json]
```

Audio plays only while two squelches agree: the power squelch (slot SNR over
`--close-db`) and the noise squelch (`--noise-squelch`, 8 dB by default,
`dsp::NoiseSquelch`). The noise squelch measures the discriminator output
between 5 and 9 kHz, above any voice audio, and compares it with what pure
noise gives. An FM signal quiets that band by about its SNR plus 4 dB; noise
and switching-supply hash that lift a slot's power leave it loud, so their
transmissions stay muted and are dropped as silent.

Each recording is tagged with the CTCSS tone or DCS code it carried
(`tone` in the index and API: `100.0`, `D023N`), from `tone::ToneDetector`.
It reads the unmuted audio below 270 Hz before the voice high-pass removes
it: Goertzel filters at the 51 standard tones over 1 s windows, and for DCS
the 134.4 bit/s stream sliced at 8 clock phases with every 23-bit window
checked against the Golay code and the 104 standard codes. A DCS code and
its inverted partner are the same waveform (023 N is 047 I); the
normal-polarity name wins. CTCSS is tried first: a long 118.8 or 150 Hz tone
sliced as bits passes for a few words of D074 or D174.

The tone also tells whose a recording on a repeater's frequency is. For an
output several repeaters share, a
`[[repeaters]]` entry can list `sites = [{ call, location, tone | dcs }, ...]`
(plus `tone_out`/`dcs_out` where a site transmits a different tone than it
takes: output recordings match on that, input recordings on the access tone);
the slot (output and input) is named after the first, and a recording on it
whose tone matches one site's (CTCSS within 1 Hz, DCS by code in either
polarity) has its `channel` set to that site's name. With no tone it keeps
the first's name (a repeater may identify without its tone). A tone that
isn't any listed repeater's, on a shared output or not, leaves `channel`
null, and the UI shows "Unrecognized repeater"; where a repeater there has no
tone listed, it goes by that one. While a transmission is on the air the live
status goes by the same rule as soon as the tone is heard. The channel
list (`/api/v1/channels`) carries `sites`, and the Channels page shows the
others under the first. `scanner config retag <config>
<recordings folder>` (`-n` to preview) renames recordings already in the
index to the current names, by the same rule, from the recordings folder's
channel list or, where it has none, the file's. The Channels page does this
by itself for each channel edited there.

A config file can pull in others with a top-level `include = ["file.toml"]`
(relative to the including file, resolved by `ConfigFile::load`). Their
profiles' channels, repeaters and lockouts add to the same-named profile;
a setting such as `span` may come from only one of the files. `rainier.toml`
uses it for `rainier-heard.toml`, the repeaters identified from recordings, and
`rainier-custom.toml`, other hand-kept entries. Both survive a regeneration of
the generated repeater lists.

### The channel list

The channels, repeaters and lockout ranges in a config file are where `serve`
starts from. The first time it runs with a profile it copies them into
`<out>/settings.sqlite`, and from then on it uses that list, which people edit
on the Channels page, and ignores the file's (it says so at startup). The
band's settings (`span`, `spacing`, `bandwidth`, `segments`,
`overload_sources` and the like) still come from the file every time.

To bring later edits of a file in, such as a regenerated repeater list, load
it on the Channels page, which shows what it would change first and needs no
restart, or run `scanner config import <file> <recordings folder>` and restart
the scanner. `--mode add` only adds what is on frequencies the list lacks,
`update` (the default) also replaces entries the file has another version of,
but keeps their notes if the file has none, and `replace` makes the list the
file's. `scanner config export`, or Download on the page, writes the list as a
config file. `scanner run` has no database and uses the file as it is.

An entry is the config file's own struct (`scanner_core::channels::Entry`),
kept as JSON, so a field added to `ChannelEntry` or `RepeaterEntry` needs no
migration, only a place in the form (`entryForm` in `11-channels.js`) and, if
it changes nothing about what is recorded, in `clear_labels`. An edit reaches
the running scanner as `Control::Plan`: `Scanner::replan` leaves alone the
channels, and the recordings being made on them, that the edit doesn't touch.

What happens to a signal on a channel is up to five settings of its entry, in
this order: `locked_out` (never opened), `priority` (opened even over the
limit), `record` (false only plays it live), `transcribe` (speech to text
of each recording, see `transcribe.rs`; switching it on takes
`transcripts.request` too) and `decode` (false keeps its recordings from the
offline decoder). The Lock out and Priority buttons override the
first two; changing them in the form saves them to the entry and takes the
override off.

`overload_sources` (a profile list of `freq` and optional `name`) names
transmitters close enough to overload the radio, such as a repeater on the
same tower. Their key-ups put phantom copies of the signal across the band:
on scanner3, NW7RA on 146.90 lit up 144.45, 145.80, 148.00 and others with
its own 82.5 Hz tone and audio. When a source's slot is on the air and at
least two other idle slots cross their close threshold at the same time,
the detector treats it as an overload: until every source is back to idle
(after its hang time), only source slots may start new transmissions.
Recordings already open carry on, and the source's own channel is recorded
as usual (a slot is added for it if no channel or repeater lists it). The
status line counts these overloads. It works the same on any radio, since
it needs only the spectrum, not the SDRplay overload callback.

DTMF digits heard in a recording are stored too (`dtmf` in the index and
API, groups split by a space: `*73 1234#`), from `dtmf::DtmfDecoder`. The
recorder thread runs it on the audio it writes, so the DSP threads never
see it; `--no-dtmf` turns it off. Goertzel filters at the 8 tones over
25.6 ms windows every 6.4 ms; a window counts when the tone pair holds 70 %
of its power, each tone clears the rest of its group by 8 dB, twist is under
10 dB and the level is steady across the window. A digit needs ~40 ms of
tone and ends after ~20 ms of gap. `scanner dtmf <wav>...` decodes files,
and `scanner dtmf <recordings folder>` tags the rows of recordings made
before this (rows with digits are skipped unless `--all`).

CW (Morse) heard in a recording, such as a repeater's ID or a beacon, is
stored as well (`cw` table: text, WPM, tone; `cw` in the API as
`{text, wpm, tone_hz}`), from `cw::CwDecoder`, also on the recorder thread;
`--no-cw` turns it off. Every 4 ms it takes a 16 ms Hann spectrum and keeps
the window's power and each 31 Hz bin's tone power from 300 Hz to 2 kHz (a
byte each, ~14 kB per second of audio, decoded in 120 s blocks). At close it
tries the three bins that most often hold a tone and keys each two ways: by
its share of the power (a clean ID over a quiet carrier) and by its level
within 6 dB of usual (an ID under someone talking). It fits the dot length
(5 to 40 WPM) to the marks (1 or 3 units) and spaces (1, 3 or 7) and reads
the Morse. Text is kept only with 3+ characters, under 20 % unknown
patterns, marks within 20 % of a unit count on average, and 2.5+ dits and
dahs per character (blips in voice read as E, T, I, A, N, M); words with
ragged timing and slivers of tone cut by the recording's ends are left out.
Synthetic IDs decode down to about 0 dB SNR in the audio band and with
±30 % hand-sent timing. Five real repeater IDs from scanner3 (KJ7IY,
K7BPR, AB7F under voice, W7BU, N7LF) all decode, and the ten voice samples
in the project files give nothing. `scanner cw <wav>...` decodes files and `scanner cw <recordings
folder>` tags older rows (`--all` rescans tagged ones).

Spur detection (`--spur-secs`, 300 by default): each recording keeps its
audio level in 100 ms frames. Once it has been on for `--spur-secs` with no
muted frame and a level spread (standard deviation) under 2 dB, it is a
carrier, plain or with a steady tone, not someone talking: speech swings
10 dB and more between frames. The recording is thrown away
(`Output::Discard`: files and index row removed) and the frequency locked
out. `serve` saves the lockout as a channel override by `spur detector`,
so it survives restarts and shows as "Spur" on the Channels page until an
admin unlocks or resets it.

Comb guard (`--background-secs`, 300 by default): a switching power
supply near the antenna puts a comb of steady lines across the band, one
every multiple of its switching frequency, each a few dB over the noise.
On a grid scan every line used to open as a station. The detector now
learns a background per slot: the 10th percentile of its 1 s mean SNR over
the last `--background-secs` (from 10 s on). A background of 1.5 to 15 dB
raises that slot's open and close thresholds by as much, so a line closes
and stops opening, while a station on the same channel still opens once
it clears the line by the usual margin. A steady level over 15 dB is taken
for a real carrier and left to the spur detector. A busy channel is not
raised unless it is on more than 90% of the time. The serve status line
reports how many channels are raised and, when the raised ones are evenly
spaced, the comb (`comb: 6 lines every 260 kHz`): `Detector::comb`.

Many supplies cycle, though: on Masen's RSP1A (Nov 2026) the whole comb,
lines every ~262 kHz at 5-8 dB, came up together for tens of seconds and
then went away, so no channel sat on a line most of the time and the
background stayed at zero. The pulsed comb guard catches that from the
coincidence instead: when four or more slots cross the open threshold
within one second, none over 15 dB, and at least four of them lie on one
evenly spaced grid (`comb_members`), they are comb lines. Their attacks are
cancelled, and for the next 30 minutes each must clear the level it rose
to by 6 dB to open (and stays open only that far up). Every later cycle of
the comb refreshes that. Linked repeaters keying up together are not
evenly spaced and are usually stronger, so they get through. The status
line counts the comb pulses seen.

Channels with `mode = "afsk1200"` (144.390 APRS and 144.920 in
`config/rainier.toml`) decode AX.25 packets instead of recording audio
(`afsk::AfskDecoder`). The discriminator output goes, without
de-emphasis, into mark and space correlators over one bit. Five slicers
then weigh space against mark from -6 to +6 dB, to cope with
pre-emphasis tilt, and each has its own clock recovery, NRZI and HDLC
deframer. Frames with a good FCS are kept once. Each packet lands in the
`packets` table of `index.sqlite` (index migration 4) as monitor text
(`SRC>DEST,PATH:info`), plus the raw frame. The web UI's Data page
lists them, through `GET /api/v1/packets`. `serve --kiss 127.0.0.1:8001`
also serves them as KISS over TCP, so APRS software can treat the scanner
as a receive-only TNC. No APRS field parsing happens here.

`serve` reads packets on a thread of their own (`scanner/packets.rs`,
`ScannerConfig::packets_apart`): the scanning loop copies the discriminator
output of each channel that may carry packets to it, 0.1 s at a time, and
gets the frames back a moment later. The audio waits in memory only. In the
loop a `PreambleDetector` stays, so that bursts are muted for live listeners.
It is the same decoder on the same samples, so it finds the same packets; a
test compares the two. `serve --packets-in-loop` goes back to the old way.
`scan` always reads in the loop, so that its output comes in the same order
every time.

`serve --feed 127.0.0.1:8002` lets a radio next to the scanner's antenna,
such as an AllStarLink node, pause the scanner while it transmits and send
its own channel's audio (`crates/cli/src/serve/feed.rs` has the wire format,
[tools/allstar](../tools/allstar/README.md) the node's side). The pause is
`Scanner::set_paused`: blocks are still cut and timed, but the detector
doesn't see them.

`scanner serve --source loop:<recording> --config ... --profile ...` is the
long-running mode: a radio thread pushes samples into a lock-free ring
(`scanner_sources::ring`, drops counted and zero-filled so timestamps never
slip), the DSP thread scans, and the recorder thread writes. The source is a
radio (`--source sdrplay` or `--source airspy`, below) or a recording replayed at its real rate
(`replay:` once, `loop:` forever). Ctrl-C closes open transmissions and exits. With `--status-every <s>`
it prints a debug status line (DSP load, ring fill, drops, active channels)
that often; it is off by default because `GET /api/v1/status` has the same
numbers. Under systemd the line goes to the journal at debug priority.

`serve` also starts the HTTP API (`--http 127.0.0.1:8080` by default, `off`
to disable), routes under `/api/v1` (see `crates/web/src/lib.rs`):
`status` (live snapshot: active channels, noise floor, DSP load, drops),
`recordings` (search by `freq_min`/`freq_max` Hz, `since`/`until` Unix s,
`min_secs`, `tone`, `dtmf` (digits contained, or `any`), `cw` (text contained, any case, or `any`); page with `before_id`), `recordings/{id}` and
`recordings/{id}/audio` (the Opus copy if there is one, else the WAV;
`?format=wav` or `?format=opus` to choose; HTTP range requests). Each needs a
permission; see below.

### Data decoded from recordings (`scanner decode`)

Modes that needn't be decoded as they come in are decoded from the
recordings afterwards, by a program of its own, so that the live loop does
only what streams to the web UI. `serve --decode` makes the recorder queue
each finished FM and SSB recording in the `decode_jobs` table;
`scanner decode --out <folder>` takes them one at a time at the lowest
priority, new ones as they came, and stores what it finds in the `data` table
(`scanner_store::data`). It looks for work every 2 s, and only reads the queue
when the index changed. `--backfill` also queues the recordings already
there, for when no new one waits, and `--once` ends when nothing does.

- **SSTV** (`crates/decode/src/sstv.rs`): the `slowrx` crate finds the start
  code and draws the picture, kept as a PNG next to the recording's WAV. A
  picture cut short is kept if at least 15 % of it came. Pictures count
  towards the disk budget and go with their recording.
- **Weak SSTV** (`crates/decode/src/lines.rs`): the squelch cuts a weak
  picture into several recordings, and its start code may be lost. If a
  recording has the even sync pulses of a picture's lines but no whole
  picture was read, it is `held`. Once the frequency has been quiet for 30 s,
  the lines are looked for in all the session's recordings on one time scale,
  those on the next 2.5 kHz steps included. The spacing of the pulses tells
  the mode. What comes out replaces the parts already stored. The ignored
  test `real_recordings` draws the pictures in a folder of recordings.
- **VARA FM and Modem73** (`crates/decode/src/session.rs`): a session is many
  short transmissions, so a recording that sounds like one is only marked
  `held`. Once its frequency has been quiet for 30 s, all the recordings
  around it, up to 30 s apart, are decoded joined together, and stored as
  `data` rows of the kind `session`. VARA is told by the repeats inside its
  symbols (`ofdm.rs`); anything else as steady, that isn't packet radio, is
  tried as Modem73. Two programs do the reading, each only if `scanner
  decode` is given its path:
  - `--vara`: `vara-decode`, built with `cargo build --release` in
    `tools/decode/vara-decode`. It is apart from the workspace because it
    builds on another project's modem,
    [xara-streisand](https://github.com/Tom-Neverwinter/xara-streisand)
    (MIT), from its repository. VARA is decoded with a key made from the
    calls in the first transmission, so without that nothing can be read.
  - `--modem73`: the stock [modem73](https://github.com/RFnexus/modem73),
    which is given the audio over TCP and gives back KISS frames. It takes
    audio as it would from a sound card, and drops what it has no time for:
    `--modem73-speed` (2) is how much faster than on the air it gets it.
  Modem73's frames are stored as `packets` with a `modem`; the time on them
  is within a second or two. What a VARA link carried stays with its row.
  Winlink mail is read from both (`scanner_core::winlink`).
  `crates/decode/src/session.rs` has an ignored test that runs both programs
  on audio.
- **Unidentified data** (`crates/decode/src/unknown.rs`): what is as steady
  but wasn't read by any of these is stored as the kind `unidentified`, one
  row a session. Level and spectrum tell it from hiss, tones and speech; the
  file has the measurements the limits come from, and an ignored test that
  says what it makes of recordings, for when a limit has to move.
- To add a mode: a function in `scanner_decode::decode` if one recording is
  enough, else a reader in `session.rs`. What it finds is stored under a kind
  the Data page knows, with the mode as its badge.
- A recording the decoder ended on twice (a crash, or out of memory) is
  given up on. To change a decoder so that old recordings should be looked
  through again, raise `scanner_decode::VERSION`; `--backfill` then takes
  them up, and what it finds replaces what was found before.
- On the Pi, `tools/decode/scanner-decode.service` runs it with idle CPU and
  disk priority and a memory limit.
- A hub gets its sites' `data` rows with the rest of the index and fetches a
  picture's file when someone first looks at it. Each site decodes its own.

FM audio is recorded up to 3.4 kHz (8 kHz sample rate). A channel or repeater
with `wide_audio = true` (Wide audio in its form) is recorded up to 6.8 kHz (16 kHz
sample rate), which data modes that fill the channel need, such as VARA FM
wide. Its files are twice the size.

With `decode = false` a channel's or repeater's recordings are not queued for
the decoder, and `--backfill` leaves those made meanwhile alone too. Packets
and FT8 are still decoded as they are heard.

### Accounts and permissions

People log in with a password (browser session); scripts use an API token.
Accounts live in `auth.sqlite` (default: in `--out`; `--auth-db` to move it),
created owner-readable only. There is no default account:

```sh
scanner admin create masen                 # an admin; prompts for a password (10+ characters)
scanner admin create rick --group members  # or in other groups
scanner admin groups rick admins           # change which; also the way back in if admins are locked out
scanner admin token create backup --expires-days 90   # prints scn_... once
scanner admin list | token list | token revoke 3 | passwd masen | delete masen
scanner admin acl export > access.toml     # groups, permissions, members, sign-up settings
scanner admin acl import access.toml --dry-run        # what loading it would change
scanner admin logout                       # end every browser session
scanner admin audit                        # logins, failures, changes
```

Permissions are dotted keys (`recordings.play`), listed in
`crates/web/src/perm.rs` with the names the Admin page shows. What someone
may do is the `anonymous` group's permissions, plus their groups', plus their
own; nothing takes one away. To add a permission, add a key and a `CATALOG`
entry there and call `require` with it in the route, and add the
route to the tests in `tests.rs`.

- `admins` always has `*` (everything, including what is added later), and
  one active admin always remains. `anonymous` is visitors. It is filled
  once, on a new or upgraded database, from `--public-recordings`,
  `--public-audio` and `--private-live`; after that the flags do nothing.
- `admin.users` lets someone manage users and groups, but only hand out
  permissions they have, and only touch accounts and groups that have no
  more than they do. Loading an access file needs everything.
- Sign-ups are `closed`, `approval` or `open`. They are limited to 3 a day
  from one network (a /64 for IPv6), a daily total, and a number waiting;
  requests nobody answers go after 30 days.
- With `TURNSTILE_SITE_KEY` and `TURNSTILE_SECRET_KEY` set, a sign-up also
  needs a Turnstile token (`turnstile.rs`). Only then does the Content
  Security Policy allow `challenges.cloudflare.com`.
- Behind a reverse proxy on the same machine every visitor comes from
  127.0.0.1, so one of them failing logins would lock out everyone.
  `--client-ip-header CF-Connecting-IP` takes the address from the proxy's
  header. It is believed only on connections from the machine itself.
- A token acts for the account that made it, with all its permissions or a
  `scope` of them, and stops when the account does. Tokens made with
  `scanner admin token` have no owner and can do everything.
- Node commands come from the nodes' files (`--node`), and each adds a
  permission `node.run.<id>`. `node.codes` lets someone set up one-time codes
  for giving them over the air; `scanner admin codes` lists, removes and
  imports codes. Their secrets are kept readable in `auth.sqlite`, since
  checking a code needs them, and are never in the access file.
- Loading an access file makes the groups match it: groups it leaves out are
  deleted. Users it names get the groups and permissions in it, users it
  leaves out keep theirs, and names with no account here are skipped.
  Permissions this build doesn't know are kept.

(`--db` points the commands at another `auth.sqlite`; they are safe to run
while `serve` is up.)

- `POST /api/v1/auth/login` `{"username","password"}` sets an `HttpOnly`,
  `SameSite=Strict`, `Secure` session cookie and returns a `csrf_token`.
  Requests that change something and are authenticated by the cookie must
  send it back in `X-CSRF-Token`. Bearer tokens don't need it.
- `GET /api/v1/auth/session` says who you are (and returns the CSRF token);
  `POST /api/v1/auth/logout`; `POST /api/v1/auth/password`
  `{"current","new"}` ends every other session of the account.
- `GET/POST /api/v1/auth/tokens`, `DELETE /api/v1/auth/tokens/{id}`.
- Passwords are argon2id hashes; session cookies and tokens are stored only
  as SHA-256 hashes. Sessions end after 24 h unused or 7 days in total.
  After 5 failed logins from one address or for one username, each further
  failure doubles a lockout (up to 15 minutes; `429` with `Retry-After`).
- Browsers send `Secure` cookies only over HTTPS or to localhost. Put the
  scanner behind a TLS reverse proxy when it is reachable from outside;
  `--insecure-cookies` is for plain HTTP on a trusted LAN.

```sh
scanner serve --source loop:out/ci_smoke --config config/example-2m.toml \
    --profile 2m-25k --out out/live
curl localhost:8080/api/v1/status
curl -H "Authorization: Bearer scn_..." localhost:8080/api/v1/recordings
```

### Web interface

`scanner serve` also serves a browser UI at `http://127.0.0.1:8080/`
(`--http` sets the address). It is plain HTML, CSS and JavaScript in
`crates/web/ui/`, compiled into the binary, with no build step and nothing
loaded from other sites. Edit the files and rebuild to change it. The
script is a file per part of the UI in `crates/web/ui/js/`, served joined
in file order as one `/assets/app.js` (see `APP_JS` in
`crates/web/src/ui.rs`): the parts share one scope, so code that runs at
load can only use what earlier files declare.

- **Live**: status, a spectrum and waterfall of the profile's span with
  active transmissions marked, what is on the air now, and the latest
  recordings. Click the spectrum to see that channel's recordings.
- **Recordings**: search by channel or frequency, start time and length,
  then play in the browser (the player can step through the list, and
  plays the small Opus copy) or download the WAV. Those allowed can star a
  recording (retention never deletes it) or delete one (its WAV, Opus copy
  and index row go at once); "Starred only" lists the starred ones.
- **Timelines**: above the recordings and packets tables, every call (a
  line) or packet (a dot) matching the filters, time across and frequency
  up, for the past 3 days unless Since says otherwise. They ask for up to
  20,000 rows apart from the table's page, and the server runs calls on one
  frequency together when they are under ~1.5 px apart at that zoom
  (`merge`), so a busy net night stays a few bars. Packets stay single
  dots, drawn faint so busy hours look brighter. Click a merged bar to zoom
  in; drag to narrow the page to a time range.
- **Nets**: nets someone has written down (the `nets` table in
  `settings.sqlite`) and, for each, what was recorded every time it was due
  over the last five weeks; plus conversations that repeat at the same time
  on the same weekday and may be nets. `scanner_store::nets` works both out
  from the recordings at each request, and nothing is stored: overs are
  grouped by channel and DMR talkgroup, a half hour counts with 10 overs and
  4 minutes of talk, and a time of the week has to be heard in 3 weeks and
  75 % of those the scanner was recording. Channels that carried the same
  overs count as one. Times are local to `serve --time-zone`. A net with
  `auto_transcribe` has each session transcribed as it comes in, up to its
  usual length, one copy per over. `nets.view` shows the page (its calls
  need `recordings.view` as well) and `nets.edit` changes nets; setting one to
  transcribe itself also needs `transcripts.request`. `scanner nets import
  config/rainier-nets.toml --out <folder>` adds a file's nets, and `scanner
  nets find` prints the search's results.
- **Data**: everything decoded that isn't voice (`GET /api/v1/data`,
  `crates/web/src/data.rs`): pictures and Winlink sessions one by one, and
  APRS packets, other packets and FT8 messages counted together between them,
  with a chart of the last day. Its views show one kind each: APRS, Winlink,
  Pictures, FT8, and Raw, which has every AX.25 frame. They are filtered by
  frequency, Since and Until, and text anywhere in the `SRC>DEST,PATH:info`
  line. `#/packets` and `#/ft8`, from before, lead to the views. The
  Winlink view (`#/data?view=winlink`, `GET /api/v1/winlink`) shows the
  mail stations passed in AX.25 connections. `scanner_core::winlink` works it
  out from the stored frames at each request, so it covers packets from
  before the feature: it puts the numbered frames in order (filling holes
  from repeats), reads the B2F proposals and blocks, joins transfers resumed
  in a later session and unpacks the LZHUF data up to the first missing byte.
- **Channels**: every watched slot with its name, type, mode and lockout or
  priority flag; repeaters link their input and output.
- **Account** (the button at the top right): log in and out, sign up, change
  your password, and create or revoke your API tokens.
- **Admin**: storage and data use, users, groups, sign-ups, the access file,
  everyone's tokens and the activity log, each with its permission.

A tab shows only to those with its permission.

The Channels page has a page for each frequency, with its notes, comments and
history. What someone may do there:

- `channels.comment`: comment on any frequency, and delete their own.
- `channels.label`: names, callsigns, tones and notes, also on a frequency
  nobody has listed. It changes nothing about what is recorded.
- `channels.edit`: everything else, such as adding and removing channels,
  their mode and bandwidth, loading a list, and deleting anyone's comment.

Only the admins group has the first two to begin with; add them to other
groups on the Admin page. An edit renames the recordings already made on that
frequency, is refused if someone else changed the entry meanwhile, and can be
undone from the history. The routes are at the top of `crates/web/src/lib.rs`.

With `channels.edit`, the Channels page can also lock out a channel, unlock it, or
make it a priority channel. A lockout stops decoding and recording for
everyone, so Lock out asks to be clicked twice; the Live page has no Lock out
button (its Mute only silences a channel in your own tab), but a row's
channel name links to that channel on the Channels page. Changes take effect at once: a recording on a
channel that gets locked out ends there. They are saved in
`<out>/settings.sqlite` and override the channel list until you press Reset
(`DELETE /api/v1/channels/{freq_hz}/override`). A lockout on a frequency
that isn't a watched channel, such as an off-grid signal or a birdie that a
grid slot retunes onto, covers ±5 kHz. Every change goes in the audit log
(`scanner admin audit`). Over the API:

```sh
curl -X PATCH -H "Authorization: Bearer scn_..." -H "Content-Type: application/json" \
    -d '{"locked_out": true}' localhost:8080/api/v1/channels/145212500
```

The UI uses only `/api/v1`. Live data comes over one WebSocket,
`/api/v1/live`: about one status message a second, plus spectrum frames of
1,024 bins (one byte each) at 1, 2 or 5 frames a second. The spectrum stops
while the Live page isn't showing or the tab is hidden, so an idle tab costs
about 1 kB/s. The wire format is documented in `crates/web/src/live.rs`. The
socket checks the same login as the API, and it refuses pages from other
sites (`Origin` must match `Host`). A reverse proxy must therefore pass the
original `Host` header and forward WebSocket upgrades.

**Live listening.** The Live page's speaker controls play what is on the
air. The headphone button on an "On the air now" row pins that channel
(always heard) or unpins it, and the row's Mute button mutes it (never
heard) or unmutes it; a channel is pinned or muted, not both.
**Selected** plays only pinned channels, **Best** plays one transmission
at a time, the strongest one that isn't muted (pins don't matter there),
and **All** mixes everything that isn't muted. The speaker button
beside the volume mutes everything until it is clicked again. Pins, mutes and the mode
belong to the browser tab (session storage), so each tab and each visitor
has its own. A row stays 5 s after its signal drops so its buttons can
still be clicked, and a pinned or muted channel stays listed until it is
unpinned or unmuted. A row's frequency links to that channel's
recordings, and its name to the channel on the Channels page
(`#/channels?freq=146.5200` scrolls to and marks it). The audio is Opus at about 12 kb/s in 40 ms frames, sent over
`/api/v1/audio` (format in `crates/web/src/audio.rs`) and decoded by the
browser's WebCodecs. Squelched channels send nothing. A page whose audio
clock stood still (the computer slept) drops what is queued and its
connection, and joins again when the clock runs. The scanner encodes
only while someone is listening, and it uses a tap that doesn't wait for
the recordings' squelch-tail hold-back, so audio arrives about a quarter
second after the air. Listening needs the same permission as recording
audio (the `live.listen` permission). Building needs CMake, because libopus
is compiled from source (`brew install cmake` or `apt install cmake`).

Every response carries a strict Content Security Policy: same-origin
scripts, styles and connections only, no inline script, and no framing.
(Turnstile, when set up, adds Cloudflare's script and frame.)
Static files are revalidated with ETags, so repeat visits cost a 304.

`scanner run` writes `out/YYYY/MM/DD/146.5200_20261122T065403.123Z.wav` per
transmission (via `.wav.part` and a rename) and one row per transmission in
`out/index.sqlite`. Next to each WAV goes an Ogg Opus copy (`.opus`, mono,
16 kb/s, 40 ms frames) for the web player: about an eighth of the size, and
it decodes to exactly the WAV's length. `--no-opus` skips it; audio rates
Opus can't take (anything but 8, 12, 16, 24 or 48 kHz) get no copy.

Recordings are kept within a disk budget (`--disk-budget-gb`, default 8;
0 for none). Past 95 % of it, the recorder deletes the oldest recordings
(WAV, Opus copy and any `.part` a crash left) until usage is under 85 %, and
marks their index rows `expired`, so the log of what was heard outlives the
audio. It also deletes to keep `--min-free-gb` (default 1) free on the
filesystem. Usage is the sum the index holds for finished recordings, so a
pass never walks the folder; files added by hand and recordings still open
don't count. A pass runs at startup and after each recording closes. The
Admin page and `GET /api/v1/storage` show usage, free space and what was
deleted. Starred recordings (`PATCH /api/v1/recordings/{id}` with
`{"starred": true}`) are skipped, even to keep the free-space floor, so a
disk full of starred recordings stops retention rather than losing them.
`DELETE /api/v1/recordings/{id}` deletes one by hand, starred or not, and
removes its row instead of marking it expired.

Everything the web interface sends is counted per class (visitors and other accounts with an allowance, or `budget.exempt`) and UTC calendar
month (HTTP bodies and headers, and WebSocket messages; TCP/TLS overhead
comes on top) and kept in `settings.sqlite`. They share a
monthly allowance, `--anon-egress-gb` (default 3, 0 for none): past 80 %
their spectrum drops to one frame a second, and once it is spent their
spectrum, live audio and recording audio stop until the month turns, with a
banner saying when. Accounts with `budget.exempt` are
never held back. The Admin page and `GET /api/v1/egress` show this month
and the ones before. `--json` prints a machine-readable summary that
`synth score` reads.

How the pipeline fits together (PLAN.md 3.2–3.4):

1. `channelizer::Analyzer`: one forward FFT per block (2^17 points at 8–10
   MS/s, 76 Hz bins, 25 % overlap, ~9.8 ms of new samples per block).
2. `detector::Detector`: slot SNR = integrated power in the slot window over
   the per-segment noise floor; `idle → attack → active → hang` per slot.
   Fallback grid windows tile the band (each reaches halfway to the next
   grid slot, or to the edge of an explicit slot's channel); explicit slots
   only open for a signal centred on them. Grid slots are the `spacing`
   raster plus, with `simplex_spacing`, every multiple of that step (10 kHz
   on 2 m, for simplex on 146.56, 147.58 and the like). A grid position is
   dropped only when it falls inside an explicit slot's channel, and a gap
   between two explicit channels with no grid slot gets one at its middle.
   A grid slot competes with any slot within a channel of it, so a signal
   wider than the narrow windows opens only the one it is centred on.
3. On open, `scanner::Scanner` builds a chain for the slot (grid slots retune
   to the measured centre, rounded to 2.5 kHz) and replays the pre-roll blocks
   it kept. Each chain: `channelizer::Extractor` (bin slice × filter, small
   IFFT, ~31–39 kS/s) → FM discriminator → 530 µs de-emphasis → rational
   resampler to 8 kHz → 300 Hz high-pass (CTCSS) → audio.
4. `scanner_store::Recorder` (its own thread) writes WAVs and index rows.

Stage benchmark (ns per input sample and share of a core at 10 MS/s):

```sh
cargo bench -p scanner-core --bench pipeline
```

End-to-end benchmark: the whole `Scanner` over the 2 m band at 10 MS/s
(idle, 8 voice channels plus APRS, and 16 voice channels), with a
fingerprint of everything it output. A refactor that should change nothing
must leave the fingerprints as they were; quote both benches before and
after in the PR.

```sh
cargo bench -p scanner-core --bench scanner
```

A recording path can be given as `name`, `name.sigmf-meta` or `name.sigmf-data`.

### Releases

A release is a git tag, `v` and a version (`v1.2.0`, or `v1.2` for short), on
a commit of main. The version is written as the tag has it. Push one, or make it with GitHub's "Draft a new release":

```sh
git tag v1.2.0 origin/main && git push origin v1.2.0
```

No file holds the version. `crates/cli/build.rs` asks git for it
(`crates/cli/git_version.rs`), and `scanner --version`, the What's new page,
the cards on the All sites page and `GET /api/v1/news` show it:

| Built from | Version |
|---|---|
| the tag | `1.2.0` |
| 5 commits after it | `1.2.0+5.g1a2b3c4` |
| source with changes that aren't committed | `1.2.0+dirty`, `1.2.0+5.g1a2b3c4.dirty` |
| a repository without tags | `0.0.0-dev+g1a2b3c4` |
| source without its git repository | `0.0.0-dev` |

`git pull` alone doesn't always bring a new tag: `git fetch --tags` before
building a release.

What's new is in `crates/web/news.toml`. A change people will notice adds an
entry there, with its pull request's number and no version. The build looks
up which pull requests each tag contains (from the "Merge pull request #12"
and "Title (#12)" subjects on main, so don't use rebase merges), and an entry
goes with the first release that has all of its own. Until then it is under
"Not in a release yet". A shallow clone doesn't have that history, and goes
by the entries' dates.

`.github/workflows/release.yml` runs for each tag: it checks that the program
built from it gives that version, and writes the GitHub release from the same
entries (`scanner news`). Text already written there is left alone. A tag like
`v1.2.0-rc.1` becomes a pre-release, and its entries still wait for `v1.2.0`.
No programs are attached: the ones on the Pis are built with SDRplay's
API and mbelib, which can't be passed on.

### Database migrations

The scanner keeps three SQLite databases: the recordings index
(`<out>/index.sqlite`, `scanner_store::index::SCHEMA`), the accounts
database (`auth.sqlite`, `scanner_web::auth::SCHEMA`) and settings edited
while running (`<out>/settings.sqlite`, `scanner_store::settings::SCHEMA`). Each schema is a list
of migrations in `scanner_store::migrate`; `PRAGMA user_version` records how
many have run and `PRAGMA application_id` marks which database a file is
(`SCNI`, `SCNA` or `SCNS`), so passing one where another belongs fails cleanly.

- The writer upgrades on open: the recorder for the index, `scanner serve`
  and `scanner admin` for accounts. All pending steps run in one
  `BEGIN IMMEDIATE` transaction, so a failed step changes nothing and two
  processes can't migrate at once.
- Before upgrading a database that holds data it saves
  `<file>.v<old version>-<unix seconds>.bak` next to it, with the same
  permissions as the database.
- A database from a newer scanner is refused with a message, never
  downgraded.
- The web API opens the index with `Index::open_reader`, which requires the
  current version and doesn't migrate.

To change a schema, append a `Migration` (SQL, or a Rust function for data
changes) to its list. Never edit one that has shipped. Then update the
snapshot that `schema_snapshot` compares against
(`crates/store/schema/index.sql` or `crates/web/schema/auth.sql`) and add
an upgrade test from the previous version. Databases made before migrations
existed are adopted as version 1, so later steps must not use
`IF NOT EXISTS`.

### SDRplay (RSP1A)

The SDRplay backend is behind the `sdrplay` cargo feature, because it needs
the vendor's SDRplay API 3.x, which can't be redistributed. Install the API
from sdrplay.com (it puts `sdrplay_api.h` in `/usr/local/include` and starts
the `sdrplay_apiService` daemon), then:

```sh
cargo build --release -p scanner-cli --features sdrplay
target/release/scanner devices        # lists sdrplay:<serial>  <model>
target/release/scanner serve --source sdrplay --config config/rainier.toml \
    --out out/live [--lna 3 --gr 40 --rate 8e6 --center-mhz 146.0125]
```

Set `SDRPLAY_API_INCLUDE` if the header is somewhere else. Without the
header the feature still builds (with a warning) so CI can check it, but the
radio then fails to open with a message saying to install the API and rebuild. The library is
opened at run time (`SDRPLAY_API_LIB` overrides where), so the binary starts
and explains what is missing on a machine without the API. Only another
program holding the radio (SDRconnect, SDRuno) stops it from opening.

Radio options: `--lna` (LNA state, 0 is the most gain), `--gr` (IF gain
reduction 20–59 dB), `--rate` (2–10.66 MS/s), `--center-mhz` (default: middle
of the profile's span plus 12.5 kHz), `--if-bw-khz` (8000), `--agc <dBFS>`
(off by default, because AGC steps make the noise floor jump), `--ppm`,
`--bias-t`, `--fm-notch`, `--dab-notch`. Overload warnings, samples the API
reports lost and unplugging show up in the
status line; unplugging ends the run after the open recordings are written.

How it fits: `crates/sources/sdrplay/shim.c` is the only code that sees the
vendor header; it gives Rust a small interface (`scanner_sdrplay.h`).
`scanner_sources::sdrplay::StreamState` (plain Rust, unit tested without the
API) interleaves each callback's I and Q arrays into full ring blocks and
counts jumps in the API's sample counter. It does not zero-fill them: on an
RSP1A the counter reported about 9 minutes of gaps per 49 minutes while the
radio delivered 7.91 of 8 MS/s, and filling them ran timestamps minutes into
the future. `SCANNER_SDRPLAY_FILL_GAPS=1` turns filling back on. Live
timestamps still come from the sample count, but `serve` steps the clock
whenever a sample would be stamped after the moment it was read, or longer
before it than the ring can hold (`SampleClock::discipline`); the status line
reports those steps.
`crates/sources/sdrplay/fake/run-e2e.sh` builds the feature against a
stand-in header and runs `serve` against a fake API library that streams a
keyed carrier, so the whole path can be exercised without the SDK or a radio.

### Airspy (R2, Mini)

The Airspy backend is behind the `airspy` cargo feature and links libairspy
(open source; `brew install airspy` on macOS, `apt install libairspy-dev` on
Debian). The build finds it with `pkg-config libairspy`, or set
`AIRSPY_LIB_DIR`. No background service is involved: libairspy talks to the
radio over libusb while `scanner` runs.

```sh
cargo build --release -p scanner-cli --features airspy   # or airspy,sdrplay
target/release/scanner devices        # airspy:<serial>  Airspy R2  10, 2.5 MS/s  <firmware>
target/release/scanner serve --source airspy --config config/rainier.toml \
    --out out/live [--airspy-gain linearity:14 --rate 10e6 --center-mhz 146.0125]
```

`--source airspy:<serial>` picks one radio by the hex serial `devices` (or
`airspy_info`) prints. Radio options: `--rate` (10 or 2.5 MS/s for an R2, 6
or 3 for a Mini; default 10 MS/s), `--airspy-gain` (`linearity:N` or
`sensitivity:N`, presets 0–21 where more is more gain; `manual:LNA,MIXER,VGA`;
`agc:VGA`), `--center-mhz`, `--ppm` (applied to the tuning frequency),
`--bias-t`, `--packing` (12-bit packing on USB). The SDRplay-only options
(`--lna`, `--gr`, `--if-bw-khz`, `--agc`, notches) are ignored.

How it fits: `crates/sources/src/airspy/ffi.rs` declares the libairspy calls
we use (no C shim, the header is public and stable). libairspy converts the
R2's real 20 MS/s ADC stream to float IQ on its own thread, and
`scanner_sources::airspy::StreamState` (unit tested without the library)
gathers its ~65k-sample transfers into ring blocks. Buffers libairspy drops
when its consumer falls behind are reported per transfer and zero-filled, so
timestamps stay right. Unplugging stops libairspy's stream; the radio thread
sees that and `serve` reopens the radio like it does for an SDRplay. The R2
samples real, so there is no DC spike at the tuned frequency; the default
`--dc-notch` costs nothing there since the LO sits between channels.


### DMR and the AMBE+2 vocoder (`mbelib`)

`crates/core/src/dmr` decodes DMR without outside code: `rx` turns the
channel's IQ into bursts (FM discriminator, 48 kHz, RRC matched filter, sync
search, then predicted bursts every 30 ms), `calls` follows each timeslot's
calls and link control, `fec` and `burst` hold the codes and bit layouts, and
`tx` is a transmitter the tests use. `matches_reference_bursts` checks our
encoders against bursts from MMDVMHost. `demod::dmr::DmrVoice` plugs it into
the scanner, which opens one recording per call (`scanner::emit_calls`).

`crates/core/src/ysf` does the same for System Fusion: `rx` finds the 20-symbol
sync, fits the symbol levels from it (so deviation and polarity don't matter)
and only locks when the FICH decodes; `calls` follows header, voice and
terminator frames; `frame` and `fec` hold the layout, convolutional code,
CRC and whitening; `matches_reference_header` checks against MMDVMHost.
DN and V/D mode 1 voice is AMBE+2, so it uses the same vocoder and `.amb`
files as DMR. VW (IMBE) calls are recorded with their callsigns but silent.

`crates/core/src/dstar` is D-STAR: `rx` averages the discriminator over a bit,
finds the 24-bit frame and data syncs by correlation (timing, slicing level
and polarity come from the fit), decodes the header, then steps 96-bit frames,
re-aligning on the data sync every 21st frame. A data sync found without a
header holds its frames until the next one confirms it. `header` is the
header's coding, `frame` the AMBE layout and slow data. D-STAR's AMBE is the
older 3600x2400 codec, so its frames are written with a `.dst` file header
and decoded with `vocoder::Codec::Ambe`.

Voice audio needs the `mbelib` feature, like `sdrplay`:

```sh
# mbelib-neo (preferred): https://github.com/arancormonk/mbelib-neo
cmake -S mbelib-neo -B build -DCMAKE_INSTALL_PREFIX=$HOME/.local/mbelib-neo
cmake --build build && cmake --install build
MBELIB_DIR=$HOME/.local/mbelib-neo cargo build --release -p scanner-cli --features mbelib
```

`crates/core/build.rs` looks for mbelib-neo, then classic mbelib, under
`MBELIB_DIR`, `/usr/local`, `/opt/homebrew` and `/usr`, and links the static
library when there is one (mbelib-neo's shared library uses an `@rpath`
install name on macOS). A prebuilt release archive whose objects are LTO
bitcode (the macOS release tarballs are) can't be read by an older local
linker, so when the `.a` holds bitcode and a shared library sits beside it,
the build links the shared library and puts its folder on the binary's
rpath instead. `MBELIB_LINK=static` or `dylib` forces either. `crates/core/mbelib/shim.c` is the only code that
sees the header. Without a library the feature still builds with a warning
and DMR calls are recorded as silence plus `.amb` frames; `scanner serve`
says so at start. `cargo test -p scanner-core --features mbelib vocoder`
decodes a few frames with the real library.


#### Calibrating gain

Needs a `--features sdrplay` build:

```sh
scanner calibrate --config config/rainier.toml [--dwell 2] [--lna-states 0,2,4] [--gr-steps 59,40,20] [--json]
```

It steps the radio from least gain to most (LNA states x IF gain
reductions, 50 steps by default, about two minutes) and measures at each:
mean and peak level, clipping, the noise floor, narrow peaks over floor +
10 dB, and the SNR idle slots read on noise. `calibrate::suggest` then
drops steps that clip, overload or grow new peaks (intermod), finds where
the floor starts rising dB for dB with the gain (the antenna's noise taking
over from the radio's), and suggests 5 dB above that, plus open/close
thresholds that noise alone reaches 0.1 % of the time. A noisy site or a
small antenna gets less gain than a quiet one; nothing is tuned to one
setup. Stop `serve` first: both want the radio.

## Synthetic captures (`tools/synth`)

Requires Python 3.10+ and [uv](https://docs.astral.sh/uv/).

```sh
cd tools/synth
uv run synth describe scenarios/ci_smoke.yaml
uv run synth generate scenarios/ci_smoke.yaml -o ../../out/ci_smoke
cargo run --release -p scanner-cli -- peaks ../../out/ci_smoke
```

`generate` writes:

- `<out>.sigmf-data` / `<out>.sigmf-meta`: the IQ recording (ci16 by default,
  quantised to `adc_bits`), with one SigMF annotation per transmission
- `<out>.truth.json`: ground truth (frequency, start/end time and sample,
  SNR, deviation, CTCSS, audio kind) for detection metrics
- `<out>.truth/<id>.wav`: the modulating audio of each transmission at 8 kHz,
  for golden-audio comparisons

Scenario format is documented at the top of `src/synth/scenario.py`.
Bundled scenarios:

| Scenario | Rate | Purpose |
|---|---|---|
| `ci_smoke.yaml` | 2.5 MS/s, 2 s | CI: overlap, narrow channel, off-frequency TX |
| `impairments.yaml` | 2.5 MS/s, 3 s | DC offset, IQ imbalance image, spur, drift |
| `full_band_busy.yaml` | 10 MS/s, 20 s | Full 2 m band benchmark (~800 MB; use `--duration`) |

`synth.analysis` holds the numpy/scipy reference demodulator and comparison
metrics (alignment, SNR against reference, tone SINAD).

Score a scanner run against ground truth (recall, start/end error, audio SNR
against the truth audio, false positives):

```sh
scanner run ../../out/ci_smoke --config ../../config/example-2m.toml \
    --profile 2m-25k --out ../../out/run --json > ../../out/run.json
uv run synth score ../../out/ci_smoke.truth.json ../../out/run.json
```

Tests:

```sh
cd tools/synth
uv run --extra test pytest                       # generator tests
SCANNER_BIN=../../target/release/scanner \
  uv run --extra test pytest                     # plus Python -> Rust end-to-end
```

## Recording real captures

Until `scanner record` exists (Phase 2), capture SigMF-compatible raw files
with vendor tools and write a `.sigmf-meta` by hand: datatype `ci16_le`,
sample rate, center frequency and UTC start time. At 10 MS/s int16 a capture
is ~40 MB/s, so keep clips to 30 s – 2 min.
