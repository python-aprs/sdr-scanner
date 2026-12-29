// "On the air now".
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ---------- on the air now ----------
// Transmissions from the status, kept HANG_MS after they end so their
// buttons can still be clicked, in the order they were first heard. A
// pinned or muted channel keeps its row until it is unpinned or unmuted.
const HANG_MS = 5000;
const modeLabel = {
  nbfm: 'FM', afsk1200: 'Packet', dmr: 'DMR', ysf: 'C4FM', dstar: 'D-STAR', p25: 'P25', nxdn: 'NXDN', usb: 'USB', lsb: 'LSB', cw: 'CW',
};
const onAir = {
  rows: new Map(),   // channel Hz -> row
  seq: 0,
  find(hz) {
    for (const r of this.rows.values()) if (Math.abs(r.key - hz) <= MATCH_HZ) return r;
    return null;
  },
  add(key) {
    const c = channelAt(key);
    const r = { key, freq: key, first: ++this.seq, last: null, active: false, snr: null, secs: null, mode: c ? c.mode : null };
    this.rows.set(key, r);
    return r;
  },
  update(active) {
    const now = Date.now();
    const seen = new Set();
    for (const a of active) {
      const c = channelAt(a.freq_hz);
      // A slot's own frequency, or (for a retuned grid signal) where it is.
      const key = c && c.kind !== 'grid' ? c.freq_hz : a.freq_hz;
      const r = this.find(key) || this.add(key);
      // Which of the repeaters sharing the channel, once its tone is heard.
      const same = r.active && a.secs >= r.secs;
      r.name = a.name || (same ? r.name : null);
      Object.assign(r, { freq: a.freq_hz, active: true, last: now, snr: a.snr_db, secs: a.secs, mode: a.mode || r.mode });
      seen.add(r);
    }
    for (const r of this.rows.values()) if (!seen.has(r)) r.active = false;
    this.prune(now);
  },
  prune(now) {
    for (const [k, r] of this.rows) {
      if (!r.active && (r.last === null || now - r.last > HANG_MS) && listen.pref(k) === 'default') this.rows.delete(k);
    }
    for (const [f] of listen.prefs) if (!this.find(f)) this.add(f);
  },
  list() { return [...this.rows.values()].sort((a, b) => a.first - b.first); },
};

