"""A callsign in Morse, as audio."""

from __future__ import annotations

import numpy as np

CODES = """.- -... -.-. -.. . ..-. --. .... .. .--- -.- .-.. -- -. --- .--. --.- .-. ... - ..- ...-
.-- -..- -.-- --.. ----- .---- ..--- ...-- ....- ..... -.... --... ---.. ----. -..-."""
MORSE = dict(zip("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789/", CODES.split(), strict=True))
WPM = 20  # the most the rules allow for an automatic ID
TONE = 800.0  # Hz
LEVEL = 3000.0  # of 32767: under the modems' peaks


def cw_id(call: str, rate: int) -> np.ndarray:
    """The callsign without its SSID, and no DE: it can fall inside a session."""
    unit = round(rate * 1.2 / WPM)
    keyed: list[int] = []  # per unit
    for letter in call.upper().split("-")[0]:
        for mark in MORSE[letter]:
            keyed += [1] * (3 if mark == "-" else 1) + [0]
        keyed += [0] * 2
    envelope = np.repeat(np.array(keyed, float), unit)
    ramp = round(rate * 0.005)  # no clicks
    envelope = np.convolve(envelope, np.ones(ramp) / ramp, "same")
    return LEVEL * envelope * np.sin(2 * np.pi * TONE * np.arange(len(envelope)) / rate)
