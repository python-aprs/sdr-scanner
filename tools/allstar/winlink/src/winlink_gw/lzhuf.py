"""LZHUF compression as B2F uses it (FBB "B2" compressed forwarding).

The format is Okumura's LZHUF (LZSS with a 2 kB window and adaptive
Huffman coding), preceded by a CRC-16 (XMODEM CCITT, over everything after
it) and the uncompressed length, both little-endian. Ported from wl2k-go's
lzhuf package, which follows the C original that Winlink clients use, and
matches its output byte for byte:

    Copyright (c) 2014-2017 Martin Hebnes Pedersen (LA5NTA), MIT license.

Messages over packet are a few kB, so plain Python is fast enough.
"""

from __future__ import annotations

import struct

N = 2048  # ring buffer size
F = 60  # lookahead size
THRESHOLD = 2
NIL = N
N_CHAR = 256 - THRESHOLD + F
T = N_CHAR * 2 - 1  # Huffman table size
R = T - 1  # root
MAX_FREQ = 0x8000


class ChecksumError(ValueError):
    pass


def _crc16_table() -> list[int]:
    table = []
    for i in range(256):
        c = i << 8
        for _ in range(8):
            c = ((c << 1) ^ 0x1021) if c & 0x8000 else c << 1
        table.append(c & 0xFFFF)
    return table


CRC_TABLE = _crc16_table()


def crc16(data: bytes) -> int:
    """B2F's CRC: the table update with two zero bytes fed in at the end."""
    s = 0
    for c in bytes(data) + b"\0\0":
        s = ((s << 8) & 0xFF00) ^ CRC_TABLE[(s >> 8) & 0xFF] ^ c
    return s


# Upper 6 bits of a match position: codes and their lengths (encoding), and
# the inverse tables (decoding).
P_LEN = [3] + [4] * 3 + [5] * 8 + [6] * 12 + [7] * 24 + [8] * 16
P_CODE = []
_code = 0
for _n in P_LEN:
    P_CODE.append(_code >> 8)
    _code += 1 << (16 - _n)
D_CODE = [0] * 256
D_LEN = [0] * 256
for _i, (_c, _n) in enumerate(zip(P_CODE, P_LEN, strict=True)):
    for _j in range(1 << (8 - _n)):
        D_CODE[_c + _j] = _i
        D_LEN[_c + _j] = _n


class _Huffman:
    """The adaptive Huffman tree shared by the coder and the decoder."""

    def __init__(self) -> None:
        self.freq = [0] * (T + 1)
        self.prnt = [0] * (T + N_CHAR)
        self.son = [0] * T
        for i in range(N_CHAR):
            self.freq[i] = 1
            self.son[i] = i + T
            self.prnt[i + T] = i
        i, j = 0, N_CHAR
        while j <= R:
            self.freq[j] = self.freq[i] + self.freq[i + 1]
            self.son[j] = i
            self.prnt[i] = self.prnt[i + 1] = j
            i += 2
            j += 1
        self.freq[T] = 0xFFFF
        self.prnt[R] = 0

    def reconst(self) -> None:
        freq, son, prnt = self.freq, self.son, self.prnt
        j = 0
        for i in range(T):
            if son[i] >= T:
                freq[j] = (freq[i] + 1) // 2
                son[j] = son[i]
                j += 1
        i, j = 0, N_CHAR
        while j < T:
            f = freq[i] + freq[i + 1]
            k = j - 1
            while f < freq[k]:
                k -= 1
            k += 1
            freq[k + 1 : j + 1] = freq[k:j]
            freq[k] = f
            son[k + 1 : j + 1] = son[k:j]
            son[k] = i
            i += 2
            j += 1
        for i in range(T):
            k = son[i]
            prnt[k] = i
            if k < T:
                prnt[k + 1] = i

    def update(self, c: int) -> None:
        freq, son, prnt = self.freq, self.son, self.prnt
        if freq[R] == MAX_FREQ:
            self.reconst()
        c = prnt[c + T]
        while True:
            freq[c] += 1
            k = freq[c]
            l = c + 1
            if k > freq[l]:
                while k > freq[l + 1]:
                    l += 1
                freq[c] = freq[l]
                freq[l] = k
                i = son[c]
                prnt[i] = l
                if i < T:
                    prnt[i + 1] = l
                j = son[l]
                son[l] = i
                prnt[j] = c
                if j < T:
                    prnt[j + 1] = c
                son[c] = j
                c = l
            c = prnt[c]
            if c == 0:
                break


def decompress(data: bytes) -> bytes:
    """Undo compress(); raises ChecksumError if the data is damaged."""
    if len(data) < 6:
        raise ChecksumError("too short")
    want_crc, size = struct.unpack_from("<HI", data)
    if crc16(data[2:]) != want_crc:
        raise ChecksumError("CRC mismatch")
    src = data[6:]
    acc = nacc = at = 0  # bit accumulator, its size, next byte of src

    def getbits(n: int) -> int:
        nonlocal acc, nacc, at
        while nacc < n:
            if at >= len(src):
                raise ChecksumError("truncated")
            acc = ((acc << 8) | src[at]) & 0xFFFFFF
            at += 1
            nacc += 8
        nacc -= n
        return (acc >> nacc) & ((1 << n) - 1)

    h = _Huffman()
    son = h.son
    text = bytearray(b" " * (N - F) + b"\0" * F)
    r = N - F
    out = bytearray()
    while len(out) < size:
        c = son[R]
        while c < T:
            c = son[c + getbits(1)]
        c -= T
        h.update(c)
        if c < 256:
            out.append(c)
            text[r] = c
            r = (r + 1) & (N - 1)
            continue
        i = getbits(8)
        hi = D_CODE[i] << 6
        for _ in range(D_LEN[i] - 2):
            i = (i << 1) | getbits(1)
        p = hi | (i & 0x3F)
        i = (r - p - 1) & (N - 1)
        for k in range(c - 255 + THRESHOLD):
            b = text[(i + k) & (N - 1)]
            out.append(b)
            text[r] = b
            r = (r + 1) & (N - 1)
    if len(out) != size:
        raise ChecksumError("length mismatch")
    return bytes(out)


