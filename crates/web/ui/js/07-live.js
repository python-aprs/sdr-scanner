// The Live page: waterfall, spectrum and active channels.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ----- Live -----
// Kept across page changes so the waterfall's history survives a visit to
// another tab.
const waterfallCanvas = h('canvas', { id: 'waterfall', 'aria-label': 'Waterfall' });
const WF_ROWS = 200;
// When each waterfall row arrived (browser clock, ms), newest first, kept
// in step with the canvas's rows. Frames stop while the tab is hidden or
// another page is open, so neighbouring rows can be minutes apart.
const waterfallTimes = [];
// A waterfall click opens recordings this long either side of the row's time.
const REC_AROUND_MS = 10 * 60e3;
// Crosshair lines' dash pattern, CSS px.
const CROSS_DASH = [5, 4];
// The dark theme's --muted and --grid, for labels on the (always dark) waterfall.
const WF_MUTED = '#8c9bb0', WF_GRID = 'rgba(140, 155, 176, 0.16)';
const waterfallLabels = h('canvas', { class: 'wf-times', 'aria-hidden': 'true' });
const waterfallWrap = h('div', { class: 'wf-wrap' }, waterfallCanvas, waterfallLabels);

// The waterfall as it was drawn, kept in localStorage so a reload (or a
// new tab) picks up where it left off: the canvas as a PNG, its rows'
// times, and the span it covers. Saved every few seconds while frames
// arrive and when the page is left; used only when the span and width
// still match. The time since then shows as a pause in the labels.
const WF_KEY = siteKey('scanner.waterfall');
const WF_KEEP_MS = 12 * 3600e3;
const waterfallSaved = (() => {
  let v = null;
  try { v = JSON.parse(localStorage.getItem(WF_KEY) || 'null'); } catch (_) { return null; }
  if (!v || v.v !== 1 || !Array.isArray(v.times) || !v.times.length || Date.now() - v.times[0] > WF_KEEP_MS) return null;
  v.img = new Image();
  v.img.src = v.png;
  return v;
})();
let waterfallSpan = null;   // {start, stop} of the rows drawn
let waterfallRestored = false;   // tried once, on the first frame
let waterfallDirty = false;
function saveWaterfall() {
  if (!waterfallDirty || !waterfallSpan || !waterfallTimes.length) return;
  waterfallDirty = false;
  try {
    localStorage.setItem(WF_KEY, JSON.stringify({
      v: 1, width: waterfallCanvas.width, start: waterfallSpan.start, stop: waterfallSpan.stop,
      times: waterfallTimes, png: waterfallCanvas.toDataURL('image/png'),
    }));
  } catch (_) { /* storage full or blocked: the next reload starts empty */ }
}
setInterval(saveWaterfall, 10000);
window.addEventListener('pagehide', saveWaterfall);
document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'hidden') saveWaterfall(); });

