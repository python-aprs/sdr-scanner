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
