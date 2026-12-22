# AllStarLink node next to the scanner

A node transmitting a few metres from the scanner's antenna overloads its
receiver, which then opens false channels across the band. With `--feed`, the
node tells the scanner when it transmits, and sends its own channel's audio:

- While the node transmits (and 0.3 s after), the scanner pauses: recordings
  on other channels end, nothing opens, and the noise floor learns nothing.
- The node's channel is recorded from the node, both what it receives and what
  it sends, one recording per over. They have no SNR.
- While a node is connected, the scanner doesn't record that channel off the
  air. If the node stops, it does again within 3 seconds, and any pause ends.

## Set up

Add `--feed 127.0.0.1:8002` to `scanner serve`. The address has no login, so
keep it on loopback.

On the node (ASL3), install the two scripts:

```sh
sudo install -m 755 scanner-feed.py scanner-key /usr/local/bin/
```

Then in `/etc/asterisk/rpt.conf`, in the node's stanza (frequency in Hz):

```ini
outstreamcmd = /usr/local/bin/scanner-feed.py,144960000
```

and its key state in `[events]`:

```ini
[events](+)
/usr/local/bin/scanner-key t1 = s|t|RPT_TXKEYED
/usr/local/bin/scanner-key t0 = s|f|RPT_TXKEYED
/usr/local/bin/scanner-key r1 = s|t|RPT_RXKEYED
/usr/local/bin/scanner-key r0 = s|f|RPT_RXKEYED
```

Restart Asterisk. The scanner logs `node feed connected`.

The audio choice relies on `duplex = 0` or `1` (a simplex radio): with a
repeater's duplex, app_rpt streams only the transmit side.

## Node number and registration

The node is public AllStarLink node 41759. The scripts here default to it.
Set `NODE` in their environment for another node. It registers over HTTP:
`register => 41759:<password>@register.allstarlink.org` in
`/etc/asterisk/rpt_http_registrations.conf`, with `bindaddr = 0.0.0.0` in
`iax.conf`.

The site's internet is a phone on a carrier NAT (CGNAT), so no port can be
forwarded to it. Registration and links that the node places out (`*3<node>`)
work, but other nodes can't connect in. To allow that, the node needs a tunnel
to a host that has a public address.

## Node page

With `--allstar-node`, the web UI gets a **Node** page: whether the node is
transmitting or receiving and which link the audio comes from, the nodes it
is linked to, and how often it has been on the air (history in
`node.sqlite` in `--out`, kept 90 days). The scanner reads it over the
Asterisk Manager Interface, as a user that can only read events.

In `/etc/asterisk/manager.conf`, turn AMI on (loopback only) and add the
user:

```ini
[general]
enabled = yes
port = 5038
bindaddr = 127.0.0.1

[scanner]
secret = <a long random string>
read = call
write =
```

then `sudo asterisk -rx "manager reload"`. Put the same secret in the
scanner's `--out` folder, `~/out/.env`:

```sh
SCANNER_AMI_SECRET=<the same string>
```

and add `--allstar-node 41759` (the node number) to `scanner serve` (`--ami` and
`--ami-user` default to `127.0.0.1:5038` and `scanner`). For callsigns and
locations of linked nodes, give it the AllStarLink node list with
`--node-names`; it is read again when it changes, so a daily timer can
refresh it:

```sh
curl -fsSL -o ~/out/astdb.txt https://allmondb.allstarlink.org/
```

The page shows "Not connected to the node" while Asterisk is down, and
catches up when it comes back.

## Spoken reports

`node-report network` speaks the host's addresses, whether the internet and
the public page are up, and its uptime. `node-report scanner` speaks the
busiest frequencies of the last 3 hours by talk time with their QSOs, the
calls and packets heard, and how long the scanner has been running. Add
`--text` to print one instead.

The counts come from `scanner stats`, run as the scanner's user by a socket
unit, so Asterisk needs no access to the recordings. Set the paths, the node's
frequency and the config in `scanner-stats@.service`, then:

