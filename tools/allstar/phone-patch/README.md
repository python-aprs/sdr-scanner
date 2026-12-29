# Phone patch through a cell phone

Asterisk's `chan_mobile` uses a paired phone as a phone line over Bluetooth.
Runs on a Raspberry Pi 4's built-in Bluetooth with a Pixel 2.

- `chan_mobile-sco.patch`: against Asterisk 22.10.1, needed for usable audio.
  - The stock driver assumes 48-byte SCO packets
    ([ASTERISK-29606](https://issues-archive.asterisk.org/ASTERISK-29606)). The
    Pi and phone negotiate 60. The patch uses the size it receives.
  - The stock driver writes each 20 ms of audio in one burst. The Pi's
    controller advertises room for one SCO packet. With bursts the audio had
    gaps, the link died 11 s into a call and the controller hung. The patch
    sends one packet per packet received, and logs underruns at hangup.
- `chan_mobile.conf`, `phone-patch.conf`: configuration, with example numbers.

## Install

1. Pair and trust the phone with `bluetoothctl`.
2. Build the driver against the `asl3-asterisk-dev` headers of the installed
   version (`apt-get download`, `dpkg-deb -x` into `root`), not on a Pi that is
   running a scanner:

   ```sh
   gcc -std=gnu11 -O2 -fPIC -shared -pthread -D_GNU_SOURCE -D_REENTRANT \
     -DAST_MODULE=\"chan_mobile\" -DAST_MODULE_SELF_SYM=__internal_chan_mobile_self \
     -Iroot/usr/include -o chan_mobile.so addons/chan_mobile.c \
     /usr/lib/aarch64-linux-gnu/libbluetooth.so.3
   ```

   An `asl3-asterisk-modules` upgrade puts the stock driver back.
3. Put `"phone-patch"` in `with` in the node's file and run `scanner node
   install` (see [../README.md](../README.md)). Fill in the addresses in
   `chan_mobile.conf` and your speed dials in `custom/extensions/phone-patch.conf`;
   the installer writes those only once. The Node page names each speed dial by
   the comment on its line.
4. On a simplex node (`duplex` 0 or 1), app_rpt keys the transmitter by VOX on
   the caller's audio, for at most `voxtimeout` and then listening for
   `voxrecover`, both in the node's file.
   A pause in the caller's audio also unkeys, and restarts the count.

## If the Bluetooth controller hangs

`hci0: command ... tx timeout` in the kernel log, and `module load
chan_mobile.so` complains about the voice setting. This restarts Bluetooth
without touching Wi-Fi or rebooting:

```sh
cd /sys/bus/serial/drivers/hci_uart_bcm
echo serial0-0 | sudo tee unbind; sleep 2; echo serial0-0 | sudo tee bind
sudo rfkill unblock bluetooth; sudo hciconfig hci0 up
sudo asterisk -rx "module load chan_mobile.so"
```
