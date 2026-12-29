# sdr-scanner

Scan and simultaneously decode multiple narrowband FM streams from a wide chunk of spectrum. It writes one WAV per transmission and serves a web UI for live spectrum, listening and recordings.

## Build

Needs stable Rust 1.85+ and CMake (libopus is built from source).

```sh
cargo build --release -p scanner-cli
```

The binary is `target/release/scanner`. To use an SDRplay radio, install the SDRplay API 3.x from sdrplay.com and build with `--features sdrplay`. For an Airspy R2 or Mini, install libairspy (`brew install airspy`, or `apt install libairspy-dev`) and build with `--features airspy`; `scanner devices` lists what it finds.

Every NBFM channel, listed or on the fallback grid, also listens for DMR, System Fusion (C4FM), D-STAR and AFSK1200 packet. When one of them shows up (two DMR or C4FM syncs, a D-STAR header, a packet that passes its FCS), the channel switches to that decoder: calls are recorded under their own mode and packets are logged, and the FM recording of the digital noise is thrown away. An FM transmission that runs on into C4FM within the hang time (a Fusion repeater) keeps its FM part. `--no-auto-detect` turns this off, so only a channel's `mode` decides.

DMR channels (`mode = "dmr"`) are decoded natively: calls are recorded per timeslot with their talkgroup, radio ids and talker alias, and the raw AMBE+2 voice frames are kept beside each recording (`.amb`). Turning those frames into audio needs an AMBE+2 decoder, which is not in the default build. Install [mbelib-neo](https://github.com/arancormonk/mbelib-neo) (or classic mbelib) and build with `--features mbelib`; set `MBELIB_DIR` to its install prefix if it isn't under `/usr/local`, `/opt/homebrew` or `/usr`. `scanner ambe <file.amb>...` converts kept frames to WAV later. mbelib is GPL and its patent status is unclear, so a binary built with it is yours to use, not to redistribute.

SSB channels (`mode = "usb"` or `"lsb"`) are demodulated as single sideband voice. Their `freq` is the suppressed carrier, the dial frequency hams give, and the channel is 2.7 kHz of audio (200–2900 Hz) above or below it. SSB has no carrier for the detector to see, so an SSB channel opens on speech energy, averaged over 100 ms, and stays open over pauses for `--ssb-hang` seconds (default 2). A `segments` entry gives part of a band its own mode, so unlisted signals there are watched on a grid of that mode instead of as FM:

```toml
[[profiles.2m.segments]]
start = "144.100 MHz"
stop  = "144.275 MHz"
mode  = "usb"            # bandwidth 2.7 kHz and a 2.7 kHz grid unless set
```

A USB signal found by that grid is recorded on its carrier, worked out from where its speech starts (about 300 Hz above the carrier), to the nearest 100 Hz. Listed channels inside a segment take its mode unless they set their own. The 2 m example profiles now record 144.100–144.275 as USB, with 144.200 listed.

FT8 channels (`mode = "ft8"`, `freq` the USB dial frequency, 144.174 MHz on 2 m) are decoded rather than recorded. FT8 signals are usually too weak to open the detector, so the channel is demodulated all the time: its USB audio (100–3100 Hz above the dial) is cut into 15 s slots on UTC :00/:15/:30/:45 by the sample clock, and each slot is decoded on a thread of its own with [ft8_lib](https://github.com/kgoba/ft8_lib) (MIT, vendored in `crates/core/ft8_lib`). Each message is stored in the index (`ft8` table: slot time, SNR, DT, audio frequency, message, and the to/from callsigns, grid and report picked out of it), listed on the FT8 page and served at `/api/v1/ft8` (`?call=` filters by callsign). The slot timing comes from the host clock, so keep it on NTP: the decoder tolerates about ±1.5 s. SSB grid slots stay out of an FT8 channel's passband. Decoding runs all the time, so anyone who may change channels can switch it off with the "Decode FT8" switch on the FT8 page; that locks the channel out (a saved override, like any lockout), and a locked-out FT8 channel is neither demodulated nor decoded. `scanner ft8 <wav>...` decodes 15 s WAV files (as WSJT-X saves them) for testing. ft8_lib finds about three quarters of what WSJT-X does on the same audio (it has no signal subtraction or a-priori decoding); its SNR reads within a few dB of WSJT-X's.

## Run

Make an admin account, then start the scanner:

```sh
scanner admin create masen --db out/auth.sqlite
scanner serve --source sdrplay --config config/rainier.toml --out out
```

Open http://127.0.0.1:8080. Recordings go to `out/YYYY/MM/DD/`, indexed in `out/index.sqlite`.

Without a radio, replay a SigMF recording at its real rate:

```sh
scanner serve --source loop:captures/x.sigmf-meta --config config/rainier.toml
```

Or scan a recording as fast as possible and exit:

```sh
scanner run captures/x.sigmf-meta --config config/rainier.toml --out out
```

DMR calls show radio ids and talkgroup numbers. To show callsigns (from [radioid.net](https://radioid.net)) and talkgroup names (PNWDigital's list, then BrandMeister's for the rest), download the lists into `out/dmr_ids.sqlite`; the lists change slowly, so weekly from cron is plenty, and it's safe while `serve` runs:

```sh
tools/dmr-ids/refresh.sh out        # needs curl; PNW_URL= for a newer PNWDigital CSV
scanner dmr-ids show 3171501 3187   # what's imported, and look ids up
```

With the lists in place the Recordings page's Callsign search also finds DMR calls from the radio ids registered to that callsign.

The Recordings page's **Group by QSO** gathers calls into conversations: overs on a frequency (or on a repeater's input and output, or on channels that keep carrying the same audio) each within a minute of the last. A QSO plays as one timeline with the quiet left out, and **Hide orphans** leaves out lone transmissions.

Transcripts (speech to text, with Mistral's API) are on when `MISTRAL_API_KEY` is set, in the environment or in `out/.env`. Anyone with the permission can then transcribe one recording, or a whole QSO, which keeps transcribing new overs as the QSO goes on. Text shows under each call, the player shows the line being said, and SRT saves it as subtitles. `--transcribe-model` picks the model (default `voxtral-mini-latest`).

To pick gain and thresholds for your antenna, stop `serve` and run `scanner calibrate --config config/rainier.toml`. It sweeps the radio's gain for about two minutes and prints the flags to use.

Useful `serve` flags:

| Flag | Default | |
|---|---|---|
| `--http` | `127.0.0.1:8080` | `0.0.0.0:8080` to listen on the LAN, `off` for no web UI |
| `--public-recordings`, `--public-audio` | off | what visitors may do on a new accounts database; after that it's set on the Admin page |
| `--client-ip-header` | off | behind a proxy on the same machine, the header with the visitor's address (`CF-Connecting-IP` for cloudflared), so that login and sign-up limits count each visitor and not the proxy |
| `--disk-budget-gb` | 8 | oldest recordings are deleted past 95 % |
| `--anon-egress-gb` | 3 | monthly data allowance for visitors and accounts without "No data limit" |
| `--noise-squelch` | 8 | dB of quieting needed to play audio; 0 for power squelch only |
| `--spur-secs` | 300 | a carrier steady this long is dropped and locked out; 0 to turn off |
| `--background-secs` | 300 | comb guard: channels learn steady interference over this long and must rise above it to open; 0 to turn off |
| `--kiss` | off | e.g. `127.0.0.1:8001`: decoded APRS/packet frames as KISS over TCP |
| `--hub` | off | use this scanner from another one too: see [Several sites](#several-sites) |
| `--source none` | | no radio, for a machine with only an AllStarLink node: it records the node's own channel from `--feed`, and the web interface, the Node page and the voice assistant work as elsewhere. See [config/node-only.toml](config/node-only.toml) |
| `--feed` | off | e.g. `127.0.0.1:8002`: a transmitter next to the antenna (an AllStarLink node) pauses the scanner while it is keyed and sends its own channel's audio; see [tools/allstar](tools/allstar/README.md) |
| `--node` | off | an AllStarLink node's file, or a folder of them: the Node page shows what each node is doing and gives it commands, by permission; see [tools/allstar](tools/allstar/README.md) |
| `--lna`, `--gr` | 3, 40 | RSP1A gain; use 9 and 59 near a strong transmitter |
| `--airspy-gain` | linearity:14 | Airspy gain, `linearity:0` to `linearity:21`; see `--help` for the other forms |
| `--halve` | off | scan an Airspy at half its sample rate: 5 instead of 10 MS/s from an R2, enough for a 4 MHz band and light enough for a Raspberry Pi 4 |
| `--packing` | off | pack the Airspy's 12-bit samples on USB, a quarter less data. Use it with `--halve` on a Raspberry Pi 4: without it, an R2 at 10 MS/s lost about 1.5 % of its samples there, and `samples_dropped` did not count them |

`scanner <command> --help` lists the rest.

## Several sites

Each scanner runs by itself: it records, serves its own web interface, and
looks after the AllStarLink nodes on its machine. One of them can also be the
hub, the one address where all of them are used, with one set of accounts.
Two radios on one machine are two sites on that machine.

1. On the hub's Admin page, under Sites, add the site. Copy the key it shows.
   Name the hub itself with `--site-label "Rainier 2 m"`.
2. At the site, put the key in `.env` in its `--out` folder as
   `SCANNER_HUB_KEY=...`, and start it with `--hub https://<the hub's
   address>`.

The site connects to the hub, so it needs no public address of its own, and a
proxy that passes WebSockets (Cloudflare does) is fine.

**A site's own accounts are replaced by the hub's**, including what visitors
may see. The first time, the ones from before are kept in
`auth.sqlite.before-hub-<time>.bak`; to go back, stop the scanner, put that
file in place of `auth.sqlite`, and leave out `--hub`. The site gets password
hashes and one-time code secrets, so only add machines you run.

What crosses the site's uplink, for one on a data plan:

- The list of what was heard, compressed, as it happens; at first, all there
  is. After a break it goes on from where it stopped.
- The sound of a recording, once, when someone plays it at the hub. The hub
  keeps up to 1 GB per site.
- Live audio, the spectrum and the status, while someone at the hub has them
  open.
- About 3 MB a day to keep the connection (an estimate: 600 bytes a minute
  measured inside it, plus what TCP and TLS add).

Without the connection a site keeps doing everything it does, and logins and
one-time codes keep working there. A one-time code used at one site stops
working at the others within about ten minutes, once they are connected.

Removing a site, or giving it a new key, disconnects it at once. The commands
of its nodes are listed with the hub's own permissions, on the Admin page.

## Users and permissions

Every tab, and each thing a tab can do, has its own permission. Users get them from groups or directly, and whatever the Visitors group has, everyone has. The Admin page manages users, groups and sign-ups. Sign-ups are closed until you open them there, either with approval or without.

To keep bots from signing up, make a [Turnstile](https://developers.cloudflare.com/turnstile/) widget in the Cloudflare dashboard for the scanner's hostname, and put its keys in the environment or in `out/.env`:

```sh
TURNSTILE_SITE_KEY=...
TURNSTILE_SECRET_KEY=...
```

Sign-ups then need Cloudflare's check to pass, and are refused while Cloudflare can't be reached. Logging in doesn't use it. Without the keys nothing changes. If people use the scanner under several hostnames, add each to the widget.

Groups, permissions and who is in what can be kept in a file, in version control or for another scanner. It holds no passwords:

```sh
scanner admin acl export --db out/auth.sqlite > access.toml
scanner admin acl import access.toml --db out/auth.sqlite --dry-run
```

## Releases

Push a tag such as `v1.2.0`: the program built from it says `scanner 1.2.0`, and both the What's new page and the GitHub release list what came with it. See [Releases](docs/DEVELOPMENT.md#releases).

## Test

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
cargo fmt --all --check
```

End-to-end tests generate synthetic IQ in Python (needs [uv](https://docs.astral.sh/uv/)) and run the scanner on it:

```sh
cd tools/synth
SCANNER_BIN=../../target/release/scanner uv run --extra test pytest
```

[docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) covers the internals, the synthetic scenarios and recording captures. [docs/PLAN.md](docs/PLAN.md) is the design and roadmap.

## Prior art

https://github.com/madengr/ham2mon - python glue, using gnuradio. Not
maintained. This is what I was using before, but it's not performant enough to
run on single board computers. (my fork https://github.com/masenf/ham2mon/tree/py3). This project has no intention of recreating the cursed curses interface this app uses... It's 2026, of course we're going to expose the controls via a web interface!