class _Encoder:
    def __init__(self) -> None:
        self.h = _Huffman()
        self.text = bytearray(b" " * (N - F) + b"\0" * (F - 1) + b"\0" * N)
        self.dad = [NIL] * (N + 1)
        self.lson = [NIL] * (N + 1)
        self.rson = [NIL] * (N + 257)
        self.match_len = 0
        self.match_pos = 0
        self.out = bytearray()
        self.putbuf = 0
        self.putlen = 0

    # ---- binary search tree of the window (LZSS) ----

    def insert(self, r: int) -> None:
        text, dad, lson, rson = self.text, self.dad, self.lson, self.rson
        cmp = 1
        p = N + 1 + text[r]
        rson[r] = lson[r] = NIL
        self.match_len = 0
        while True:
            if cmp >= 0:
                if rson[p] != NIL:
                    p = rson[p]
                else:
                    rson[p] = r
                    dad[r] = p
                    return
            else:
                if lson[p] != NIL:
                    p = lson[p]
                else:
                    lson[p] = r
                    dad[r] = p
                    return
            i = 1
            while i < F:
                cmp = text[r + i] - text[p + i]
                if cmp != 0:
                    break
                i += 1
            if i > THRESHOLD:
                if i > self.match_len:
                    self.match_pos = ((r - p) & (N - 1)) - 1
                    self.match_len = i
                    if i >= F:
                        break
                if i == self.match_len:
                    c = ((r - p) & (N - 1)) - 1
                    self.match_pos = min(self.match_pos, c)
        dad[r] = dad[p]
        lson[r] = lson[p]
        rson[r] = rson[p]
        dad[lson[p]] = r
        dad[rson[p]] = r
        if rson[dad[p]] == p:
            rson[dad[p]] = r
        else:
            lson[dad[p]] = r
        dad[p] = NIL

    def delete(self, p: int) -> None:
        dad, lson, rson = self.dad, self.lson, self.rson
        if dad[p] == NIL:
            return
        if rson[p] == NIL:
            q = lson[p]
        elif lson[p] == NIL:
            q = rson[p]
        else:
            q = lson[p]
            if rson[q] != NIL:
                while rson[q] != NIL:
                    q = rson[q]
                rson[dad[q]] = lson[q]
                dad[lson[q]] = dad[q]
                lson[q] = lson[p]
                dad[lson[p]] = q
            rson[q] = rson[p]
            dad[rson[p]] = q
        dad[q] = dad[p]
        if rson[dad[p]] == p:
            rson[dad[p]] = q
        else:
            lson[dad[p]] = q
        dad[p] = NIL

    # ---- Huffman output ----

    def putcode(self, n: int, c: int) -> None:
        self.putbuf |= c >> self.putlen
        self.putlen += n
        if self.putlen < 8:
            return
        self.out.append((self.putbuf >> 8) & 0xFF)
        self.putlen -= 8
        if self.putlen >= 8:
            self.out.append(self.putbuf & 0xFF)
            self.putlen -= 8
            self.putbuf = (c << (n - self.putlen)) & 0xFFFF
        else:
            self.putbuf = (self.putbuf << 8) & 0xFFFF

    def encode_char(self, c: int) -> None:
        prnt = self.h.prnt
        i = j = 0
        k = prnt[c + T]
        while True:
            i >>= 1
            j += 1
            if k & 1:
                i += 0x8000
            k = prnt[k]
            if k == R:
                break
        self.putcode(j, i)
        self.h.update(c)

    def encode_position(self, c: int) -> None:
        i = c >> 6
        self.putcode(P_LEN[i], P_CODE[i] << 8)
        self.putcode(6, (c & 0x3F) << 10)

    def encode(self, data: bytes) -> bytes:
        text = self.text
        for i in range(N + 1, N + 257):
            self.rson[i] = NIL
        s, r = 0, N - F
        length = min(F, len(data))
        text[r : r + length] = data[:length]
        for i in range(1, F + 1):
            self.insert(r - i)
        self.insert(r)
        src = length
        while length > 0:
            self.match_len = min(self.match_len, length)
            if self.match_len <= THRESHOLD:
                self.match_len = 1
                self.encode_char(text[r])
            else:
                self.encode_char(255 - THRESHOLD + self.match_len)
                self.encode_position(self.match_pos)
            last = self.match_len
            i = 0
            while i < last and src < len(data):
                self.delete(s)
                c = data[src]
                src += 1
                text[s] = c
                if s < F - 1:
                    text[s + N] = c
                s = (s + 1) & (N - 1)
                r = (r + 1) & (N - 1)
                self.insert(r)
                i += 1
            while i < last:
                self.delete(s)
                s = (s + 1) & (N - 1)
                r = (r + 1) & (N - 1)
                length -= 1
                if length:
                    self.insert(r)
                i += 1
        if self.putlen:
            self.out.append((self.putbuf >> 8) & 0xFF)
        return bytes(self.out)


def compress(data: bytes) -> bytes:
    body = struct.pack("<I", len(data)) + (_Encoder().encode(bytes(data)) if data else b"")
    return struct.pack("<H", crc16(body)) + body
