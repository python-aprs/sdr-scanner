# One-time codes for DTMF commands

DTMF is easy to overhear, and the scanner decodes and publishes the tones it
records, so a fixed code wouldn't stay secret. Here the commands that need
protecting take a one-time code, from an authenticator app or a printed list:

| Keys | Does |
|---|---|
| `*88 <code> 84` | packet mode on |
| `*88 <code> 3 <node>` | link to a node (`2 <node>` to only listen) |
| `*88 <code> 7 <n>` | phone patch, speed dial `n` (needs `[phone-patch]` in the dialplan; without it, comment out `7X` in `radio-otp.conf`) |

`*3`, `*2`, `*4`, `*5` and `*84` stop working without one. Status reports, ID,
extensions (`*6`), and everything that turns something off (`*1`, `*0`, `*85`)
stay open.

- A code works once, and runs only the command keyed with it. Codes older than
  the last one used stop working too.
- After 5 wrong codes, no code works for 5 minutes. That doubles each time, up
  to an hour, until a right code.
- App codes need the clock. After a power cut the Pi has none until it reaches
  a time server; until then only backup codes work, and the node says so.
- The rule is the same for the radio, linked nodes and phone apps (OpLine,
  iaxRpt): app_rpt gives those apps the linked nodes' command table.
- Someone who records a code while jamming the node can use it, with any
  command, for up to a minute. Nothing keyed in tones can prevent that.

app_rpt 3.10 has TOTP of its own (`auth_users`). It isn't used because a login
opens the commands to everyone on the channel for at least 30 seconds, it
forgets used codes when Asterisk restarts (as packet mode does), and it has
no answer to a wrong clock.

## How it works

`*88` starts app_rpt's autopatch, which hands the digits to the dialplan
(`extensions.conf`). That runs `radio-otp check`, which checks the code, saves
its use to disk, starts the command from `/etc/radio-otp.conf` and prints a
word for the dialplan to say. If anything fails, nothing runs. For the phone
patch, the same call goes on to `[phone-patch]`, extension = speed dial.

`radio-otp lock` points the node's function tables at `[functions-locked]`
(`rpt.conf`), and `unlock` points them back.

## Install

```sh
sudo install -m 755 radio-otp /usr/local/bin/
sudo install -m 644 radio-otp.conf /etc/
sudo install -m 644 radio-otp.tmpfiles /etc/tmpfiles.d/radio-otp.conf
sudo systemd-tmpfiles --create radio-otp.conf
sudo install -d /etc/asterisk/custom/extensions /usr/local/share/radio-otp
sudo install -m 644 extensions.conf /etc/asterisk/custom/extensions/radio-otp.conf
sudo install -m 644 rpt.conf /etc/asterisk/custom/rpt/radio-otp.conf
sudo apt install --no-install-recommends qrencode libttspico-utils sox
sudo ./make-prompts
```

In `/etc/asterisk`:

- `modules.conf`: `load = func_shell.so`
- end of `custom/extensions.conf`: `#tryinclude "custom/extensions/*.conf"`
- end of the node's stanza in `rpt.conf`: `#tryinclude "custom/radio-otp-lock.conf"`

Load them without a restart:

```sh
sudo asterisk -rx "module load func_shell.so"
sudo asterisk -rx "dialplan reload"
sudo asterisk -rx "module reload app_rpt.so"
```

Then `sudo radio-otp setup` shows a QR code for the app, asks for a code to
check it, prints 20 backup codes and locks the commands. Run it in your own
terminal, since it shows the secret. `status` says how many backup
codes are left.

## More people

```sh
sudo radio-otp add sam       # QR code and backup codes for sam
sudo radio-otp remove sam
sudo radio-otp backup sam    # a new backup list
```

Everyone keys the same thing, `*88 <code> <command>`; the code tells whose it
is. All users can run all the commands, and wrong codes lock everyone out.
`journalctl -t radio-otp` shows who ran what. The first user, from `setup`, is
`masen` (`FIRST_USER`).

Commands started from a shell (`packet-mode`, `rpt cmd`) don't need a code.

Tests: `uvx pytest tests`.
