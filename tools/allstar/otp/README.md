# One-time codes for DTMF commands

DTMF is easy to overhear, and the scanner decodes and publishes the tones it
records, so a fixed code wouldn't stay secret. Here the commands that need
protecting take a one-time code, from an authenticator app or a printed list:

| Keys | Does |
|---|---|
| `*88 <code> 84` | packet mode on |
| `*88 <code> 3 <node>` | link to a node (`2 <node>` to only listen) |
| `*88 <code> 7 <n>` | phone patch, speed dial `n` (needs `[phone-patch]` in the dialplan; without it, take `phone-patch` out of `node-commands.toml`) |

`*3`, `*2`, `*4`, `*5` and `*84` stop working without one. Status reports, ID,
extensions (`*6`), and everything that turns something off (`*1`, `*0`, `*85`)
stay open.

The scanner keeps the codes with its accounts. People set up their own on the
web UI's Account page, and may give the commands they have the permission for
(`node.run.link` and so on, on the Admin page). Setting up codes is a
permission too, `node.codes`.

- A code works once, and runs only the command keyed with it. Codes older than
  the last one used stop working too.
- After 5 wrong codes, no code works for 5 minutes. That doubles each time, up
  to an hour, until a right code.
- Nobody keys who they are, so a guess can hit anyone's code. With 10 people
  the odds are about 1 in 17,000 per guess, and they grow with every person,
  so give `node.codes` to people you know, not to everyone who signs up.
- App codes need the clock. After a power cut the Pi has none until it reaches
  a time server; until then only backup codes work, and the node says so.
- The rule is the same for the radio, linked nodes and phone apps (OpLine,
  iaxRpt): app_rpt gives those apps the linked nodes' command table.
- Someone who records a code while jamming the node can use it, with any
  command its owner may give, for up to a minute. Nothing keyed in tones can
  prevent that.

app_rpt 3.10 has TOTP of its own (`auth_users`). It isn't used because a login
opens the commands to everyone on the channel for at least 30 seconds, it
forgets used codes when Asterisk restarts (as packet mode does), and it has
no answer to a wrong clock.

## How it works

`*88` starts app_rpt's autopatch, which hands the digits to the dialplan
(`extensions.conf`). That runs `radio-otp check`, which passes them to
`scanner node-code` over a socket. The scanner checks the code, saves its use
to disk, starts the command from `/etc/scanner-node-commands.toml` and answers
with a word for the dialplan to say. If anything fails, nothing runs. For the
phone patch, the same call goes on to `[phone-patch]`, extension = speed dial.

`scanner node-code` is a process of its own, started by systemd for each
check, so codes work while `scanner serve` is stopped.

`radio-otp lock` points the node's function tables at `[functions-locked]`
(`rpt.conf`), and `unlock` points them back.

## Install

Set the paths in `scanner-node-code@.service` and the node number in
`node-commands.toml`. Then, in `tools/allstar`:

```sh
sudo install -m 644 node-commands.toml /etc/scanner-node-commands.toml
sudo install -m 644 scanner-node-code.socket scanner-node-code@.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now scanner-node-code.socket
cd otp
sudo install -m 755 radio-otp /usr/local/bin/
sudo install -d /etc/asterisk/custom/extensions /usr/local/share/radio-otp
sudo install -m 644 extensions.conf /etc/asterisk/custom/extensions/radio-otp.conf
sudo install -m 644 rpt.conf /etc/asterisk/custom/rpt/radio-otp.conf
sudo apt install --no-install-recommends libttspico-utils sox
sudo ./make-prompts
```

The scanner's user runs the commands as `asterisk`. Unless it may use sudo for
everything, allow that with `sudo visudo -f /etc/sudoers.d/scanner-node`:

```
scanner ALL=(asterisk) NOPASSWD: ALL
```

Add `--node-commands /etc/scanner-node-commands.toml` to `scanner serve` and
restart it. In `/etc/asterisk`:

- `modules.conf`: `load = func_shell.so`
- end of `custom/extensions.conf`: `#tryinclude "custom/extensions/*.conf"`
- end of the node's stanza in `rpt.conf`: `#tryinclude "custom/radio-otp-lock.conf"`

Load them without a restart:

```sh
sudo asterisk -rx "module load func_shell.so"
sudo asterisk -rx "dialplan reload"
sudo asterisk -rx "module reload app_rpt.so"
```

Set up your codes on the Account page, try one (`*88 <code> 3 <node>`), and
then `sudo radio-otp lock` takes the commands away from everyone without one.

### From radio-otp's own codes

Before the scanner kept them, `radio-otp` had codes of its own, in
`/var/lib/radio-otp/state.json`. To keep them working, for accounts of the same
name:

```sh
sudo cat /var/lib/radio-otp/state.json | scanner admin --db ~/out/auth.sqlite codes import -
sudo rm -r /var/lib/radio-otp /etc/radio-otp.conf /etc/tmpfiles.d/radio-otp.conf
```

## Looking after it

```sh
scanner admin --db ~/out/auth.sqlite codes list          # and backup codes left
scanner admin --db ~/out/auth.sqlite codes remove sam
scanner admin --db ~/out/auth.sqlite audit               # who ran what
```

Tests: `uvx pytest tests`, and `cargo test -p scanner-web` for the codes.