function viewLive(root) {
  const stats = h('div', { class: 'stats' });
  const statEls = {};
  for (const [key, label, wide] of [['source', 'Source', true], ['center', 'Centre'], ['uptime', 'Uptime'], ['load', 'DSP load'], ['dropped', 'Dropped samples'], ['recorded', 'Recorded']]) {
    const v = h('div', { class: 'v' }, '–');
    statEls[key] = v;
    stats.append(h('div', { class: `stat${wide ? ' wide' : ''}` }, h('div', { class: 'k' }, label), v));
  }

  const rateSel = h('select', { 'aria-label': 'Spectrum frames per second' },
    [1, 2, 5].map((r) => h('option', { value: r, selected: r === live.rate }, `${r} fps`)));
  rateSel.onchange = () => { live.rate = Number(rateSel.value); live.sendConfig(); };
  const rangeSel = h('select', { 'aria-label': 'Display range' },
    [40, 60, 80].map((r) => h('option', { value: r, selected: r === 60 }, `${r} dB`)));
  const spec = h('canvas', { id: 'spectrum', 'aria-label': 'Spectrum' });
  const fall = waterfallCanvas;
  const empty = h('div', { class: 'scope-empty' }, budgetSpent() ? 'Spectrum paused until the data allowance resets' : 'Waiting for the first spectrum…');
  const toasts = h('div', { class: 'toasts', 'aria-live': 'polite' });
  const scope = h('div', { class: 'scope' }, spec, waterfallWrap, empty, toasts);

  const activeList = h('ul', { class: 'active-list' });
  const listenCtl = listenControls();
  const recentBody = h('div');
  const recentPanel = h('section', { class: 'panel' },
    h('div', { class: 'panel-head' }, h('h2', {}, 'Latest recordings'), h('span', { class: 'spacer' }), h('a', { href: '#/recordings' }, 'All recordings')),
    recentBody);

  const specPanel = h('section', { class: 'panel', hidden: !!(state.status && state.status.no_radio) },
        h('div', { class: 'panel-head' },
          h('h2', {}, 'Spectrum'), helpLink('live'), h('span', { class: 'muted', id: 'span-label' }), h('span', { class: 'spacer' }),
          h('div', { class: 'controls' }, h('label', {}, 'Range', rangeSel), h('label', {}, 'Rate', rateSel))),
        scope);
  const grid = h('div', { class: 'grid live-grid' },
      specPanel,
      h('div', { class: 'grid' },
        h('section', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'On the air now'), h('span', { class: 'spacer' }), listenCtl), activeList),
        recentPanel));
  root.append(stats, grid);

  // --- drawing ---
  const wfCtx = fall.getContext('2d', { willReadFrequently: false });
  const specCtx = spec.getContext('2d');
  let frame = null;           // last spectrum
  let floor = null;           // smoothed noise floor estimate
  let hover = null;           // {x, y, target, sticky} in CSS px; sticky: set by a long press
  let wfWidth = fall.width;
  const lut = colorLut();

  function css(name) { return getComputedStyle(document.documentElement).getPropertyValue(name).trim(); }

  function sizeCanvas(c) {
    const r = c.getBoundingClientRect();
    const dpr = window.devicePixelRatio || 1;
    const w = Math.max(1, Math.round(r.width * dpr)), hh = Math.max(1, Math.round(r.height * dpr));
    if (c.width !== w || c.height !== hh) { c.width = w; c.height = hh; }
    return { w, h: hh, dpr };
  }

  function range() {
    const span = Number(rangeSel.value);
    // The noise floor sits a little above the bottom edge.
    const lo = (floor === null ? -100 : floor) - span * 0.15;
    return { lo, hi: lo + span };
  }

  function freqToX(hz, w) { return ((hz - frame.start) / (frame.stop - frame.start)) * w; }

  function drawSpectrum() {
    const { w, h: H, dpr } = sizeCanvas(spec);
    const ctx = specCtx;
    ctx.clearRect(0, 0, w, H);
    if (!frame) return;
    const { lo, hi } = range();
    const yOf = (db) => H - ((db - lo) / (hi - lo)) * (H - 18 * dpr) - 18 * dpr;
    const axisY = H - 16 * dpr;
    // Crosshair: the hovered frequency on the frequency axis, and over the
    // spectrum the hovered level on the dB axis. Axis labels it would
    // cover are left out.
    const hx = hover ? hover.x * dpr : null;
    const hy = hover && hover.target === spec && hover.y * dpr < axisY ? hover.y * dpr : null;
    ctx.font = `${11 * dpr}px ${css('--mono')}`;
    // The signal's peak at the hovered frequency: the highest bin across
    // its channel, or the bins within 5 kHz off-channel.
    let peak = -Infinity;
    if (hx !== null) {
      const hz = frame.start + (hx / w) * (frame.stop - frame.start);
      const ch = channelAt(hz);
      const lo2 = ch ? ch.freq_hz - ch.bandwidth_hz / 2 : hz - 5e3, hi2 = ch ? ch.freq_hz + ch.bandwidth_hz / 2 : hz + 5e3;
      const nb = frame.db.length, binOf = (f) => Math.floor(((f - frame.start) / (frame.stop - frame.start)) * nb);
      for (let i = Math.max(0, binOf(lo2)); i <= Math.min(nb - 1, binOf(hi2)); i++) peak = Math.max(peak, frame.db[i]);
    }
    const peakY = peak > -Infinity ? Math.min(axisY, yOf(peak)) : null;
    let fTag = null;
    if (hx !== null) {
      const text = MHZ(frame.start + (hx / w) * (frame.stop - frame.start), 4);
      const half = ctx.measureText(text).width / 2 + 5 * dpr;
      const cx = Math.min(Math.max(hx, half), w - half);
      fTag = { text, cx, x0: cx - half, x1: cx + half };
    }
    // Grid: every 10 dB, and a frequency step that gives ~6-10 labels.
    ctx.strokeStyle = css('--grid'); ctx.lineWidth = 1; ctx.fillStyle = css('--muted');
    ctx.font = `${11 * dpr}px ${css('--mono')}`;
    for (let db = Math.ceil(lo / 10) * 10; db <= hi; db += 10) {
      const y = Math.round(yOf(db)) + 0.5;
      ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(w, y); ctx.stroke();
      if ((hy === null || Math.abs(y - 8 * dpr - hy) > 16 * dpr) && (peakY === null || Math.abs(y - 8 * dpr - peakY) > 16 * dpr)) bothEdges(ctx, `${db}`, y - 3 * dpr, w, dpr);
    }
    const spanHz = frame.stop - frame.start;
    const steps = [10e3, 25e3, 50e3, 100e3, 250e3, 500e3, 1e6, 2e6];
    const step = steps.find((s) => spanHz / s <= (w / dpr) / 90) || 5e6;
    ctx.textAlign = 'center';
    for (let f = Math.ceil(frame.start / step) * step; f <= frame.stop; f += step) {
      const x = Math.round(freqToX(f, w)) + 0.5;
      ctx.beginPath(); ctx.moveTo(x, 0); ctx.lineTo(x, H - 16 * dpr); ctx.stroke();
      const label = MHZ(f, step < 100e3 ? 3 : step < 1e6 ? 2 : 1);
      const half = ctx.measureText(label).width / 2 + 2 * dpr;
      const lx = Math.min(Math.max(x, half), w - half);
      if (fTag && lx + half > fTag.x0 - 6 * dpr && lx - half < fTag.x1 + 6 * dpr) continue;
      ctx.fillText(label, lx, H - 4 * dpr);
    }
    ctx.textAlign = 'left';
    // Active transmissions.
    const active = ((state.status && state.status.active) || []).slice();
    ctx.font = `${11 * dpr}px ${css('--sans')}`;
    let labelEnd = -Infinity;
    active.sort((p, q) => p.freq_hz - q.freq_hz);
    for (const a of active) {
      const c = channelAt(a.freq_hz);
      const bw = c ? c.bandwidth_hz : 16e3;
      const x0 = freqToX(a.freq_hz - bw / 2, w), x1 = freqToX(a.freq_hz + bw / 2, w);
      ctx.fillStyle = css('--active');
      ctx.fillRect(x0, 0, Math.max(2 * dpr, x1 - x0), H - 16 * dpr);
      ctx.fillStyle = css('--accent');
      ctx.fillRect(x0, 0, Math.max(2 * dpr, x1 - x0), 2 * dpr);
      // Label only where it fits; the list beside the scope names them all.
      const full = `${MHZ(a.freq_hz, 3)}${a.name || (c && c.name) ? ' ' + (a.name || c.name) : ''}`;
      for (const label of [full, MHZ(a.freq_hz, 3)]) {
        const tw = ctx.measureText(label).width;
        const lx = Math.min(Math.max(x0, 2), w - tw - 4);
        if (lx > labelEnd + 8 * dpr) { ctx.fillText(label, lx, 14 * dpr); labelEnd = lx + tw; break; }
      }
    }
    // The trace.
    const n = frame.db.length;
    ctx.beginPath();
    for (let i = 0; i < n; i++) {
      const x = (i + 0.5) / n * w, y = Math.min(H - 16 * dpr, yOf(frame.db[i]));
      if (i === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
    }
    ctx.strokeStyle = css('--spec-line'); ctx.lineWidth = 1.2 * dpr; ctx.stroke();
    ctx.lineTo(w, H - 16 * dpr); ctx.lineTo(0, H - 16 * dpr); ctx.closePath();
    ctx.fillStyle = css('--spec-fill'); ctx.fill();
    // Crosshair.
    if (fTag) {
      const accent = css('--accent');
      ctx.strokeStyle = accent; ctx.lineWidth = 1 * dpr; ctx.setLineDash(CROSS_DASH.map((d) => d * dpr));
      const x = Math.round(hx) + 0.5;
      ctx.beginPath(); ctx.moveTo(x, 0); ctx.lineTo(x, axisY); ctx.stroke();
      ctx.setLineDash([]);
      axisTag(ctx, fTag.text, fTag.cx, H - 8 * dpr, 'center', dpr);
      // The signal's live peak at the hovered frequency (dotted), wherever
      // the pointer is; over the spectrum also the pointer's level.
      const tagY = hy !== null ? Math.max(hy, 9 * dpr) : null;
      if (peakY !== null) {
        ctx.setLineDash([1 * dpr, 3 * dpr]);
        ctx.beginPath(); ctx.moveTo(0, Math.round(peakY) + 0.5); ctx.lineTo(w, Math.round(peakY) + 0.5); ctx.stroke();
        ctx.setLineDash([]);
        // Kept clear of the pointer's tag.
        let pty = Math.max(peakY, 9 * dpr);
        if (tagY !== null && Math.abs(pty - tagY) < 17 * dpr) pty = pty <= tagY ? tagY - 17 * dpr : tagY + 17 * dpr;
        bothTags(ctx, `${Math.round(peak)} dB peak`, Math.min(Math.max(pty, 9 * dpr), axisY - 9 * dpr), w, dpr, true);
      }
      if (hy !== null) {
        const y = Math.round(hy) + 0.5;
        ctx.setLineDash(CROSS_DASH.map((d) => d * dpr));
        ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(w, y); ctx.stroke();
        ctx.setLineDash([]);
        const db = lo + ((H - 18 * dpr - hy) / (H - 18 * dpr)) * (hi - lo);
        bothTags(ctx, `${Math.round(db)} dB`, tagY, w, dpr);
      }
    }
  }

  /** A crosshair's value on an axis: accent text on a box of the panel
   * colour, `align` 'left' (x is the box's left edge), 'right' (its
   * right edge) or 'center'. */
  function axisTag(ctx, text, x, y, align, dpr, dashed) {
    ctx.font = `${11 * dpr}px ${css('--mono')}`;
    const tw = ctx.measureText(text).width, pad = 4 * dpr, bh = 15 * dpr;
    const x0 = align === 'center' ? x - tw / 2 - pad : align === 'right' ? x - tw - 2 * pad : x;
    ctx.fillStyle = css('--panel');
    ctx.strokeStyle = css('--accent'); ctx.lineWidth = 1 * dpr;
    if (dashed) ctx.setLineDash([1 * dpr, 2 * dpr]);
    ctx.beginPath(); ctx.roundRect(x0, y - bh / 2, tw + 2 * pad, bh, 3 * dpr); ctx.fill(); ctx.stroke();
    ctx.setLineDash([]);
    ctx.fillStyle = css('--accent'); ctx.textBaseline = 'middle'; ctx.textAlign = 'left';
    ctx.fillText(text, x0 + pad, y + 0.5 * dpr);
    ctx.textBaseline = 'alphabetic';
  }

  /** An axis label at both the left and right edges, so one is always in
   * view without labels jumping sides as the pointer moves. */
  function bothEdges(ctx, text, y, w, dpr) {
    ctx.textAlign = 'left'; ctx.fillText(text, 4 * dpr, y);
    ctx.textAlign = 'right'; ctx.fillText(text, w - 4 * dpr, y);
    ctx.textAlign = 'left';
  }
  /** A crosshair value's tag at both edges. */
  function bothTags(ctx, text, y, w, dpr, dashed) {
    axisTag(ctx, text, 2 * dpr, y, 'left', dpr, dashed);
    axisTag(ctx, text, w - 2 * dpr, y, 'right', dpr, dashed);
  }

  /** The waterfall row at `y` (CSS px from its top): when it arrived and
   * the y of its middle. Below the oldest row, that row. Undefined t when
   * there are no rows. */
  function rowAt(y) {
    const H = fall.getBoundingClientRect().height, n = waterfallTimes.length;
    const row = Math.min(Math.max(0, Math.floor((y / H) * WF_ROWS)), n - 1);
    return row < 0 ? { t: undefined } : { t: waterfallTimes[row], y: Math.min(y, ((row + 0.5) / WF_ROWS) * H) };
  }
  function rowTime(y) { return rowAt(y).t; }

  function pushWaterfall() {
    const n = frame.db.length;
    if (fall.width !== n || fall.height !== WF_ROWS) {
      fall.width = n; fall.height = WF_ROWS; wfWidth = n;
      wfCtx.fillStyle = `rgb(${lut[0]},${lut[1]},${lut[2]})`; wfCtx.fillRect(0, 0, n, WF_ROWS);
      waterfallTimes.length = 0;
      // The rows from before a reload, when they cover the same span.
      const sv = waterfallSaved;
      if (sv && !waterfallRestored && sv.img.complete && sv.img.naturalWidth === n
        && sv.width === n && sv.start === frame.start && sv.stop === frame.stop) {
        wfCtx.drawImage(sv.img, 0, 0);
        waterfallTimes.push(...sv.times.slice(0, WF_ROWS));
      }
      waterfallRestored = true;
    }
    waterfallSpan = { start: frame.start, stop: frame.stop };
    waterfallDirty = true;
    wfCtx.drawImage(fall, 0, 0, wfWidth, WF_ROWS - 1, 0, 1, wfWidth, WF_ROWS - 1);
    const row = wfCtx.createImageData(n, 1);
    const { lo, hi } = range();
    for (let i = 0; i < n; i++) {
      const v = Math.max(0, Math.min(255, Math.round(((frame.db[i] - lo) / (hi - lo)) * 255)));
      row.data[i * 4] = lut[v * 3]; row.data[i * 4 + 1] = lut[v * 3 + 1]; row.data[i * 4 + 2] = lut[v * 3 + 2]; row.data[i * 4 + 3] = 255;
    }
    wfCtx.putImageData(row, 0, 0);
    waterfallTimes.unshift(Date.now());
    if (waterfallTimes.length > WF_ROWS) waterfallTimes.length = WF_ROWS;
    drawTimes();
  }

  /** Arrival times down the waterfall's left edge. Labels sit on round
   * times and scroll down with their rows; a gap in arrivals (tab hidden,
   * another page open) gets a dashed line and its own label. */
  function drawTimes() {
    const c = waterfallLabels;
    const { w, h: H, dpr } = sizeCanvas(c);
    const ctx = c.getContext('2d');
    ctx.clearRect(0, 0, w, H);
    const ts = waterfallTimes, n = ts.length;
    const rowH = H / WF_ROWS;
    const half = 7 * dpr;
    // The crosshair: a vertical line wherever the pointer is, and over the
    // waterfall a horizontal one with the row's time on the time axis.
    let hTag = null;
    if (hover) {
      ctx.strokeStyle = css('--accent'); ctx.lineWidth = 1 * dpr; ctx.setLineDash(CROSS_DASH.map((d) => d * dpr));
      const x = Math.round(hover.x * dpr) + 0.5;
      ctx.beginPath(); ctx.moveTo(x, 0); ctx.lineTo(x, H); ctx.stroke();
      const r = hover.target === fall ? rowAt(hover.y) : { t: undefined };
      if (r.t !== undefined) {
        const y = Math.round(r.y * dpr) + 0.5;
        ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(w, y); ctx.stroke();
        hTag = { t: r.t, labelY: Math.min(Math.max(r.y * dpr, half + dpr), H - half - dpr) };
      }
      ctx.setLineDash([]);
    }
    const placed = [];
    if (hTag) placed.push(hTag);
    const clear = (y, r) => placed.every((p) => Math.abs(p.labelY - y) >= r);
    if (n >= 2) {
      // Typical seconds per row, ignoring pauses.
      const gaps = [];
      for (let i = 1; i < n; i++) gaps.push((ts[i - 1] - ts[i]) / 1000);
      gaps.sort((a, b) => a - b);
      const per = Math.max(0.05, gaps[Math.floor(gaps.length / 2)]);
      const pauseAt = Math.max(per * 4, per + 2);
      // A step that puts labels at least ~48 CSS px apart.
      const minGap = 48 * dpr;
      const secsPerLabel = (minGap / rowH) * per;
      const step = [5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600].find((s) => s >= secsPerLabel) || 7200;
      const fmt = step < 60 ? timeFmt : hmFmt;
      const labels = [];   // {y, t, pause}
      for (let i = 1; i < n; i++) {
        const newer = ts[i - 1], t = ts[i];
        if ((newer - t) / 1000 > pauseAt) {
          labels.push({ y: i * rowH, t, pause: true });
        } else if (Math.floor(newer / (step * 1000)) !== Math.floor(t / (step * 1000))) {
          // Row i is the first one before a round time; the boundary lies
          // between rows i-1 and i.
          labels.push({ y: i * rowH, t: Math.floor(newer / (step * 1000)) * step * 1000, pause: false, fmt });
        }
      }
      // Placed in priority order after the crosshair's: the newest row (so
      // the top says when "now" was), then pauses, then round times
      // wherever there's room. Labels near the crosshair's are left out.
      const near = 20 * dpr;
      const top = { y: half + 2 * dpr, labelY: half + 2 * dpr, t: ts[0], top: true };
      if (clear(top.labelY, near)) placed.push(top);
      for (const pass of [true, false]) {
        for (const l of labels) {
          if (l.pause !== pass) continue;
          // Like the dB axis, a round time sits just above its grid line; a
          // pause's label names the older rows, so it sits just under its line.
          l.labelY = Math.min(Math.max(l.y + (l.pause ? half + dpr : -8 * dpr), half), H - half);
          if (clear(l.labelY, near) && placed.every((p) => p === hTag || Math.abs(p.labelY - l.labelY) >= minGap * 0.6)) placed.push(l);
        }
      }
      ctx.lineJoin = 'round';
      for (const l of labels) {
        if (!l.pause) continue;
        ctx.strokeStyle = 'rgba(255,255,255,0.5)'; ctx.lineWidth = 1 * dpr; ctx.setLineDash([4 * dpr, 4 * dpr]);
        ctx.beginPath(); ctx.moveTo(0, Math.round(l.y) + 0.5); ctx.lineTo(w, Math.round(l.y) + 0.5); ctx.stroke();
        ctx.setLineDash([]);
      }
    }
    // The same type as the dB axis. The waterfall is dark in either theme,
    // so its colours are the dark theme's.
    ctx.font = `${11 * dpr}px ${css('--mono')}`;
    ctx.textBaseline = 'middle';
    for (const l of placed) {
      if (l === hTag) continue;
      if (!l.top && !l.pause) {
        ctx.strokeStyle = WF_GRID; ctx.lineWidth = 1;
        ctx.beginPath(); ctx.moveTo(0, Math.round(l.y) + 0.5); ctx.lineTo(w, Math.round(l.y) + 0.5); ctx.stroke();
      }
      ctx.fillStyle = WF_MUTED;
      bothEdges(ctx, (l.fmt || timeFmt).format(new Date(l.t)), l.labelY, w, dpr);
    }
    if (hTag) bothTags(ctx, timeFmt.format(new Date(hTag.t)), hTag.labelY, w, dpr);
  }

  function onSpectrum(f) {
    frame = f;
    empty.hidden = true;
    // Noise floor: the 20th percentile of the frame, smoothed.
    const sorted = Float32Array.from(f.db).sort();
    const p = sorted[Math.floor(sorted.length * 0.2)];
    floor = floor === null ? p : floor + 0.1 * (p - floor);
    $('#span-label').textContent = `${MHZ(f.start, 3)}–${MHZ(f.stop, 3)} MHz`;
    pushWaterfall();
    drawSpectrum();
  }

  function setHover(h2) { hover = h2; if (frame) drawSpectrum(); drawTimes(); }
  function pointAt(c, e) { const r = c.getBoundingClientRect(); return { x: e.clientX - r.left, y: e.clientY - r.top, target: c }; }

  // A click opens recordings on that frequency; on the waterfall, around
  // the time that row arrived, with the nearest call picked out.
  function openRecordings(c, e) {
    if (!frame || !can('recordings.view')) return;
    const pt = pointAt(c, e);
    const hz = frame.start + (pt.x / c.getBoundingClientRect().width) * (frame.stop - frame.start);
    const ch = channelAt(hz);
    const f = ch ? ch.freq_hz : Math.round(hz / 2500) * 2500;
    const p = new URLSearchParams({ freq: MHZ(f, 4) });
    const t = c === fall ? rowTime(pt.y) : undefined;
    if (t !== undefined) {
      p.set('tol', '0.005');
      p.set('since', localInput(t - REC_AROUND_MS));
      p.set('until', localInput(t + REC_AROUND_MS));
      p.set('at', String(Math.round(t)));
    }
    location.hash = `#/recordings?${p}`;
  }

  // Mouse: hover follows the pointer. Touch: a tap is a click; a long
  // press shows the crosshair (and dragging moves it), which stays until
  // a tap outside the scope.
  const LONG_PRESS_MS = 450;
  let press = null;           // {c, x0, y0, timer, long}
  let lastTouch = 0;
  for (const c of [spec, fall]) {
    c.addEventListener('mousemove', (e) => { if (Date.now() - lastTouch > 800) setHover(pointAt(c, e)); });
    c.addEventListener('mouseleave', () => { if (hover && !hover.sticky) setHover(null); });
    c.addEventListener('click', (e) => openRecordings(c, e));
    c.addEventListener('contextmenu', (e) => { if (Date.now() - lastTouch < 800) e.preventDefault(); });
    c.addEventListener('touchstart', (e) => {
      lastTouch = Date.now();
      if (e.touches.length !== 1) { cancelPress(); return; }
      const t = e.touches[0];
      cancelPress();
      press = { c, x0: t.clientX, y0: t.clientY, long: false };
      press.timer = setTimeout(() => {
        press.long = true;
        setHover({ ...pointAt(c, t), sticky: true });
        if (navigator.vibrate) try { navigator.vibrate(10); } catch (_) { /* not allowed */ }
      }, LONG_PRESS_MS);
    }, { passive: true });
    c.addEventListener('touchmove', (e) => {
      lastTouch = Date.now();
      if (!press) return;
      const t = e.touches[0];
      if (press.long) {
        e.preventDefault();
        // Dragging can cross into the other canvas.
        const other = c === spec ? fall : spec;
        const target = document.elementFromPoint(t.clientX, t.clientY) === other ? other : c;
        setHover({ ...pointAt(target, t), sticky: true });
      } else if (Math.hypot(t.clientX - press.x0, t.clientY - press.y0) > 10) {
        cancelPress();      // a scroll
      }
    }, { passive: false });
    c.addEventListener('touchend', (e) => {
      lastTouch = Date.now();
      if (press && press.long) e.preventDefault();   // no click after a long press
      cancelPress();
    });
    c.addEventListener('touchcancel', () => cancelPress());
  }
  function cancelPress() { if (press) { clearTimeout(press.timer); press = null; } }
  const outside = (e) => { if (hover && hover.sticky && !scope.contains(e.target)) setHover(null); };
  document.addEventListener('pointerdown', outside);

  // --- status ---
  let lastRecorded = null;
  function onStatusView(st) {
    statEls.source.textContent = st.source || '–';
    statEls.source.title = st.source || '';
    statEls.center.textContent = st.center_freq_hz ? `${MHZ(st.center_freq_hz, 4)} MHz` : '–';
    statEls.uptime.textContent = fmtUptime(st.uptime_s || 0);
    statEls.load.textContent = `${Math.round((st.dsp_load || 0) * 100)}% of a core`;
    statEls.dropped.textContent = fmtCount(st.samples_dropped || 0);
    statEls.dropped.classList.toggle('warn', (st.samples_dropped || 0) > 0);
    statEls.recorded.textContent = fmtCount(st.recorded || 0);
    renderAir();
    // Only a node here: there is no spectrum to wait for.
    specPanel.hidden = !!st.no_radio;
    grid.classList.toggle('live-grid', !st.no_radio);
    statEls.center.parentElement.hidden = !!st.no_radio;
    if (st.recorded !== lastRecorded) { lastRecorded = st.recorded; loadRecent(); }
    if (frame) drawSpectrum();
  }

  // --- on the air now: one row per channel, kept and updated in place so
  // a button doesn't vanish under the pointer between status updates ---
  const rowEls = new Map();   // onAir row -> elements
  const quiet = h('li', { class: 'empty' }, 'Quiet. Nothing on the air right now.');
  function makeRow(r) {
    const e = {};
    const audio = canListen() && listen.supported;
    e.hp = audio ? h('button', { type: 'button', class: 'icon-btn hp', onclick: () => listen.togglePin(r.key) }, '\u{1F3A7}') : null;
    // Mute is this tab's own; a lockout (for everyone) is on the Channels
    // page, which the channel name links to.
    e.mute = audio ? chMuteButton(() => r.key) : null;
    e.dot = h('i', { class: 'air-dot', 'aria-hidden': 'true' });
    // The frequency opens this channel's recordings, where they're visible.
    e.freq = can('recordings.view')
      ? h('a', { class: 'freq-link', href: `#/recordings?freq=${MHZ(r.key, 4)}`, title: 'Recordings on this channel' })
      : h('span', {});
    e.name = h('a', { class: 'n', href: `#/channels?freq=${MHZ(r.key, 4)}` });
    e.t = h('span', { class: 't' });
    e.mode = h('span', { class: 'badge mode' });
    // Top line: mode then Mute at the right. Bottom line: name, then the
    // SNR/length or age at the right.
    e.ctl = h('span', { class: 'ctl' }, e.mode, e.mute);
    e.info = h('div', { class: 'info' }, e.name, h('span', { class: 'spacer' }), e.t);
    e.bar = h('i', {});
    e.snr = h('div', { class: 'snr' }, e.bar);
    e.li = h('li', {},
      h('span', { class: 'f' }, e.hp, e.freq, e.dot), e.ctl, e.info, e.snr);
    return e;
  }
  function updateRow(e, r, now) {
    const c = channelAt(r.key);
    const hanging = !r.active && r.last !== null;
    e.li.className = r.active ? 'on' : hanging ? 'hanging' : 'idle';
    if (e.hp) setHp(e.hp, r.key, listen.isPlaying(r.freq));
    if (e.mute) setChMute(e.mute, r.key);
    e.dot.className = `air-dot ${r.active ? 'on' : hanging ? 'hang' : 'idle'}`;
    e.dot.title = r.active ? 'Receiving now' : hanging ? 'Signal ended' : 'Not heard yet';
    e.freq.textContent = MHZ(r.active ? r.freq : r.key, 4);
    const name = r.name || (c && c.name);
    e.name.textContent = name || 'Not identified';
    e.name.title = name ? `${name}: notes and comments${can('channels.edit') ? ', lock out' : ''}` : 'What is this? Comments, and naming it';
    e.t.textContent = r.active ? `${fmtDb(r.snr)} · ${fmtSecs(r.secs)}`
      : hanging ? `${Math.max(0, Math.round((now - r.last) / 1000))} s ago` : '';
    const m = r.mode || (c && c.mode);
    e.mode.textContent = m ? (modeLabel[m] || m.toUpperCase()) : '';
    e.mode.hidden = !m;
    // The bar empties over the hang time once the signal ends.
    const snr = r.snr === null ? 0 : Math.max(0, Math.min(40, r.snr));
    e.bar.style.width = `${(snr / 40) * 100}%`;
    e.snr.title = r.snr === null ? '' : `${r.snr.toFixed(1)} dB SNR`;
    e.snr.hidden = !r.active && !hanging;
  }
  function renderAir() {
    const now = Date.now();
    onAir.prune(now);
    const list = onAir.list();
    if (!list.length) {
      rowEls.clear();
      if (!quiet.isConnected) activeList.replaceChildren(quiet);
      return;
    }
    quiet.remove();
    const keep = new Set();
    let prev = null;
    for (const r of list) {
      let e = rowEls.get(r);
      if (!e) { e = makeRow(r); rowEls.set(r, e); }
      updateRow(e, r, now);
      keep.add(r);
      const at = prev ? prev.nextSibling : activeList.firstChild;
      if (at !== e.li) activeList.insertBefore(e.li, at);
      prev = e.li;
    }
    for (const [r, e] of rowEls) if (!keep.has(r)) { e.li.remove(); rowEls.delete(r); }
  }
  // Ages and hang-time expiry tick on between status updates.
  const airTimer = setInterval(renderAir, 1000);

  async function loadRecent() {
    if (!can('recordings.view')) {
      recentBody.replaceChildren(h('div', { class: 'empty' }, signedIn() ? 'Recordings aren’t open to your account.' : 'Recordings are private on this scanner. Log in to see them.'));
      return;
    }
    try {
      const res = await api('/recordings?limit=8');
      const items = res.items;
      recentBody.replaceChildren(items.length ? h('ul', { class: 'rec-list' }, items.map((r, i) => {
        const when = nsDate(r.start_ns);
        return h('li', { dataset: { rec: r.id } },
          canPlay() ? playButton(items, i, { label: 'Latest recordings', title: 'Previous and next follow the latest recordings on the Live page' }) : null,
          h('span', { class: 'f' }, MHZ(r.freq_hz, 4)),
          h('span', { class: 'meta' }, [timeFmt.format(when), r.channel || channelName(r.freq_hz), fmtSecs(r.audio_secs)].filter(Boolean).join(' · ')));
      })) : h('div', { class: 'empty' }, 'No recordings yet.'));
    } catch (e) {
      recentBody.replaceChildren(h('div', { class: 'empty' }, e.message));
    }
  }

  // --- packet toasts, just under the spectrum trace ---
  const TOAST_MS = 6000, MAX_TOASTS = 3;
  function onPacket(p) {
    const when = nsDate(p.time_ns);
    const head = [MHZ(p.freq_hz, 3), p.channel || channelName(p.freq_hz), timeFmt.format(when)].filter(Boolean).join(' · ');
    const t = h('a', { class: 'toast', href: '#/data?view=raw', title: 'All packets' },
      h('div', { class: 'toast-head' }, head),
      h('div', { class: 'toast-text mono' }, p.text));
    toasts.prepend(t);
    while (toasts.children.length > MAX_TOASTS) toasts.lastChild.remove();
    setTimeout(() => {
      t.classList.add('leaving');
      setTimeout(() => t.remove(), 300);
    }, TOAST_MS);
  }

  const listener = (kind, p) => {
    if (kind === 'spectrum') onSpectrum(p);
    else if (kind === 'packet') onPacket(p);
    else if (kind === 'status') onStatusView(p);
    else if (kind === 'private') {
      empty.textContent = 'Live status is private on this scanner. Log in to see it.';
      activeList.replaceChildren(h('li', { class: 'empty' }, 'Private'));
    }
  };
  live.listeners.add(listener);
  if (state.status) onStatusView(state.status);
  loadRecent();
  const ro = new ResizeObserver(() => { drawSpectrum(); drawTimes(); });
  ro.observe(spec);
  ro.observe(fall);
  rangeSel.onchange = () => drawSpectrum();
  const relisten = () => renderAir();
  listen.listeners.add(relisten);
  renderAir();
  return () => { saveWaterfall(); live.listeners.delete(listener); listen.listeners.delete(relisten); listenCtl.dispose(); ro.disconnect(); clearInterval(airTimer); cancelPress(); document.removeEventListener('pointerdown', outside); };
}

/** 256-entry colour map for the waterfall: deep blue, teal, green, yellow, white. */
function colorLut() {
  const stops = [[0, [6, 10, 24]], [0.3, [22, 46, 120]], [0.5, [20, 130, 150]], [0.7, [110, 195, 80]], [0.88, [245, 215, 60]], [1, [255, 250, 225]]];
  const out = new Uint8Array(256 * 3);
  for (let i = 0; i < 256; i++) {
    const t = i / 255;
    let k = 0;
    while (k < stops.length - 2 && t > stops[k + 1][0]) k++;
    const [t0, c0] = stops[k], [t1, c1] = stops[k + 1];
    const u = (t - t0) / (t1 - t0);
    for (let j = 0; j < 3; j++) out[i * 3 + j] = Math.round(c0[j] + (c1[j] - c0[j]) * u);
  }
  return out;
}

