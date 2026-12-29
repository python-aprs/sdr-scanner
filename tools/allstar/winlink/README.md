# Winlink RMS gateway on the AllStar node

Packet mode puts a modem on the node's radio and runs a Winlink RMS gateway
behind it. One runs at a time:

| Command | Mode | Modem | Stations use |
|---|---|---|---|
| 84 | `packet` | Dire Wolf | 1200 baud AX.25 packet |
| 91 | `vara` | [xara](https://github.com/Tom-Neverwinter/xara-streisand) | VARA FM, narrow |
| 92 | `modem73` | [Modem73](https://github.com/RFnexus/modem73) | Modem73, with AX.25 over its KISS port |

`*85` turns any of them off, and so do 30 minutes with no connections.

```
radio ── node 41759 ══ link ══ node 1998 (chan_usrp) ── UDP ── winlink-modem ── Dire Wolf, xara or Modem73
                                                                                  │ KISS or VARA's TCP interface
                                                           Winlink CMS ── TCP ── rms-gateway
```

- **winlink-modem** (`modem.py`) joins Dire Wolf to the node over chan_usrp.
  It feeds Dire Wolf's stdin what the node hears, upsampled from 8 to
  24 kHz. Dire Wolf transmits into an ALSA `file` device that writes to a
  FIFO. The modem reads that FIFO and sends the audio to the node in real
  time, and chan_usrp keys the link while audio arrives. Dire Wolf can't tell
  how long its transmissions take, so it runs with `FULLDUP ON`. The modem
  does the carrier sense instead: it waits until the node has heard nothing
  for 0.2 s plus a random slot.
- For the other two it runs the modem with 48 kHz audio over TCP instead
  (`tcpmodem.py`), so no sound card or ALSA loopback is needed. These modems
  do their own carrier sense.
- **rms-gateway** is [rms3](https://github.com/python-aprs/rms3). It answers
  connections to the gateway callsign, logs each caller in to the CMS with
  Secure Gateway Login and passes bytes both ways. AX.25 connected mode is
  `ax253.link` over `kiss3`; VARA modems do their own.

## Install (scanner3)

```sh
sudo apt install direwolf python3-numpy python3-venv
sudo useradd --system --home-dir /opt/winlink-gw --shell /usr/sbin/nologin winlink
sudo python3 -m venv --system-site-packages /opt/winlink-gw/venv
sudo /opt/winlink-gw/venv/bin/pip install .

sudo install -d -m 750 -g winlink /etc/winlink-gw
```

Then put `"winlink"` in `with` in the node's file and run `scanner node install`
(see [../README.md](../README.md)), which installs what is in `deploy/`.
Restart Asterisk; `rpt localnodes` should list 1998 and 41759.

`/etc/winlink-gw/env` holds the gateway callsign, the grid square, and the
gateway callsign's Winlink password (`WINLINK_GW_PASSWORD`).

## The other modems

Both go in `/opt/winlink-gw/bin`, and `packet-mode on vara` or `modem73` says
so and changes nothing while its modem isn't there. What each runs with is in
`/etc/winlink-gw/vara.env` and `modem73.env`. Build them on a machine that
isn't receiving: a build on the scanner's Pi makes it drop samples.

xara is an independent, open implementation of VARA's protocol. Ours needs a
patch that adds `--audio tcp`:

```sh
sudo apt install cargo libasound2-dev pkg-config
git clone https://github.com/Tom-Neverwinter/xara-streisand && cd xara-streisand
git checkout b0b8a65e8528226b647735f3b453c16ce17c2c17    # 0.2.0
git apply .../tools/allstar/winlink/deploy/xara-tcp-audio.patch
cargo build --release --bin xara --no-default-features --features alsa
sudo install -D target/release/xara /opt/winlink-gw/bin/xara
```

It works at VARA's higher speeds without a licence key, which VARA itself
asks for. `--unregistered` in `vara.env` keeps it to the free speeds.

Modem73 needs only a compiler and ncurses:

```sh
sudo apt install build-essential libncurses-dev pkg-config
git clone https://github.com/RFnexus/modem73 && cd modem73
git checkout af5babb4cf69cf45c7a198d527e1fa4e3c5530c3    # 2.5.0
make && sudo install -D modem73 /opt/winlink-gw/bin/modem73
```

How a station connects:

- **VARA:** Winlink Express's or Pat's VARA FM session, VARA FM set to
  narrow, calling the gateway's callsign. Wide doesn't fit the node's 8 kHz
  audio.
- **Modem73:** any program that does AX.25 connected mode over KISS TCP, such
  as Pat with the Linux AX.25 tools, pointed at Modem73's KISS port (8001),
  with packets of at most 238 bytes (PACLEN) and a retry time (FRACK) of 15 s
  or more. The gateway sends QAM16 1/2 and hears every Modem73 mode.

On the simulated radio of the tests, a session that sends data both ways
moves about 2700 to 3600 bit/s with VARA and 600 with Modem73. Packets of
1006 bytes make Modem73 three times as fast (`--paclen 1006` in
`modem73.env`), but many AX.25 programs can't take more than 256.

VARA FM narrow uses audio up to 3140 Hz, so that mode also sets `rxlpf` and
`txlpf` to chan_usbradio's widest filters.

## Post office mode

When no CMS can be reached (the site's only uplink is a phone), the gateway
answers B2F itself instead of hanging up, like RMS Relay's post office:

- Every message a station sends is accepted and kept in
  `/var/lib/winlink-gw/postoffice.sqlite`.
- Mail for a callsign (`W7DG`, `W7DG@winlink.org`) is handed over when that
  station connects to the gateway, as itself or by asking for the account
  with `;FW` (Winlink Express and Pat do this for extra accounts).
- Mail for anything else (email addresses, stations that never connect
  here) stays on the Pi and expires after `--keep-days` (30). It is not
  sent on to the CMS later. `rms-gateway --list [--waiting] --store
  /var/lib/winlink-gw/postoffice.sqlite` lists it.

`--post-office fallback` (the default) does this only when every CMS is
unreachable; a CMS that refuses the login still gets the "Sorry" and a hang
up. `--post-office always` answers every connection locally (no password
needed), and `off` turns it off.

## Tones

The node normally wants a CTCSS tone (114.8 Hz) to receive and sends it when
it transmits. In packet mode it hears everything (carrier squelch, since
Winlink clients rarely send a tone) and transmits with 167.9 Hz instead, so
people who use the node can set their tone squelch to 114.8 and not hear the
packet bursts. Set the normal tones in the node's stanza of
`/etc/asterisk/usbradio.conf`:

```ini
ctcssfrom = dsp               ; decode CTCSS from the receive audio
rxctcssfreqs = 114.8
txctcssfreqs = 114.8          ; one per rxctcssfreqs entry
txctcssdefault = 114.8
txctcssadj = 200              ; tone level (tune setting); 0 sends no tone
```

chan_usbradio can't change a running channel's transmit tone, so
`packet-mode` writes `rxctcssoverride`, `txctcssdefault`, `txctcssfreqs` and
`txoffdelay` into that stanza and restarts Asterisk, both on the way in and on
the way out (a few seconds off the air each time). The normal values are kept
in `/var/lib/packet-mode/usbradio-normal` until packet mode ends. The tones
and the stanza come from `PACKET_TONE` and `NODE` (or `RADIO_DEVICE`) in the
environment of `packet-mode`.

## IDs and announcements

Once a mode is on, the node says "Packet gateway active" (or VARA, Modem 73)
and its ID, and is then quiet: `packet-mode` sets `idtime = 0` and
`telemdefault = 0` in the node's stanza in `/etc/asterisk/rpt.conf`, in the
same way as the tones. What somebody asks for, such as a report or `*711` for
the ID, is still heard. People who talk on the node in these modes have to
identify it themselves.

The gateway identifies its own transmissions:

- **Packet, Modem73:** every frame has its callsign.
- **VARA:** only the greeting at the start of a session has it, and VARA FM has
  no ID of its own. So `packet-mode` gives winlink-modem `--cw-id`, which sends
  the callsign in Morse (3 s) 20 s after a session, and every 9 minutes in a
  longer one. There it costs the session a repeat or two.

If the machine goes down in one of these modes, the next start of Asterisk
puts the normal settings back first (`packet-mode restore`, in
`asterisk.service.d/packet-mode.conf`).

## Receive audio

Audio that crosses the 41759 to 1998 link is cut off when 41759's squelch
closes, which loses the end of each frame (its FCS). So the modem takes
receive audio from the node's outstream instead: `scanner-feed.py` copies it
to UDP 127.0.0.1:34002, and `winlink-modem --rx-feed 127.0.0.1:34002` reads
it, dropping it while we transmit and for `--echo` seconds after. The link
still carries the transmit side. Turning the jitter buffer off on the `[radio]`
IAX user (`jitterbuffer = no`) helps but isn't enough by itself.

## Tuning on the air

- **Audio levels:** use `--rx-gain` and `--tx-gain` on winlink-modem. Dire
  Wolf logs the level of each frame it hears, and 50 is about right. All
  three modes send at `--tx-gain 0.25`. chan_usbradio starts to clip above a
  peak of about 8000, and Dire Wolf and Modem73 put out up to 32767: at full
  level a station heard 1200 baud packets but decoded none, and at 0.25 all
  of them. Modem73 lost most of its frames there at 0.4 and none at 0.25.
- **TXDELAY** in `direwolf.conf` has to cover app_rpt keying the radio.
- **`txoffdelay`** in usbradio.conf makes the node deaf for that many 20 ms
  frames after it transmits. At 60 that's 1.2 s, long enough to miss a
  quick reply, so packet mode uses `PACKET_TXOFFDELAY` (15).
- **The transmit guard** (`node-guard`) allows 60 keyups a minute in these
  modes, and 57 s of transmitting in the VARA and Modem73 ones.
- **VARA and Modem73** have each answered one station on the air. If
  stations hear the gateway badly, try `--tx-gain` in the mode's `.env`
  first; if the gateway misses the start of their bursts, `txoffdelay`.

## Tests

```sh
uv run --extra test pytest            # test_e2e skips without direwolf
WINLINK_E2E_LOSS=0.002 uv run --extra test pytest -s tests/test_e2e.py
```

`test_e2e` uses no radio. It runs two winlink-modems, each with its own Dire
Wolf, across a simulated channel that adds noise and drops 20 ms packets. A
Dire Wolf station connects over AGW and logs in to a stand-in CMS. It sends
2.5 kB, and the CMS echoes it back.

`test_modems` does the same with the real xara and Modem73, given where they
are, and with the settings in `deploy/`:

```sh
WINLINK_XARA=.../xara WINLINK_MODEM73=.../modem73 uv run --extra test pytest -s tests/test_modems.py
```
