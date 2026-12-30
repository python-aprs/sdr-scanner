// The live socket: one per tab; spectrum only while Live is shown.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ---------- live socket (one per tab; spectrum only while Live is shown) ----------
const live = {
  ws: null,
  retry: 1000,
  rate: 2,
  listeners: new Set(),   // fn(kind, payload)
  /** Whether there is anything to stream to this user. */
  allowed: () => ['live.view', 'recordings.view', 'packets.view', 'ft8.view', 'data.view'].some(can),
  connect() {
    if (this.ws) return;
    if (!this.allowed()) { setLink('down', 'Private'); return; }
    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    setLink('busy', 'Connecting');
    const ws = new WebSocket(`${proto}//${location.host}${API}/live`);
    ws.binaryType = 'arraybuffer';
    this.ws = ws;
    ws.onopen = () => { this.retry = 1000; setLink('up', 'Live'); this.sendConfig(); };
    ws.onmessage = (ev) => {
      if (typeof ev.data === 'string') {
        let m; try { m = JSON.parse(ev.data); } catch (_) { return; }
        if (m.type === 'budget' && m.level !== state.budget) setBudget(m.level);
        if (m.type === 'status') { state.status = m; onStatus(m); if (m.budget && m.budget !== state.budget) setBudget(m.budget); }
        this.emit(m.type, m);
      } else {
        this.emit('spectrum', decodeSpectrum(ev.data));
      }
    };
    ws.onclose = () => {
      this.ws = null;
      // The server closes it when what this user may see changes (or their
      // session ends), and refuses it to those with nothing to stream:
      // check over HTTP rather than retrying forever.
      const again = (text) => {
        setLink('down', text);
        setTimeout(() => this.connect(), this.retry);
        this.retry = Math.min(this.retry * 2, 30000);
      };
      api('/auth/session').then((s) => {
        const key = (x) => (x ? `${x.username} ${x.permissions.join(' ')}` : '');
        if (key(s) !== key(state.session)) {
          state.session = s;
          setBudget(s.budget); renderWho(); renderTabs();
          loadChannels().then(route);
        }
        if (this.allowed()) again('Reconnecting');
        else { setLink('down', 'Private'); this.emit('private'); }
      }).catch(() => again('Offline'));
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
  // Someone changed the channel list: names, or what is watched.
  if (st.channels_rev !== state.channelsRev) {
    const first = state.channelsRev === undefined;
    state.channelsRev = st.channels_rev;
    if (!first) loadChannels().then(() => live.emit('channels'));
  }
  onAir.update(st.active || []);
  const n = st.active ? st.active.length : 0;
  if (live.ws && live.ws.readyState === WebSocket.OPEN) setLink('up', st.paused ? 'Node transmitting' : n ? `${n} active` : 'Live');
  $('#brand-sub').textContent = st.profile || '';
}

