// New-row polling (whenStored), recording filters and labels, and the timeline panel.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

/**
 * Run `fn` when the recorder stores new rows of `kind` (`recordings`,
 * `packets`, `data`, `ft8`), as the live socket says: at most every 2 s, and not while
 * the tab is hidden (once it's shown again instead). Also after the
 * socket comes back, and every 30 s while it's down, since news may have
 * been missed. Returns the function that stops it.
 */
function whenStored(kind, fn) {
  let timer = null, last = 0, pending = false, hellos = 0, stopped = false;
  const run = async () => {
    if (stopped) return;
    if (document.visibilityState !== 'visible') { timer = null; pending = true; return; }
    pending = false; last = Date.now();
    try { await fn(); } finally { timer = null; if (pending) poke(); }
  };
  function poke() {
    if (stopped) return;
    if (timer) { pending = true; return; }
    timer = setTimeout(run, Math.max(250, 2000 - (Date.now() - last)));
  }
  const listener = (type, m) => {
    if (type === 'stored' && m[kind] !== undefined) poke();
    else if (type === 'hello' && hellos++ > 0) poke();
  };
  // A socket already open has said hello; one connecting will.
  if (live.ws && live.ws.readyState === WebSocket.OPEN) hellos = 1;
  const onVis = () => { if (pending && document.visibilityState === 'visible') { pending = false; poke(); } };
  const fallback = setInterval(() => { if (!live.ws || live.ws.readyState !== WebSocket.OPEN) poke(); }, 30000);
  live.listeners.add(listener);
  document.addEventListener('visibilitychange', onVis);
  return () => {
    live.listeners.delete(listener);
    document.removeEventListener('visibilitychange', onVis);
    clearInterval(fallback);
    if (timer) clearTimeout(timer);
    stopped = true;
  };
}

// ----- Recordings timeline -----
/** The recordings list's filters (from the page's URL) as API query
 * parameters, shared by the table and the timeline. */
function recordingQuery(params) {
  const q = new URLSearchParams();
  const f = parseFloat(params.get('freq'));
  if (!isNaN(f)) {
    const t = parseFloat(params.get('tol') || '0.005');
    q.set('freq_min', String(Math.round((f - t) * 1e6)));
    q.set('freq_max', String(Math.round((f + t) * 1e6)));
  }
  for (const [k, name] of [['since', 'since'], ['until', 'until']]) {
    if (!params.get(k)) continue;
    const t = new Date(params.get(k)).getTime();
    if (!isNaN(t)) q.set(name, String(t / 1000));
  }
  if (params.get('min')) q.set('min_secs', params.get('min'));
  if (params.get('tone')) q.set('tone', params.get('tone'));
  if (params.get('dtmf')) q.set('dtmf', params.get('dtmf'));
  if (params.get('cw')) q.set('cw', params.get('cw'));
  if (params.get('tg')) q.set('dst_id', params.get('tg'));
  if (params.get('radio')) q.set('src_id', params.get('radio'));
  if (params.get('call')) q.set('callsign', params.get('call'));
  if (params.get('starred') === '1') q.set('starred', 'true');
  return q;
}

/** The Recordings filters in a few words, for the player's playlist
 * chip ("All recordings" with none). `full` spells out every filter. */
function recordingFilterLabel(params, full) {
  const parts = [];
  const f = parseFloat(params.get('freq'));
  if (!isNaN(f)) {
    const name = channelName(f * 1e6);
    parts.push(name && !full ? name : `${MHZ(f * 1e6, 4)} ±${Math.round(parseFloat(params.get('tol') || '0.005') * 1000)} kHz`);
  }
  if (params.get('since') || params.get('until')) parts.push('time range');
  if (params.get('min')) parts.push(`≥ ${params.get('min')} s`);
  if (params.get('tone')) parts.push(`tone ${params.get('tone')}`);
  if (params.get('dtmf')) parts.push(`DTMF ${params.get('dtmf')}`);
  if (params.get('cw')) parts.push(`CW ${params.get('cw')}`);
  if (params.get('tg')) parts.push(`TG ${params.get('tg')}`);
  if (params.get('radio')) parts.push(`radio ${params.get('radio')}`);
  if (params.get('call')) parts.push(params.get('call'));
  if (params.get('starred') === '1') parts.push('starred');
  if (!parts.length) return 'All recordings';
  return full || parts.length <= 2 ? parts.join(' · ') : `${parts.slice(0, 2).join(' · ')} +${parts.length - 2}`;
}

/** A CW tag's speed and pitch, for a tooltip. */
function cwTitle(c) {
  const parts = [c.wpm && `${Math.round(c.wpm)} WPM`, c.tone_hz && `${Math.round(c.tone_hz)} Hz tone`].filter(Boolean);
  return `CW (Morse) heard${parts.length ? `: ${parts.join(', ')}` : ''}`;
}

