# Winlink RMS gateway on the AllStar node

Packet mode puts Dire Wolf on the node's radio and runs a Winlink RMS
gateway behind it. `*84` turns it on and `*85` turns it off. It also turns
itself off after 30 minutes with no connections.

```
radio ── node 41759 ══ link ══ node 1998 (chan_usrp) ── UDP ── winlink-modem ── Dire Wolf
                                                                                  │ KISS
                                                            Winlink CMS ── TCP ── winlink-gw
```

- **winlink-modem** (`modem.py`) joins Dire Wolf to the node over chan_usrp.
  It feeds Dire Wolf's stdin what the node hears, upsampled from 8 to
  24 kHz. Dire Wolf transmits into an ALSA `file` device that writes to a
  FIFO. The modem reads that FIFO and sends the audio to the node in real
  time, and chan_usrp keys the link while audio arrives. Dire Wolf can't tell
  how long its transmissions take, so it runs with `FULLDUP ON`. The modem
  does the carrier sense instead: it waits until the node has heard nothing
  for 0.2 s plus a random slot.
- **winlink-gw** (`gateway.py`) answers AX.25 connections to the gateway
  callsign. It logs each caller in to the CMS with Secure Gateway Login
  (`cms.py`, after the Linux RMS Gateway) and passes bytes both ways. The
  AX.25 connected mode is `ax253.link` over `kiss3`. That's new in ax253 0.3.0.

## Install (scanner3)

```sh
sudo apt install direwolf python3-numpy python3-venv
sudo useradd --system --home-dir /opt/winlink-gw --shell /usr/sbin/nologin winlink
sudo python3 -m venv --system-site-packages /opt/winlink-gw/venv
sudo /opt/winlink-gw/venv/bin/pip install .

sudo install -d -m 750 -g winlink /etc/winlink-gw
sudo install -m 644 deploy/direwolf.conf /etc/winlink-gw/
sudo install -m 640 -g winlink deploy/env.example /etc/winlink-gw/env   # then set the password
sudo install -m 644 deploy/winlink-modem.service deploy/winlink-gw.service \
    deploy/winlink-gw.target /etc/systemd/system/
sudo install -m 755 deploy/packet-mode /usr/local/bin/
sudo install -m 440 deploy/sudoers /etc/sudoers.d/winlink-gw
sudo install -m 644 deploy/winlink.conf /etc/asterisk/custom/rpt/
sudo systemctl daemon-reload
```

In `/etc/asterisk/modules.conf`, change `noload = chan_usrp.so` to
`load = chan_usrp.so`, then restart Asterisk. `rpt localnodes` should list
1998 and 41759.

`/etc/winlink-gw/env` holds the gateway callsign, the grid square, and the
gateway callsign's Winlink password (`WINLINK_GW_PASSWORD`).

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
  sent on to the CMS later. `winlink-po --store ... [--waiting]` lists it.

`--post-office fallback` (the default) does this only when every CMS is
unreachable; a CMS that refuses the login still gets the "Sorry" and a hang
up. `--post-office always` answers every connection locally (no password
needed), and `off` turns it off. The B2F side (`postoffice.py`, `lzhuf.py`)
follows wl2k-go, and the tests run wl2k-go's own client against it.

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
  Wolf logs the level of each frame it hears, and 50 is about right.
- **TXDELAY** in `direwolf.conf` has to cover app_rpt keying the radio.
- **`txoffdelay`** in usbradio.conf makes the node deaf for that many 20 ms
  frames after it transmits. At 60 that's 1.2 s, long enough to miss a
  quick reply, so packet mode uses `PACKET_TXOFFDELAY` (15).
- **The TX guard** has to allow many short keyups a minute while packet mode
  is on.

## Tests

```sh
uv run --extra test pytest            # test_e2e skips without direwolf, the wl2k-go tests without Go
WINLINK_E2E_LOSS=0.002 uv run --extra test pytest -s tests/test_e2e.py
```

`test_e2e` uses no radio. It runs two winlink-modems, each with its own Dire
Wolf, across a simulated channel that adds noise and drops 20 ms packets. A
Dire Wolf station connects over AGW and logs in to a stand-in CMS. It sends
2.5 kB, and the CMS echoes it back.
