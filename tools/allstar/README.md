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

## Set up a node

Each node is described by one file, such as [nodes/41759.toml](nodes/41759.toml):
its number, its radio, how to watch it, what people can have it do, and its
settings in Asterisk's files. The commands most nodes share are in
[commands.toml](commands.toml), and what every machine with a node gets is in
[install.toml](install.toml). So a node can be set up again, or another one like
it, from this repository:

1. Install ASL3 (AllStarLink 3) and the scanner. The files here expect the
   user `scanner` and the repository in `~/sdr-scanner`; change the units if
   yours differ.
2. Copy `nodes/41759.toml` to a file named after your node and change it. `with`
   says which optional parts it has: `winlink`, `phone-patch`, `phone-uplink`,
   `tunnel` and `uplink-fallback`.
3. Put the passwords in `/etc/scanner/secrets` (root, mode 600). They never go
   in the repository:

   ```sh
   SCANNER_AMI_SECRET=<a long random string>
   NODE_41759_PASSWORD=<the node's password at allstarlink.org>
   ```

4. See what would change, then do it:

   ```sh
   sudo target/release/scanner node install tools/allstar/nodes/41759.toml
   sudo target/release/scanner node install tools/allstar/nodes/41759.toml --apply
   ```

   It changes single settings in the files ASL3 ships and leaves the rest of
   them alone. What it replaces is kept in `/var/backups/scanner-node`. Files
   with your own addresses or phone numbers in them are only written the first
   time. It restarts nothing, and says what is left to do.
5. Say what the node says when it refuses a code: `sudo otp/make-prompts`.
6. Give `scanner serve` the options `--node /etc/scanner/nodes` and `--feed
   127.0.0.1:8002`, and put the same `SCANNER_AMI_SECRET` in `.env` in its
   `--out` folder. On a machine with no radio for the scanner, also give it
   `--source none --config config/node-only.toml`, after putting the node's
   frequency in that file.

After changing a node's file or updating the repository, run step 4 again.
Without `--apply` it also shows whether anything on the machine has been
changed by hand. Name all of a machine's nodes in one go.

What `scanner node render` writes (the functions that can be keyed, the
dialplan for one-time codes and the assistant's node) is part of it. The files
in `/etc/scanner` are read by `scanner serve`, and by `scanner node request`,
which answers the nodes' Asterisk through `scanner-node.socket` even while
`scanner serve` is stopped.

Not covered: pairing the phone and building its driver
([phone-patch](phone-patch/README.md)), the Winlink program
([winlink](winlink/README.md)) and the tunnel's keys
([network](network/README.md)).

### The transmit guard

`node-guard` stops Asterisk when a node keys more than 8 times in a minute (60
in packet mode) or transmits for more than 50 seconds of it (57 in the VARA
and Modem73 modes). Asterisk doesn't
start without it.

### Who may connect

Other nodes can connect in only if they are on a list, kept in Asterisk's
database, with the address they come from (or `any`):

```sh
sudo asterisk -rx "database put allowlist/41759 <node> <ip|any>"
sudo asterisk -rx "database show allowlist"
```

Phone apps (OpLine, iaxRpt) log in with a user made by `sudo opline-user
<name>`. AllStarLink's web and phone guests are turned away. The node registers
over HTTP. Behind a carrier's NAT it can link out, but others can't connect in
without a [tunnel](network/README.md).

### The audio feed

`scanner-feed.py` and `scanner-key` are the node's end of `--feed`. The address
has no login, so keep it on loopback. The audio choice relies on `duplex = 0`
or `1` (a simplex radio): with a repeater's duplex, app_rpt streams only the
transmit side.

### From the separate files

Before node files, a scanner had one node, set up with `--allstar-node`,
`--ami`, `--ami-user`, `--node-names` and `--node-commands`, and two sockets.
Take those options out of the scanner's unit and add `--node`. The history in
`node.sqlite` moves to `node-<number>.sqlite` by itself. Once the installer has
run and `node-ctl lock` has taken over from `radio-otp lock`, remove what they
replace:

```sh
sudo systemctl disable --now scanner-node-code.socket scanner-stats.socket
sudo rm /etc/systemd/system/scanner-{node-code,stats}{.socket,@.service} \
  /etc/scanner-node-commands.toml /usr/local/bin/{radio-otp,parrot-arm} \
  /etc/asterisk/custom/radio-otp-lock.conf \
  /etc/asterisk/custom/{rpt,extensions}/radio-otp.conf \
  /etc/asterisk/custom/rpt/test-node.conf \
  /etc/systemd/system/asterisk.service.d/txguard.conf \
  /etc/systemd/system/asl-txguard.service
```

and the line with `radio-otp-lock.conf` in `rpt.conf`. Moving the voice
assistant is in [assistant.md](assistant.md).

## Node page

With `[ami]` in a node's file, the web UI's **Node** page shows whether the
node is transmitting or receiving and which link the audio comes from, the
nodes it is linked to, and how often it has been on the air (history in
`node-<number>.sqlite` in `--out`, kept 90 days). The scanner reads it over the
Asterisk Manager Interface, as a user that can only read events.

For callsigns and locations of linked nodes, `names` in `[ami]` is the
AllStarLink node list; it is read again when it changes, so a daily timer can
refresh it:

```sh
curl -fsSL -o ~/out/astdb.txt https://allmondb.allstarlink.org/
```

The page shows "Not connected to the node" while Asterisk is down, and
catches up when it comes back.

## Spoken reports

`node-report <node> network` speaks the host's addresses, whether the internet
and the public page are up, and its uptime. `node-report <node> scanner` speaks
the busiest frequencies of the last 3 hours by talk time with their QSOs, the
calls and packets heard, and how long the scanner has been running. Add
`--text` to print one instead. They are commands in `commands.toml`, and the
counts come through `scanner-node.socket`, so Asterisk needs no access to the
recordings.

`node-report <node> phone` is for a site whose internet is an Android phone tethered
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

Command 81 puts Dire Wolf and a Winlink RMS gateway on the node, and `*80` takes
them off. Commands 82 and 83 do it for stations with VARA FM and Modem73. See [winlink/README.md](winlink/README.md).

## Commands and one-time codes

`commands.toml` lists what people can have the nodes do. Those given a command
get a button for it on the Node page. Over the air, commands that link nodes,
turn packet mode on or make phone calls can require a one-time code, which
people set up on their Account page. See [otp/README.md](otp/README.md).

## Voice assistant

`*91` puts an assistant on the node that answers spoken questions about the
scanner and the node, and `*90` takes it off. See
[assistant.md](assistant.md).
