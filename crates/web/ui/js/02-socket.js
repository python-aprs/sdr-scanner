// The live socket: one per tab; spectrum only while Live is shown.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ---------- live socket (one per tab; spectrum only while Live is shown) ----------
const live = {
  ws: null,
  retry: 1000,
  rate: 2,
  listeners: new Set(),   // fn(kind, payload)
  connect() {
    if (this.ws) return;
    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    setLink('busy', 'Connecting');
    const ws = new WebSocket(`${proto}//${location.host}/api/v1/live`);
    ws.binaryType = 'arraybuffer';
    this.ws = ws;
    ws.onopen = () => { this.retry = 1000; setLink('up', 'Live'); this.sendConfig(); };
    ws.onmessage = (ev) => {
      if (typeof ev.data === 'string') {
        let m; try { m = JSON.parse(ev.data); } catch (_) { return; }
        if (m.type === 'status') { state.status = m; onStatus(m); if (m.budget && m.budget !== state.budget) setBudget(m.budget); }
        this.emit(m.type, m);
      } else {
        this.emit('spectrum', decodeSpectrum(ev.data));
      }
    };
    ws.onclose = () => {
      this.ws = null;
      // The upgrade is refused (401) when live status is private: check
      // over HTTP so we can say so instead of retrying forever.
      api('/status').then(() => {
        setLink('down', 'Reconnecting');
        setTimeout(() => this.connect(), this.retry);
        this.retry = Math.min(this.retry * 2, 30000);
      }).catch((e) => {
        if (e.status === 401 || e.status === 403) { setLink('down', 'Private'); this.emit('private', e); }
        else { setLink('down', 'Offline'); setTimeout(() => this.connect(), this.retry); this.retry = Math.min(this.retry * 2, 30000); }
      });
    };
  },
  reconnect() { if (this.ws) { this.ws.onclose = null; this.ws.close(); this.ws = null; } this.connect(); },
  wantsSpectrum() { return state.view === 'live' && document.visibilityState === 'visible'; },
  sendConfig() {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify({ type: 'config', rate: this.rate, paused: !this.wantsSpectrum() }));
    }
  },
  emit(kind, payload) { for (const fn of this.listeners) fn(kind, payload); },
};
document.addEventListener('visibilitychange', () => live.sendConfig());

function setLink(cls, text) {
  const el = $('#link-state');
  el.className = `link-state ${cls}`;
  el.lastElementChild.textContent = text;
}

function decodeSpectrum(buf) {
  const dv = new DataView(buf);
  const start = dv.getFloat64(4, true), stop = dv.getFloat64(12, true);
  const lo = dv.getFloat32(20, true), step = dv.getFloat32(24, true);
  const raw = new Uint8Array(buf, 28);
  const db = new Float32Array(raw.length);
  for (let i = 0; i < raw.length; i++) db[i] = lo + raw[i] * step;
  return { start, stop, db };
}

function onStatus(st) {
  onAir.update(st.active || []);
  const n = st.active ? st.active.length : 0;
  if (live.ws && live.ws.readyState === WebSocket.OPEN) setLink('up', st.paused ? 'Node transmitting' : n ? `${n} active` : 'Live');
  $('#brand-sub').textContent = st.profile || '';
}