/** What a digital call said about itself, as one line. DMR: timeslot,
 * talkgroup or called radio, calling radio, talker alias. System Fusion:
 * calling and called callsigns, DG-ID, voice mode. Empty for analog
 * recordings. */
function callLabel(r) {
  if (r.mode === 'ysf') {
    const y = r.ysf || {};
    const parts = [];
    if (y.src) parts.push(y.dst && y.dst !== 'ALL' ? `${y.src} to ${y.dst}` : y.src);
    if (y.dg_id) parts.push(`DG-ID ${y.dg_id}`);
    if (y.data_type) parts.push(y.data_type.toUpperCase());
    return parts.length ? parts.join(' · ') : 'Fusion call';
  }
  if (r.mode === 'dstar') {
    const d = r.dstar || {};
    const parts = [];
    if (d.my) parts.push(d.suffix ? `${d.my}/${d.suffix}` : d.my);
    if (d.your && d.your !== 'CQCQCQ') parts.push(`to ${d.your}`);
    if (d.rpt1) parts.push(`via ${d.rpt1}`);
    if (d.message) parts.push(`“${d.message}”`);
    return parts.length ? parts.join(' · ') : 'D-STAR call';
  }
  if (r.mode !== 'dmr') return '';
  const parts = [];
  if (r.timeslot) parts.push(`TS${r.timeslot}`);
  if (r.dst_id !== null && r.dst_id !== undefined) {
    if (r.call_type === 'private') parts.push(`to ${r.dst_user ? r.dst_user.callsign : r.dst_id}`);
    else parts.push(r.talkgroup ? `TG ${r.dst_id} ${r.talkgroup.name}` : `TG ${r.dst_id}`);
  }
  if (r.src_id !== null && r.src_id !== undefined) parts.push(`from ${r.src_user ? r.src_user.callsign : r.src_id}`);
  // The talker alias is usually the callsign again.
  if (r.alias && !(r.src_user && r.alias.trim().toUpperCase() === r.src_user.callsign)) parts.push(r.alias);
  if (r.encrypted) parts.push('encrypted');
  return parts.length ? parts.join(' · ') : 'DMR call';
}

/** Hover text for a digital call: the mode, and for DMR who the ids are
 * registered to (radioid.net) and where a talkgroup's name came from. */
function callTitle(r) {
  if (r.mode === 'ysf') return 'System Fusion';
  if (r.mode === 'dstar') return 'D-STAR';
  const lines = [r.color_code !== null && r.color_code !== undefined ? `DMR, colour code ${r.color_code}` : 'DMR'];
  const who = (u) => [`${u.callsign} (${u.id})`, u.name, [u.city, u.state, u.country].filter(Boolean).join(', ')].filter(Boolean).join(' · ');
  if (r.talkgroup) lines.push(`TG ${r.dst_id}: ${r.talkgroup.name} (${r.talkgroup.source === 'pnw' ? 'PNWDigital' : 'BrandMeister'})`);
  if (r.dst_user) lines.push(`To ${who(r.dst_user)}`);
  if (r.src_user) lines.push(`From ${who(r.src_user)}`);
  else if (r.src_id !== null && r.src_id !== undefined) lines.push(`From radio ${r.src_id}`);
  if (r.alias) lines.push(`Talker alias: ${r.alias}`);
  return lines.join('\n');
}

