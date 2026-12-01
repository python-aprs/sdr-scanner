# ft8_lib (vendored)

FT8 decoder from <https://github.com/kgoba/ft8_lib> (MIT, see `LICENSE`),
commit 9fec6ca39886edbf96f4f5e71edc76da5074e871 (2025-08-23). Kiss FFT under
`fft/` is BSD-3-Clause (Mark Borgerding).

Only the library parts are here: `ft8/`, `common/monitor.*`, `fft/`. The
demo programs, WAV/audio helpers, tests and the WSJT-X Fortran reference
(`ft4_ft8_public/`) are left out.

Local changes:

- `common/monitor.c`, `ft8/message.c`: `LOG_LEVEL` no longer defined, so
  the library prints nothing to stderr.

`shim.c` is ours (sdr-scanner): one decode call over a 15 s slot, the
callsign hash table kept per decoder, and an SNR estimate.
