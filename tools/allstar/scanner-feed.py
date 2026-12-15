#!/usr/bin/env python3
"""Send an AllStarLink node's audio and key state to `scanner serve --feed`.

app_rpt starts this as the node's `outstreamcmd` and writes the node's audio
(8 kHz signed 16-bit mono) to its stdin: what it receives while a signal is
in, else what it transmits. `scanner-key` sends the key state here over UDP,
from the node's [events]. The wire format is in
crates/cli/src/serve/feed.rs.

It also copies the raw audio, as it comes, to UDP 127.0.0.1:34002 (set
WINLINK_FEED to change it, or to "" to stop): winlink-modem's --rx-feed, so
the packet gateway hears whole frames rather than what crosses a link, whose
end is cut off when the squelch closes. Nothing listening there costs nothing.

Usage: scanner-feed.py <frequency in Hz> [scanner host:port] [key UDP port]
"""

import collections
import os
import select
import socket
import struct
import sys
import time

RECEIVING, TRANSMITTING = 1, 2
EVENTS = {b"r1": (RECEIVING, True), b"r0": (RECEIVING, False),
          b"t1": (TRANSMITTING, True), b"t0": (TRANSMITTING, False)}
KEEPALIVE = 1.0
RETRY = 2.0
MAX_KEYED = 600.0  # s; a lost unkey can't leave the scanner paused for good
CHUNK = 1600  # bytes: 100 ms


def main():
    freq = int(sys.argv[1])
    host, port = (sys.argv[2] if len(sys.argv) > 2 else "127.0.0.1:8002").rsplit(":", 1)
    key_port = int(sys.argv[3]) if len(sys.argv) > 3 else 8003
    keys = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    keys.bind(("127.0.0.1", key_port))
    tee_to = os.environ.get("WINLINK_FEED", "127.0.0.1:34002")
    tee = None
    if tee_to:
        tee_host, tee_port = tee_to.rsplit(":", 1)
        tee_addr = (tee_host, int(tee_port))
        tee = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    conn, next_try, last_sent, flags = None, 0.0, 0.0, 0
    # The key state arrives a little after the audio it belongs to.
    recent = collections.deque(maxlen=5)
    odd = b""
    changed = 0.0

    def send(audio=b""):
        nonlocal conn, last_sent
        if conn is None:
            return
        try:
            conn.sendall(struct.pack("<BBH", flags, 0, len(audio) // 2) + audio)
            last_sent = time.monotonic()
        except OSError:
            conn.close()
            conn = None

    while True:
        now = time.monotonic()
        if conn is None and now >= next_try:
            next_try = now + RETRY
            try:
                conn = socket.create_connection((host, int(port)), timeout=1)
                conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                conn.sendall(b"SCANFEED1 %d\n" % freq)
                send()
            except OSError:
                conn = None
        ready, _, _ = select.select([keys, 0], [], [], 0.5)
        if keys in ready:
            bit, on = EVENTS.get(keys.recv(16).strip(), (0, False))
            was = flags
            flags = flags | bit if on else flags & ~bit
            if flags != was:
                changed = time.monotonic()
                send(b"".join(recent) if flags and not was else b"")
                recent.clear()
        if 0 in ready:
            data = os.read(0, CHUNK)
            if not data:
                return
            data = odd + data
            cut = len(data) & ~1
            data, odd = data[:cut], data[cut:]
            if tee is not None and data:
                try:
                    tee.sendto(data, tee_addr)
                except OSError:
                    pass
            if flags:
                send(data)
            else:
                recent.append(data)
        if flags and time.monotonic() - changed > MAX_KEYED:
            flags = 0
            send()
        if time.monotonic() - last_sent >= KEEPALIVE:
            send()


if __name__ == "__main__":
    main()