/** A local time as a datetime-local value, to the second. */
function localInput(ms) {
  const d = new Date(ms);
  const p2 = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p2(d.getMonth() + 1)}-${p2(d.getDate())}T${p2(d.getHours())}:${p2(d.getMinutes())}:${p2(d.getSeconds())}`;
}

const TIME_STEPS = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400, 172800, 604800];
const FREQ_STEPS = [0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2, 5, 10, 20, 50];
/** Bands with a name people use, MHz. */
const BANDS = [
  [1.8, 2, '160 m'], [3.5, 4, '80 m'], [7, 7.3, '40 m'], [10.1, 10.15, '30 m'], [14, 14.35, '20 m'],
  [18.068, 18.168, '17 m'], [21, 21.45, '15 m'], [24.89, 24.99, '12 m'], [28, 29.7, '10 m'], [50, 54, '6 m'],
  [118, 137, 'Air'], [144, 148, '2 m'], [222, 225, '1.25 m'], [420, 450, '70 cm'], [902, 928, '33 cm'],
];
/** Frequencies (Hz) as the bands they are in, lowest first: a new one
 * starts where the next frequency is more than a tenth higher. */
function bandsOf(freqs) {
  const out = [];
  for (const f of [...freqs].sort((a, b) => a - b)) {
    const b = out[out.length - 1];
    if (b && f <= b.hi * 1.1) b.hi = f; else out.push({ lo: f, hi: f });
  }
  for (const b of out) {
    const lo = b.lo / 1e6, hi = b.hi / 1e6;
    const known = BANDS.find((x) => lo >= x[0] && hi <= x[1]);
    b.name = known ? known[2] : Math.round(lo) === Math.round(hi) ? `${Math.round(lo)} MHz` : `${Math.round(lo)}–${Math.round(hi)}`;
  }
  return out;
}
const mdFmt = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });

/** Points the timelines ask for: enough for a busy week of nets. The
 * server runs calls on one frequency together when they're closer than a
 * pixel or two apart, so a long window still comes back small. */
const TIMELINE_LIMIT = 20000;

/**
 * Timeline rows kept in the browser (IndexedDB), one entry per site, page
 * and set of filters, so opening Recordings or Packets again asks the server
 * only for what's new. Rows are `[id, freq_hz, start_ms, secs]`, newest
 * first, unmerged; `from` is the start of the time they cover in full,
 * `cursor` where the next request starts (the server says: before it,
 * every row is final). Rows at or after the cursor are replaced by each
 * fetch, so late tags and calls that were still going show up. Without
 * IndexedDB (a private window, blocked storage) entries last as long as
 * the tab.
 */
const tlCache = {
  VERSION: 2,
  /** A full fetch at least this often, for rows deleted or expired since. */
  MAX_AGE: 12 * 3600e3,
  /** Entries kept, least recently used dropped first. */
  MAX_ENTRIES: 12,
  mem: new Map(),
  db: null,
  /** What a site's entries for a timeline start with: ids are its own. */
  prefix: (path, site) => `${site}:${path}?`,
  open() {
    if (this.db) return this.db;
    this.db = new Promise((resolve) => {
      try {
        const req = indexedDB.open('scanner-cache', 1);
        req.onupgradeneeded = () => req.result.createObjectStore('timelines', { keyPath: 'key' });
        req.onsuccess = () => resolve(req.result);
        req.onerror = () => resolve(null);
        req.onblocked = () => resolve(null);
      } catch (_) { resolve(null); }
    });
    return this.db;
  },
  async tx(mode, fn) {
    const db = await this.open();
    if (!db) return null;
    return new Promise((resolve) => {
      try {
        const t = db.transaction('timelines', mode);
        const store = t.objectStore('timelines');
        const req = fn(store);
        t.oncomplete = () => resolve(req ? req.result : null);
        t.onerror = t.onabort = () => resolve(null);
      } catch (_) { resolve(null); }
    });
  },
  async get(key) {
    let e = this.mem.get(key);
    if (!e) {
      e = await this.tx('readonly', (s) => s.get(key));
      if (e && e.v === this.VERSION) this.mem.set(key, e); else e = null;
    }
    return e && Date.now() - e.full < this.MAX_AGE ? e : null;
  },
  async put(e) {
    e.v = this.VERSION;
    e.used = Date.now();
    this.mem.set(e.key, e);
    await this.tx('readwrite', (s) => s.put(e));
    this.prune();
  },
  async prune() {
    const all = await this.tx('readonly', (s) => s.getAll());
    if (!all || all.length <= this.MAX_ENTRIES) return;
    all.sort((a, b) => b.used - a.used);
    const drop = all.slice(this.MAX_ENTRIES).map((e) => e.key);
    for (const k of drop) this.mem.delete(k);
    await this.tx('readwrite', (s) => { for (const k of drop) s.delete(k); return null; });
  },
  /** A row deleted by hand: out of every entry for that timeline. */
  async forget(path, site, id) {
    const all = await this.tx('readonly', (s) => s.getAll()) || [...this.mem.values()];
    for (const e of all) {
      if (!e.key.startsWith(this.prefix(path, site))) continue;
      const rows = e.rows.filter((r) => r[0] !== id);
      if (rows.length === e.rows.length) continue;
      e.rows = rows;
      await this.put(e);
    }
  },
};

/** Newest first, like the server sends them. */
const byNewest = (a, b) => b[2] - a[2] || b[0] - a[0];

/** Calls on the same frequency (to the Hz) run together when the next
 * starts within `gapSecs` of the last one's end, as the server's
 * `merge_spans` does: `[id, freq_hz, start_ms, secs, count]`, newest
 * first, each id the newest one's. */
function mergeSpans(rows, gapSecs) {
  const gap = gapSecs * 1000;
  const out = [];
  const open = new Map();
  for (let i = rows.length - 1; i >= 0; i--) {   // oldest first
    const [id, f, s, secs] = rows[i];
    const end = s + secs * 1000;
    const key = Math.round(f);
    const j = open.get(key);
    if (j !== undefined && s <= out[j][5] + gap) {
      const m = out[j];
      m[5] = Math.max(m[5], end); m[0] = id; m[4] += 1;
      continue;
    }
    open.set(key, out.length);
    out.push([id, f, s, 0, 1, end]);
  }
  out.reverse();
  for (const m of out) { m[3] = (m.pop() - m[2]) / 1000; }
  return out;
}

/**
 * Everything matching a page's filters drawn on time across, frequency
 * up, each band on a scale of its own: calls as horizontal lines, packets
 * as dots. Hover for details, click
 * to pick one (a merged run of calls zooms in on it), drag across to
 * narrow the page to that time range.
 *
 * `o`: `params` (the page's URL query), `page` (its hash route), `path`
 * (the API route), `query(params)` (the API filters), `noun` ([one,
 * many]), `label` (canvas aria-label), `hint` (idle header text),
 * `onPick(id)`, `sites()` (names, to draw those together: ids are then as
 * `recKey` writes them), optional `selectedId()` and `describe(item)` (more
 * detail nodes for one item).
 */
function timelinePanel(o) {
  const params = o.params;
  const canvas = h('canvas', { class: 'tl-canvas', 'aria-label': o.label });
  // Details of the hovered call sit in the header, out of the way of the
  // calls around it; the last one clicked stays there.
  let pinned = null;
  const idle = () => (pinned ? detailOf(pinned) : [h('span', { class: 'muted' }, o.hint)]);
  const detail = h('span', { class: 'tl-detail', 'aria-live': 'polite' }, idle());
  const summary = h('span', { class: 'muted' });
  const go = (p) => { location.hash = `#/${o.page}${p.toString() ? '?' + p : ''}`; };
  const zoomOut = h('button', { type: 'button', hidden: !params.get('until'), onclick: () => {
    const p = new URLSearchParams(params); p.delete('since'); p.delete('until');
    go(p);
  } }, 'Show all times');
  const wrap = h('div', { class: 'tl' }, canvas);
  const el = h('section', { class: 'panel tl-panel', hidden: true },
    h('div', { class: 'panel-head' }, h('h2', {}, 'Timeline'), summary, h('span', { class: 'spacer' }), detail, zoomOut),
    wrap);
  const PAD = { l: 66, r: 12, t: 18, b: 24 };
  // Without a Since filter the timeline shows the past few days.
  const DEFAULT_DAYS = 3;
  const defaultSince = params.get('since') ? null : Date.now() - DEFAULT_DAYS * 86400e3;
  let spans = [];          // [id, freq_hz, start_ms, secs, count], newest first
  let truncated = false;
  let view = null;         // {t0, t1, bands: [{lo, hi, name, f0, f1}]}, highest band first
  let hoverId = null, drag = null;

  function css(name) { return getComputedStyle(document.documentElement).getPropertyValue(name).trim(); }
  const selectedId = () => (o.selectedId ? o.selectedId() : null);

  function computeView() {
    const now = Date.now();
    const since = defaultSince !== null ? defaultSince : new Date(params.get('since')).getTime();
    const until = params.get('until') ? new Date(params.get('until')).getTime() : NaN;
    let t0 = Infinity, t1 = -Infinity;
    const freqs = new Set();
    for (const [, f, s, secs] of spans) {
      t0 = Math.min(t0, s); t1 = Math.max(t1, s + secs * 1000);
      freqs.add(f);
    }
    // Up to now unless the page ends earlier, so quiet time shows as quiet.
    // From Since, unless the limit cut the oldest off: then from those
    // there are, rather than an empty stretch that only looks quiet.
    t1 = !isNaN(until) ? until : Math.max(t1, now);
    if (!isNaN(since) && !(truncated && t0 > since)) t0 = since;
    const tp = Math.max((t1 - t0) * 0.02, 5000);
    t0 -= tp;
    if (isNaN(until)) t1 += tp / 2;
    // A frequency filter sets the band; otherwise the calls do.
    const fq = parseFloat(params.get('freq'));
    if (!isNaN(fq)) {
      const tol = parseFloat(params.get('tol') || '0.005') * 1e6;
      freqs.add(fq * 1e6 - tol); freqs.add(fq * 1e6 + tol);
    }
    const bands = bandsOf(freqs).reverse();
    for (const b of bands) {
      const span = Math.max(b.hi - b.lo, 25e3), mid = (b.lo + b.hi) / 2;
      b.f0 = mid - span * 0.56; b.f1 = mid + span * 0.56;
    }
    view = { t0, t1, bands };
    // One band has the height app.css gives it; more get a bit less each.
    canvas.style.height = '';
    if (bands.length > 1) {
      const each = (canvas.getBoundingClientRect().height - PAD.t - PAD.b) * 0.8;
      canvas.style.height = `${Math.round(bands.length * (each + PAD.t) + PAD.b)}px`;
    }
  }

  function size() {
    const r = canvas.getBoundingClientRect();
    const dpr = window.devicePixelRatio || 1;
    const w = Math.max(1, Math.round(r.width * dpr)), hh = Math.max(1, Math.round(r.height * dpr));
    if (canvas.width !== w || canvas.height !== hh) { canvas.width = w; canvas.height = hh; }
    return { W: r.width, H: r.height, dpr };
  }
  const xOf = (t, W) => PAD.l + ((t - view.t0) / (view.t1 - view.t0)) * (W - PAD.l - PAD.r);
  const tOf = (x, W) => view.t0 + ((x - PAD.l) / (W - PAD.l - PAD.r)) * (view.t1 - view.t0);
  /** Where band `i` is drawn: under a line of PAD.t for its name. */
  function strip(i, H) {
    const each = (H - PAD.b) / view.bands.length;
    return { top: i * each + PAD.t, h: each - PAD.t };
  }
  function yOf(f, H) {
    const i = view.bands.findIndex((b) => f >= b.f0 && f <= b.f1);
    if (i < 0) return -100;
    const b = view.bands[i], s = strip(i, H);
    return s.top + (1 - (f - b.f0) / (b.f1 - b.f0)) * s.h;
  }

  function draw() {
    if (!view) return;
    const { W, H, dpr } = size();
    const ctx = canvas.getContext('2d');
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, W, H);
    const grid = css('--grid'), muted = css('--muted'), accent = css('--accent'), text = css('--text');
    ctx.font = `11px ${css('--mono') || 'monospace'}`;
    ctx.lineWidth = 1;

    // Frequency grid, aiming for a line every ~36 px.
    const plotH = H - PAD.t - PAD.b;
    ctx.textAlign = 'right';
    view.bands.forEach((b, i) => {
      const s = strip(i, H);
      const fSpanMhz = (b.f1 - b.f0) / 1e6;
      const fStep = FREQ_STEPS.find((x) => (fSpanMhz / x) <= Math.max(2, s.h / 36)) || 100;
      const fDigits = Math.max(1, (String(fStep).split('.')[1] || '').length);
      ctx.textBaseline = 'middle';
      for (let k = Math.ceil(b.f0 / 1e6 / fStep); k * fStep <= b.f1 / 1e6; k++) {
        const m = k * fStep;
        const y = Math.round(yOf(m * 1e6, H)) + 0.5;
        ctx.strokeStyle = grid; ctx.beginPath(); ctx.moveTo(PAD.l, y); ctx.lineTo(W - PAD.r, y); ctx.stroke();
        ctx.fillStyle = muted; ctx.fillText(m.toFixed(fDigits), PAD.l - 8, y);
      }
      if (view.bands.length < 2) return;
      ctx.save();
      ctx.font = `600 11px ${css('--sans') || 'sans-serif'}`;
      ctx.textBaseline = 'top'; ctx.fillStyle = text;
      ctx.fillText(b.name, PAD.l - 8, s.top - PAD.t + 3);
      ctx.restore();
    });

    // Time grid, a label every ~90 px; midnight gets the date.
    const plotW = W - PAD.l - PAD.r;
    const tSpan = (view.t1 - view.t0) / 1000;
    const tStep = TIME_STEPS.find((s) => tSpan / s <= Math.max(2, plotW / 90)) || 2592000;
    const tz = new Date().getTimezoneOffset() * 60000;
    ctx.textAlign = 'center'; ctx.textBaseline = 'top';
    const first = Math.ceil((view.t0 - (tStep >= 86400 ? -tz : 0)) / (tStep * 1000)) * tStep * 1000 + (tStep >= 86400 ? -tz : 0);
    for (let t = first; t <= view.t1; t += tStep * 1000) {
      const x = Math.round(xOf(t, W)) + 0.5;
      if (x < PAD.l || x > W - PAD.r) continue;
      ctx.strokeStyle = grid; ctx.beginPath();
      view.bands.forEach((_, i) => { const s = strip(i, H); ctx.moveTo(x, s.top); ctx.lineTo(x, s.top + s.h); });
      ctx.stroke();
      const d = new Date(t);
      const midnight = d.getHours() === 0 && d.getMinutes() === 0 && d.getSeconds() === 0;
      const label = midnight || tStep >= 86400 ? mdFmt.format(d) : tStep < 60 ? timeFmt.format(d) : hmFmt.format(d);
      ctx.fillStyle = midnight ? text : muted; ctx.fillText(label, x, H - PAD.b + 6);
    }

    // A bar at each local midnight, labelled with the day it starts.
    const dayPx = (86400e3 / (view.t1 - view.t0)) * plotW;
    if (dayPx >= 6) {
      const d = new Date(view.t0); d.setHours(24, 0, 0, 0);
      ctx.textAlign = 'left'; ctx.textBaseline = 'top';
      ctx.font = `600 11px ${css('--sans') || 'sans-serif'}`;
      for (; d.getTime() <= view.t1; d.setDate(d.getDate() + 1)) {
        const x = Math.round(xOf(d.getTime(), W)) + 0.5;
        if (x < PAD.l || x > W - PAD.r) continue;
        ctx.strokeStyle = muted; ctx.globalAlpha = 0.7; ctx.lineWidth = 1.5;
        ctx.beginPath(); ctx.moveTo(x, 2); ctx.lineTo(x, H - PAD.b); ctx.stroke();
        ctx.globalAlpha = 1;
        if (dayPx >= 60) { ctx.fillStyle = muted; ctx.fillText(dayFmt.format(d).replace(/,? \d{4}$/, ''), x + 5, 3); }
      }
      ctx.lineWidth = 1;
    }

    // The calls, oldest first so the newest sit on top.
    ctx.save();
    ctx.beginPath(); ctx.rect(PAD.l, 0, plotW, H); ctx.clip();
    ctx.lineCap = 'round'; ctx.lineWidth = o.dots ? 4 : 3;
    ctx.strokeStyle = accent; ctx.globalAlpha = o.dots ? 0.45 : 0.8;
    // Dots as separate strokes, so overlapping ones add up.
    if (!o.dots) ctx.beginPath();
    for (let i = spans.length - 1; i >= 0; i--) {
      const [, f, s, secs] = spans[i];
      const x0 = xOf(s, W), x1 = Math.max(xOf(s + secs * 1000, W), x0 + 1), y = yOf(f, H);
      if (o.dots) ctx.beginPath();
      ctx.moveTo(x0, y); ctx.lineTo(x1, y);
      if (o.dots) ctx.stroke();
    }
    if (!o.dots) ctx.stroke();
    ctx.globalAlpha = 1;
    const marks = [[selectedId(), text, 4], [hoverId, text, 5]];
    for (const [id, color, lw] of marks) {
      const sp = id !== null && spans.find((x) => x[0] === id);
      if (!sp) continue;
      const x0 = xOf(sp[2], W), x1 = Math.max(xOf(sp[2] + sp[3] * 1000, W), x0 + 1), y = yOf(sp[1], H);
      ctx.strokeStyle = color; ctx.lineWidth = lw;
      ctx.beginPath(); ctx.moveTo(x0, y); ctx.lineTo(x1, y); ctx.stroke();
    }
    ctx.restore();

    if (drag && Math.abs(drag.x1 - drag.x0) > 2) {
      const a = Math.max(PAD.l, Math.min(drag.x0, drag.x1)), b = Math.min(W - PAD.r, Math.max(drag.x0, drag.x1));
      ctx.fillStyle = css('--active'); ctx.fillRect(a, PAD.t, b - a, plotH);
      ctx.strokeStyle = css('--active-edge'); ctx.lineWidth = 1;
      ctx.strokeRect(a + 0.5, PAD.t + 0.5, b - a - 1, plotH - 1);
    }
  }

  /** The call under the pointer: closest line within a few px. */
  function hit(x, y) {
    const { W, H } = size();
    let best = null, bestD = 7;
    for (const sp of spans) {
      const x0 = xOf(sp[2], W) - 4, x1 = Math.max(xOf(sp[2] + sp[3] * 1000, W), x0 + 5) + 4;
      if (x < x0 || x > x1) continue;
      const d = Math.abs(yOf(sp[1], H) - y);
      if (d < bestD) { best = sp; bestD = d; }
    }
    return best;
  }

  function local(e) {
    const r = canvas.getBoundingClientRect();
    return { x: e.clientX - r.left, y: e.clientY - r.top };
  }

  canvas.addEventListener('pointerdown', (e) => {
    if (!view || e.button !== 0) return;
    const { x } = local(e);
    drag = { x0: x, x1: x, id: e.pointerId };
    canvas.setPointerCapture(e.pointerId);
  });
  canvas.addEventListener('pointermove', (e) => {
    if (!view) return;
    const { x, y } = local(e);
    if (drag) { drag.x1 = x; showDetail(null); hoverId = null; draw(); return; }
    const sp = hit(x, y);
    const id = sp ? sp[0] : null;
    canvas.classList.toggle('pointing', !!sp);
    if (id !== hoverId) { hoverId = id; draw(); showDetail(sp); }
  });
  function detailOf(sp) {
    const when = new Date(sp[2]);
    const n = sp[4] || 1;
    const out = [
      h('span', { class: 'mono' }, `${MHZ(sp[1], 4)} MHz`),
      channelName(sp[1]) ? h('span', {}, channelName(sp[1])) : null,
    ];
    if (n > 1) {
      // A run of calls merged at this zoom: when it began and ended.
      const end = new Date(sp[2] + sp[3] * 1000);
      const sameDay = dayLabel(end) === dayLabel(when);
      // To the second when it's all within a few minutes.
      const fmt = sp[3] < 300 ? timeFmt : hmFmt;
      out.push(
        h('span', {}, `${fmtCount(n)} ${o.noun[1]}`),
        h('span', { class: 'muted' }, `${dayLabel(when)} ${fmt.format(when)}–${sameDay ? '' : dayLabel(end) + ' '}${fmt.format(end)}`),
        h('span', { class: 'muted' }, 'click to zoom in'));
    } else {
      out.push(h('span', { class: 'muted' }, `${dayLabel(when)} ${timeFmt.format(when)}`));
      if (!o.dots) out.push(h('span', { class: 'muted mono' }, fmtSecs(sp[3])));
      if (o.describe) out.push(...o.describe(sp));
    }
    return out;
  }
  function showDetail(sp) {
    fill(detail, sp ? detailOf(sp) : idle());
    // The whole line, for when the ellipsis cuts it off.
    detail.title = detail.textContent;
  }
  /** Narrow the page to a time range (ms). */
  function zoomTo(a, b) {
    const p = new URLSearchParams(params);
    p.set('since', localInput(Math.floor(a / 1000) * 1000));
    p.set('until', localInput(Math.ceil(b / 1000) * 1000));
    go(p);
  }
  const endDrag = (e) => {
    if (!drag) return;
    const d = drag; drag = null;
    const { W } = size();
    if (Math.abs(d.x1 - d.x0) > 6) {
      zoomTo(tOf(Math.min(d.x0, d.x1), W), tOf(Math.max(d.x0, d.x1), W));
      return;
    }
    draw();
    if (e.type === 'pointerup') {
      const { x, y } = local(e);
      const sp = hit(x, y);
      if (!sp) return;
      if ((sp[4] || 1) > 1) {
        const pad = Math.max(sp[3] * 1000 * 0.1, 30e3);
        zoomTo(sp[2] - pad, sp[2] + sp[3] * 1000 + pad);
        return;
      }
      pinned = sp;
      showDetail(sp);
      o.onPick(sp[0]);
    }
  };
  canvas.addEventListener('pointerup', endDrag);
  canvas.addEventListener('pointercancel', endDrag);
  canvas.addEventListener('pointerleave', () => { if (!drag && hoverId !== null) { hoverId = null; draw(); showDetail(null); } });

  const ro = new ResizeObserver(() => draw());
  ro.observe(canvas);
  const audio = $('#audio');
  audio.addEventListener('play', draw);
  function refresh() { if (pinned) showDetail(pinned); draw(); }
  const scheme = window.matchMedia('(prefers-color-scheme: light)');
  scheme.addEventListener('change', draw);

  /** Seconds apart that still look like one line: about 1.5 px at the
   * width the panel will have, over the window the page asks for. */
  function mergeSecs() {
    const since = defaultSince !== null ? defaultSince : new Date(params.get('since')).getTime();
    const until = params.get('until') ? new Date(params.get('until')).getTime() : Date.now();
    const width = (el.parentElement && el.parentElement.clientWidth) || window.innerWidth;
    const plotW = Math.max(200, width - PAD.l - PAD.r - 32);
    if (isNaN(since) || !(until > since)) return null;
    return ((until - since) / 1000 / plotW) * 1.5;
  }

  /** This page's rows, newest first (`[id, freq_hz, start_ms, secs]`),
   * and whether the limit cut older ones off. From the browser's cache
   * when it covers the window, asking the server only for what's new
   * since; `cached` gets what the cache had first, to draw at once. */
  async function rows(site, since, until, cached) {
    const filters = o.query(params);
    filters.delete('since'); filters.delete('until');
    filters.sort();
    const key = `${tlCache.prefix(o.path, site)}${filters}`;
    const ask = (from, to) => {
      const q = new URLSearchParams(filters);
      q.set('limit', String(TIMELINE_LIMIT));
      if (Number.isFinite(from)) q.set('since', String(from / 1000));
      if (!isNaN(to)) q.set('until', String(to / 1000));
      return o.sites ? api(`${site ? `/sites/${site}` : ''}${o.path}?${q}`, { hub: true }) : api(`${o.path}?${q}`);
    };
    const inWindow = (e) => e.rows.filter((r) => r[2] >= since && (isNaN(until) || r[2] < until));
    const cacheable = !(o.uncached && o.uncached(params));
    let e = cacheable ? await tlCache.get(key) : null;
    // Covered when the entry reaches back to Since, or already holds
    // more than the chart draws.
    if (e && (e.from <= since || (e.truncated && inWindow(e).length >= TIMELINE_LIMIT))) {
      if (cached) cached(inWindow(e));
      const res = await ask(e.cursor, NaN);
      // More new rows than one answer holds: start over.
      if (!res.truncated) {
        const fresh = new Map(res.items.map((r) => [r[0], r.slice(0, 4)]));
        const kept = e.rows.filter((r) => r[2] < e.cursor && !fresh.has(r[0]));
        e.rows = [...fresh.values(), ...kept].sort(byNewest);
        e.cursor = Math.max(e.cursor, res.cursor);
        // Bounded: past twice what's drawn, the oldest go.
        if (e.rows.length > 2 * TIMELINE_LIMIT) {
          e.rows.length = 2 * TIMELINE_LIMIT;
          e.from = e.rows[e.rows.length - 1][2];
          e.truncated = true;
        }
        tlCache.put(e);
        return inWindow(e);
      }
    }
    // A window that ends in the past, or filters the cache can't follow
    // (stars change): just that.
    if (!isNaN(until) || !cacheable) {
      const res = await ask(since, until);
      const list = res.items.map((r) => r.slice(0, 4));
      list.truncated = res.truncated;
      return list;
    }
    const res = await ask(since, NaN);
    const list = res.items.map((r) => r.slice(0, 4));
    e = {
      key, rows: list, cursor: res.cursor, full: Date.now(), truncated: res.truncated,
      from: res.truncated && list.length ? list[list.length - 1][2] : since,
    };
    tlCache.put(e);
    return inWindow(e);
  }

  /** The rows of every site together, their ids made `recKey`s. One that
   * can't be asked is left out, unless none can. */
  async function allRows(since, until) {
    const names = o.sites();
    const got = await Promise.allSettled(names.map((site) => rows(site, since, until, null)));
    const ok = got.filter((r) => r.status === 'fulfilled');
    if (!ok.length) throw got.length ? got[0].reason : new Error('no sites');
    const all = got.flatMap((r, i) => (r.status === 'fulfilled'
      ? r.value.map(([id, ...rest]) => [recKey({ site: names[i], id }), ...rest]) : []));
    all.sort((a, b) => b[2] - a[2]);
    all.truncated = ok.some((r) => r.value.truncated);
    return all;
  }

  /** Draw `list` (rows as [`rows`] gives them), merging close calls. */
  function show(list) {
    let cut = !!list.truncated;
    if (list.length > TIMELINE_LIMIT) { list = list.slice(0, TIMELINE_LIMIT); cut = true; }
    truncated = cut;
    // Packets stay single dots, drawn faint so that busy hours show up
    // brighter; a merged run would just be one solid line.
    const merge = o.dots ? null : mergeSecs();
    spans = merge !== null ? mergeSpans(list, merge) : list;
    el.hidden = spans.length === 0 && defaultSince === null;
    wrap.hidden = spans.length === 0;
    if (!spans.length) { summary.textContent = `no ${o.noun[1]} in the past ${DEFAULT_DAYS} days`; return; }
    const freqs = new Set(spans.map((s) => s[1]));
    const total = spans.reduce((n, s) => n + (s[4] || 1), 0);
    const n = fmtCount(total);
    const when = defaultSince !== null && !truncated ? ` in the past ${DEFAULT_DAYS} days` : '';
    summary.textContent = truncated
      ? `latest ${n} ${o.noun[1]} on ${fmtCount(freqs.size)} frequencies · drag to zoom in`
      : `${n} ${total === 1 ? o.noun[0] : o.noun[1]} on ${fmtCount(freqs.size)} frequenc${freqs.size === 1 ? 'y' : 'ies'}${when} · drag to zoom in`;
    computeView();
    draw();
  }

  // One load at a time; a call during one runs again after it.
  let loading = null, again = false;
  async function load() {
    if (loading) { again = true; return loading; }
    loading = (async () => {
      do {
        again = false;
        const asked = defaultSince !== null ? defaultSince : new Date(params.get('since')).getTime();
        const since = isNaN(asked) ? -Infinity : asked;
        const until = params.get('until') ? new Date(params.get('until')).getTime() : NaN;
        try {
          show(await (o.sites ? allRows(since, until) : rows(SITE, since, until, spans.length ? null : show)));
        } catch (_) {
          el.hidden = true;
        }
      } while (again);
      loading = null;
    })();
    return loading;
  }

  return {
    el, load, refresh, draw,
    /** A row deleted here: gone from the chart and the cache. */
    forget(id) {
      spans = spans.filter((sp) => sp[0] !== id);
      draw();
      return tlCache.forget(o.path, SITE, id);
    },
    dispose() { ro.disconnect(); audio.removeEventListener('play', draw); scheme.removeEventListener('change', draw); },
  };
}