```sh
sudo apt install --no-install-recommends libttspico-utils sox
sudo install -m 755 node-report /usr/local/bin/
sudo install -m 644 scanner-stats.socket scanner-stats@.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now scanner-stats.socket
```

and in the node's `[functions]`:

```ini
81 = cmd,/usr/local/bin/node-report network
82 = cmd,/usr/local/bin/node-report scanner
83 = cmd,/usr/local/bin/node-report phone
```

`node-report phone` is for a site whose internet is an Android phone tethered
by USB to an OpenWrt router. It speaks the phone's battery, charging state,
temperature (Celsius), LTE signal and uptime. `phone-status` gets them with adb
on the router, over ssh, so it needs:

- `adb` on the router (`opkg install adb`), and USB debugging on the phone.
- `Host router` in the ssh config of the user in `phone-status@.service`.
- The phone's approval ("Always allow from this computer"). On a big-endian
  router (MIPS, such as ath79), adb 5.0.2 writes `/root/.android/adbkey.pub`
  byte-swapped, and the approval is then lost at every reconnect. The file must
  start with `QAAAA`; if it starts with `AAAAQ`, swap the bytes of each 32-bit
  word of the decoded key, and approve again.

```sh
sudo install -m 755 phone-status /usr/local/bin/
sudo install -m 644 phone-status.socket phone-status@.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now phone-status.socket
```

### Keeping the phone up

Set the phone to boot whenever it has power: in its bootloader (Power +
Volume Down), from a computer, `fastboot oem off-mode-charge 0`. It works on a
Pixel 2 with a locked bootloader. After a power failure the router's USB power
returning then boots the phone.

`phone-watch`, every 30 minutes from `phone-watch.timer`, logs one line such as
`phone battery=97 status=charging temp_c=24.5 lte_dbm=-84 uptime_s=600` to
the journal (in Grafana with LogsQL: `unit:phone-watch.service | unpack_logfmt`).
If the router answers but the phone doesn't, twice a minute apart, it switches
the power of the phone's USB port off for 5 seconds, at most once every 3 hours,
which boots it.
That needs `hubpower` on the router:

```sh
zig cc -target mips-linux-musl -mcpu=mips32r2+soft_float -Os -static -s -o hubpower hubpower.c
ssh router 'cat > /usr/bin/hubpower && chmod 755 /usr/bin/hubpower' < hubpower
sudo install -m 755 phone-watch /usr/local/bin/
sudo install -m 644 phone-watch.service phone-watch.timer /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now phone-watch.timer
```

The GL-AR750's own hub switches its ports together and doesn't cut their power,
and neither does rebooting the router: the phone keeps its power and so can't
boot. So the phone hangs off a hub that does switch port power (a VIA VL817,
2109:2817; uhubctl lists others) plugged into the router. Set `PHONE_HUB` to the
sysfs name of the hub chip the phone is on and `PHONE_PORT` to its port, as
`lsusb -t` or `/sys/bus/usb/devices` on the router show (here `1-1.2.3`, port 3).
To check that a hub really cuts the power, watch
`/sys/class/power_supply/usb/present` on the phone during a `hubpower ... cycle`.

Don't use Piper (`asl3-tts`) for speech on a Pi 4 that is also scanning: one
report took 36 s of CPU and the scanner dropped samples.

## Winlink packet mode

`*84` puts Dire Wolf and a Winlink RMS gateway on the node, and `*85` takes
them off. See [winlink/README.md](winlink/README.md).

## Commands and one-time codes

`node-commands.toml` lists what people can have the node do. With `scanner
serve --node-commands`, those given a command get a button for it on the Node
page. Over the air, commands that link nodes, turn packet mode on or make phone
calls can require a one-time code, which people set up on their Account page.
See [otp/README.md](otp/README.md).

## Voice assistant

`*86` puts an assistant on the node that answers spoken questions about the
scanner and the node, and `*87` takes it off. See
[voice-agent/README.md](voice-agent/README.md).
