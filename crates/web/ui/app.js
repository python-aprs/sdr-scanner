// Scanner web UI. Plain JavaScript, no build step: it talks only to /api/v1
// and the /api/v1/live WebSocket. Text from the server is always set with
// textContent, never parsed as HTML.
'use strict';

(() => {
  // ---------- small helpers ----------
  const $ = (sel, el = document) => el.querySelector(sel);

  /** Build an element: h('td', {class: 'x', onclick: fn}, 'text', child). */
  function h(tag, attrs, ...kids) {
    const el = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs || {})) {
      if (v === null || v === undefined || v === false) continue;
      if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
      else if (k === 'class') el.className = v;
      // CSSOM, not the style attribute: the CSP blocks inline style attributes.
      else if (k === 'style') el.style.cssText = v;
      else if (k === 'dataset') Object.assign(el.dataset, v);
      else if (v === true) el.setAttribute(k, '');
      else el.setAttribute(k, v);
    }
    for (const kid of kids.flat()) {
      if (kid === null || kid === undefined || kid === false) continue;
      el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
    }
    return el;
  }

  // replaceChildren() turns null into the text "null"; skip empty children
  // the way h() does.
  const fill = (el, ...kids) => el.replaceChildren(...kids.flat().filter((k) => k !== null && k !== undefined && k !== false));

  const MHZ = (hz, digits = 4) => (hz / 1e6).toFixed(digits);
  const fmtSecs = (s) => {
    if (s === null || s === undefined) return '';
    if (s < 60) return `${s.toFixed(s < 10 ? 1 : 0)} s`;
    const m = Math.floor(s / 60);
    return `${m}:${String(Math.floor(s % 60)).padStart(2, '0')}`;
  };
  const fmtUptime = (s) => {
    const d = Math.floor(s / 86400), hh = Math.floor((s % 86400) / 3600), mm = Math.floor((s % 3600) / 60);
    if (d) return `${d}d ${hh}h`;
    if (hh) return `${hh}h ${mm}m`;
    return `${mm}m ${Math.floor(s % 60)}s`;
  };
  const fmtCount = (n) => new Intl.NumberFormat().format(n);
  const fmtBytes = (n) => {
    if (n === null || n === undefined) return '–';
    const units = ['B', 'kB', 'MB', 'GB', 'TB'];
    let i = 0;
    while (n >= 1000 && i < units.length - 1) { n /= 1000; i++; }
    return `${n >= 100 || i === 0 ? Math.round(n) : n.toFixed(1)} ${units[i]}`;
  };
  const fmtDb = (v) => `${Math.round(v) || 0} dB`;
  const timeFmt = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  const hmFmt = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit' });
  const dayFmt = new Intl.DateTimeFormat(undefined, { weekday: 'short', year: 'numeric', month: 'short', day: 'numeric' });
  const dateTimeFmt = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });
  const nsDate = (ns) => new Date(ns / 1e6);
  function dayLabel(d) {
    const today = new Date();
    const y = new Date(today); y.setDate(today.getDate() - 1);
    if (d.toDateString() === today.toDateString()) return 'Today';
    if (d.toDateString() === y.toDateString()) return 'Yesterday';
    return dayFmt.format(d);
  }

  class ApiError extends Error {
    constructor(status, message) { super(message); this.status = status; }
  }

  // ---------- state ----------
  const state = {
    session: null,       // /api/v1/auth/session
    channels: [],        // /api/v1/channels
    status: null,        // latest status from the live socket
    view: null,
  };

  async function api(path, opts = {}) {
    const headers = { Accept: 'application/json' };
    const init = { method: opts.method || 'GET', headers, credentials: 'same-origin' };
    if (opts.body !== undefined) {
      headers['Content-Type'] = 'application/json';
      init.body = JSON.stringify(opts.body);
    }
    if (init.method !== 'GET' && state.session && state.session.csrf_token) {
      headers['X-CSRF-Token'] = state.session.csrf_token;
    }
    const r = await fetch(`/api/v1${path}`, init);
    if (r.status === 204) return null;
    let data = null;
    try { data = await r.json(); } catch (_) { /* empty body */ }
    if (!r.ok) throw new ApiError(r.status, (data && data.error) || `${r.status} ${r.statusText}`);
    return data;
  }

  const isAdmin = () => state.session && state.session.role === 'admin';
  const pub = () => (state.session && state.session.public) || { live: true, recordings: false, audio: false };
  const canRecordings = () => isAdmin() || pub().recordings;
  // Where visitors stand against the scanner's monthly data budget.
  const budgetSpent = () => !isAdmin() && state.budget === 'spent';
  const canAudio = () => isAdmin() || (pub().audio && !budgetSpent());
  const budgetBanner = h('div', { class: 'budget-banner', role: 'status', hidden: true });
  function setBudget(level) {
    const was = state.budget;
    state.budget = isAdmin() ? 'ok' : (level || 'ok');
    const resets = state.session && state.session.budget_resets_ns;
    const back = resets ? ` on ${dateTimeFmt.format(nsDate(resets))}` : ' next month';
    budgetBanner.hidden = state.budget === 'ok';
    budgetBanner.textContent = state.budget === 'spent'
      ? `This scanner has used its data allowance for visitors this month. Live audio, recordings and the spectrum are back${back}.`
      : 'This scanner is close to its monthly data allowance for visitors, so the spectrum updates once a second.';
    if (was !== undefined && was !== state.budget && state.view) route();
  }

  async function loadSession() {
    try { state.session = await api('/auth/session'); } catch (_) { state.session = null; }
    setBudget(state.session && state.session.budget);
    renderWho();
  }

  async function loadChannels() {
    try { state.channels = await api('/channels'); } catch (_) { state.channels = []; }
  }

  /** Lock out / prioritise a frequency (admin), then refresh the channel list. */
  async function editChannel(freqHz, body) {
    await api(`/channels/${Math.round(freqHz)}`, { method: 'PATCH', body });
    await loadChannels();
  }
  async function resetChannel(freqHz) {
    await api(`/channels/${Math.round(freqHz)}/override`, { method: 'DELETE' });
    await loadChannels();
  }

  /** A button that asks once more before doing something. */
  function confirmButton(label, really, action, cls = '') {
    const b = h('button', { type: 'button', class: cls });
    b.textContent = label;
    b.addEventListener('click', async (e) => {
      e.stopPropagation();
      if (b.dataset.confirm !== '1') {
        b.dataset.confirm = '1'; b.textContent = really;
        setTimeout(() => { if (b.isConnected) { b.dataset.confirm = ''; b.textContent = label; } }, 4000);
        return;
      }
      b.disabled = true;
      try { await action(); } catch (ex) { b.disabled = false; b.textContent = ex.message; }
    });
    return b;
  }

  /** The named channel a frequency belongs to, if any (within half a bandwidth). */
  function channelAt(hz) {
    let best = null, bestD = Infinity;
    for (const c of state.channels) {
      const d = Math.abs(c.freq_hz - hz);
      if (d <= Math.max(c.bandwidth_hz / 2, 3000) && d < bestD) { best = c; bestD = d; }
    }
    return best;
  }
  const kindLabel = {
    channel: 'Channel', repeater_output: 'Repeater output', repeater_input: 'Repeater input', grid: 'Grid', lockout: 'Lockout',
  };
  function channelName(hz) {
    const c = channelAt(hz);
    if (!c) return '';
    if (c.name) return c.kind === 'repeater_input' ? `${c.name} (input)` : c.name;
    return '';
  }

  function renderWho() {
    const who = $('#who');
    if (isAdmin()) {
      who.textContent = state.session.username;
      who.title = 'Signed in';
    } else {
      who.textContent = 'Log in';
      who.title = '';
    }
  }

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
    if (live.ws && live.ws.readyState === WebSocket.OPEN) setLink('up', n ? `${n} active` : 'Live');
    $('#brand-sub').textContent = st.profile || '';
  }

  // ---------- live listening ----------
  // Opus over /api/v1/audio, decoded with WebCodecs and scheduled on a Web
  // Audio clock with a short jitter buffer. See crates/web/src/audio.rs.
  //
  // The headphone button on an "On the air now" row cycles that channel
  // through pin (always heard), mute (never heard) and default. The mode
  // decides the rest: "selected" plays pins only, "best" the strongest
  // transmission that isn't muted (pins don't matter), "all" everything
  // that isn't muted. Pins, mutes and the mode belong to this tab
  // (sessionStorage), so other tabs and visitors keep their own.
  const LISTEN_KEY = 'scanner.listen';
  const MATCH_HZ = 3e3;   // a transmission within this of a pin or mute matches
  const listen = {
    supported: typeof AudioDecoder !== 'undefined' && typeof AudioContext !== 'undefined',
    mode: 'selected',       // selected | best | all
    prefs: new Map(),       // channel Hz -> 'pin' | 'mute'
    paused: false,          // the data allowance ran out
    muted: false,           // speaker button: nothing plays, whatever the mode
    ws: null,
    ctx: null,
    master: null,
    volume: 0.8,
    streams: new Map(),     // id -> {freq, decoder, next, started}
    tail: 0,                // audio clock time the last scheduled sound ends
    retry: 1000,
    listeners: new Set(),   // fn() on any change

    restore() {
      try {
        const v = JSON.parse(sessionStorage.getItem(LISTEN_KEY) || 'null');
        if (!v) return;
        if (['selected', 'best', 'all'].includes(v.mode)) this.mode = v.mode;
        for (const [list, kind] of [[v.pins, 'pin'], [v.mutes, 'mute']]) {
          for (const f of list || []) if (Number.isFinite(f)) this.prefs.set(f, kind);
        }
        if (Number.isFinite(v.volume)) this.volume = v.volume;
        this.muted = v.muted === true;
      } catch (_) { /* storage blocked or junk: start fresh */ }
    },
    save() {
      try {
        sessionStorage.setItem(LISTEN_KEY, JSON.stringify({ mode: this.mode, pins: this.list('pin'), mutes: this.list('mute'), volume: this.volume, muted: this.muted }));
      } catch (_) { /* storage blocked: this tab just forgets on reload */ }
    },
    list(kind) { return [...this.prefs].filter(([, v]) => v === kind).map(([f]) => f); },
    /** 'pin', 'mute' or 'default' for a channel. */
    pref(hz) {
      for (const [f, v] of this.prefs) if (Math.abs(f - hz) <= MATCH_HZ) return v;
      return 'default';
    },
    /** Whether anything could play: a mode that plays by itself, or a pin. */
    wants() { return this.mode !== 'selected' || this.list('pin').length > 0; },
    setMode(mode) { this.mode = mode; this.apply(); },
    /** Speaker button: silence everything (the server stops sending too). */
    toggleMute() {
      this.muted = !this.muted;
      if (this.master) this.master.gain.value = this.muted ? 0 : this.volume;
      if (this.muted) for (const id of [...this.streams.keys()]) this.end(id);
      this.apply();
    },
    /** Headphone button: default -> pin -> mute -> default. */
    cycle(hz) {
      const next = { default: 'pin', pin: 'mute', mute: 'default' }[this.pref(hz)];
      for (const f of [...this.prefs.keys()]) if (Math.abs(f - hz) <= MATCH_HZ) this.prefs.delete(f);
      if (next !== 'default') this.prefs.set(hz, next);
      this.apply();
    },
    apply() {
      this.save();
      if (this.wants() && canAudio() && this.supported) { this.unlock(); this.connect(); }
      this.send();
      this.changed();
    },
    /** Start (or resume) the audio clock. Browsers allow that only from a
     * click, so after a reload it waits for the first one. */
    unlock() {
      if (!this.ctx) {
        this.ctx = new AudioContext();
        this.master = this.ctx.createGain();
        this.master.gain.value = this.muted ? 0 : this.volume;
        this.master.connect(this.ctx.destination);
        this.ctx.onstatechange = () => this.changed();
      }
      if (this.ctx.state !== 'running') this.ctx.resume().catch(() => {});
    },
    suspended() { return !!this.ctx && this.ctx.state !== 'running' && this.wants() && !this.muted; },
    setVolume(v) { this.volume = v; if (this.master && !this.muted) this.master.gain.value = v; this.save(); },
    send() {
      if (this.ws && this.ws.readyState === WebSocket.OPEN) {
        this.ws.send(JSON.stringify({ type: 'listen', mode: this.muted ? 'off' : this.mode, pins: this.list('pin'), mutes: this.list('mute') }));
      }
    },
    connect() {
      if (this.ws || this.paused) return;
      const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
      const ws = new WebSocket(`${proto}//${location.host}/api/v1/audio`);
      ws.binaryType = 'arraybuffer';
      this.ws = ws;
      ws.onopen = () => { this.retry = 1000; this.send(); };
      ws.onmessage = (ev) => {
        if (typeof ev.data === 'string') {
          let m; try { m = JSON.parse(ev.data); } catch (_) { return; }
          if (m.type === 'start') this.start(m);
          else if (m.type === 'end') this.end(m.id);
          else if (m.type === 'budget') { this.paused = true; setBudget(m.level); }
        } else {
          const dv = new DataView(ev.data);
          const st = this.streams.get(dv.getUint32(4, true));
          if (!st || st.decoder.state !== 'configured') return;
          const seq = dv.getUint32(8, true);
          st.decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: seq * 40000, data: new Uint8Array(ev.data, 12) }));
        }
      };
      ws.onclose = () => {
        this.ws = null;
        for (const id of [...this.streams.keys()]) this.end(id);
        if (this.wants() && !this.paused) {
          setTimeout(() => { if (this.wants()) this.connect(); }, this.retry);
          this.retry = Math.min(this.retry * 2, 30000);
        }
      };
    },
    start(m) {
      const st = { freq: m.freq_hz, next: 0, decoder: null, started: Date.now() };
      st.decoder = new AudioDecoder({
        output: (data) => this.play(st, data),
        error: () => {},
      });
      st.decoder.configure({ codec: 'opus', sampleRate: 48000, numberOfChannels: 1 });
      this.streams.set(m.id, st);
      duck.start();
      this.changed();
    },
    end(id) {
      const st = this.streams.get(id);
      if (!st) return;
      this.streams.delete(id);
      if (!this.streams.size) duck.end();
      st.decoder.flush().catch(() => {}).finally(() => { try { st.decoder.close(); } catch (_) { /* closed */ } });
      this.changed();
    },
    play(st, data) {
      if (!this.ctx) { data.close(); return; }
      const n = data.numberOfFrames;
      const buf = this.ctx.createBuffer(1, n, data.sampleRate);
      data.copyTo(buf.getChannelData(0), { planeIndex: 0, format: 'f32-planar' });
      data.close();
      const now = this.ctx.currentTime;
      // Late (start, or a network hiccup): restart a quarter second ahead.
      if (st.next < now + 0.02) st.next = now + 0.25;
      const src = this.ctx.createBufferSource();
      src.buffer = buf;
      src.connect(this.master);
      src.start(st.next);
      st.next += buf.duration;
      this.tail = Math.max(this.tail, st.next);
    },
    /** Seconds of live audio still queued to play. */
    queued() { return this.ctx ? Math.max(0, this.tail - this.ctx.currentTime) : 0; },
    /** Whether live audio is actually reaching the speakers. */
    audible() { return !!this.ctx && this.ctx.state === 'running' && !this.muted; },
    playing() { return [...this.streams.values()].map((s) => s.freq); },
    isPlaying(hz) { return this.playing().some((f) => Math.abs(f - hz) <= MATCH_HZ); },
    changed() { for (const fn of this.listeners) fn(); },
  };
  listen.restore();
  // After a reload the audio clock waits for a click (autoplay rules).
  for (const ev of ['pointerdown', 'keydown']) {
    document.addEventListener(ev, () => { if (listen.ctx && listen.wants()) listen.unlock(); }, { capture: true });
  }

  const hpTitle = {
    default: 'Default: plays in Best and All. Click to pin',
    pin: 'Pinned: always plays. Click to mute',
    mute: 'Muted: never plays. Click for default',
  };
  function speakerButton() {
    return h('button', {
      type: 'button', class: `icon-btn speaker${listen.muted ? ' off' : ''}`, 'aria-pressed': String(listen.muted),
      title: listen.muted ? 'All audio muted. Click to unmute' : 'Mute all audio',
      'aria-label': 'Mute all', onclick: () => listen.toggleMute(),
    }, listen.muted ? '\u{1F507}' : '\u{1F50A}');
  }

  function listenControls() {
    const wrap = h('div', { class: 'controls listen' });
    function render() {
      if (budgetSpent() && pub().audio) { wrap.replaceChildren(h('span', { class: 'muted', title: 'The data allowance for visitors is used up this month' }, 'Listening paused')); return; }
      if (!canAudio()) { wrap.replaceChildren(h('span', { class: 'muted', title: 'Live audio is private on this scanner' }, 'Listening: log in')); return; }
      if (!listen.supported) { wrap.replaceChildren(h('span', { class: 'muted' }, 'This browser can’t play live audio')); return; }
      const titles = {
        selected: 'Only channels you pinned with their headphone button',
        best: 'One transmission at a time: the strongest that isn’t muted',
        all: 'Everything on the air that isn’t muted, mixed',
      };
      const seg = h('div', { class: 'seg', role: 'group', 'aria-label': 'Listen' },
        [['selected', 'Selected'], ['best', 'Best'], ['all', 'All']].map(([m, t]) =>
          h('button', { type: 'button', 'aria-pressed': String(listen.mode === m), title: titles[m],
            onclick: () => listen.setMode(m) }, t)));
      const vol = h('input', { type: 'range', min: '0', max: '1', step: '0.05', value: String(listen.volume), 'aria-label': 'Volume', class: 'vol' });
      vol.oninput = () => listen.setVolume(Number(vol.value));
      const speaker = speakerButton();
      fill(wrap, seg,
        listen.suspended() ? h('button', { type: 'button', class: 'mini', onclick: () => listen.unlock() }, 'Resume audio') : null,
        h('span', { class: 'spacer' }), speaker, vol);
    }
    render();
    listen.listeners.add(render);
    wrap.dispose = () => listen.listeners.delete(render);
    return wrap;
  }

  // ---------- on the air now ----------
  // Transmissions from the status, kept HANG_MS after they end so their
  // buttons can still be clicked, in the order they were first heard. A
  // pinned or muted channel keeps its row until it is set back to default.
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

  // ---------- player ----------
  // Play the small Opus copy where the browser can (all current ones,
  // Safari since 17), else the WAV.
  const playsOpus = (() => {
    try { return document.createElement('audio').canPlayType('audio/ogg; codecs=opus') !== ''; } catch (_) { return false; }
  })();
  const playUrl = (r) => (r.opus_path && playsOpus ? r.audio_url : r.wav_url);
  // The playlist is the list a recording was started from (newest first),
  // with a source saying which filters made it and how to fetch more of
  // it: "next" is newer (index - 1), "previous" older (index + 1).
  const AUTOPLAY_KEY = 'scanner.autoplay';
  const player = {
    list: [], index: -1,
    source: null,  // { label, title, more?: () => Promise<boolean>, hasMore?: () => bool }
    open: false,   // a recording is loaded (the bar can also be up for live audio alone)
    listeners: new Set(),   // fn(recording, list) when a recording is loaded
    /** `autoplay: false` loads the call paused (a link without play=1). */
    play(list, index, source, { autoplay = true } = {}) {
      this.list = list; this.index = index;
      if (source !== undefined) this.source = source || null;
      const r = list[index];
      if (!r) return;
      const audio = $('#audio');
      duck.release();
      audio.src = playUrl(r);
      if (autoplay) audio.play().catch(() => {});
      for (const fn of this.listeners) fn(r, list);
      this.open = true;
      liveBar.render();
      $('#player-freq').textContent = `${MHZ(r.freq_hz)} MHz`;
      const when = nsDate(r.start_ns);
      $('#player-meta').textContent = [r.channel || channelName(r.freq_hz), `${dayLabel(when)} ${timeFmt.format(when)}`, callLabel(r), r.tone && `Tone ${r.tone}`, r.dtmf && `DTMF ${r.dtmf}`, r.cw && `CW ${r.cw.text}`]
        .filter(Boolean).join(' · ');
      this.dur = r.audio_secs || 0;
      this.renderNav();
      this.renderTime();
      document.querySelectorAll('tr.playing, li.playing').forEach((el) => el.classList.remove('playing'));
      document.querySelectorAll(`[data-rec="${r.id}"]`).forEach((el) => el.classList.add('playing'));
    },
    /** d = +1 for newer, -1 for older; fetches more of the list at the old end. */
    async step(d) {
      let i = this.index - d;
      if (i >= this.list.length && this.source && this.source.hasMore && this.source.hasMore()) {
        const btn = $('#player-prev');
        btn.disabled = true;
        try { await this.source.more(); } catch (_) { /* stays put */ }
        i = this.index - d;
      }
      if (i >= 0 && i < this.list.length) this.play(this.list, i);
      else this.renderNav();
    },
    newer() { return Math.max(0, this.index); },
    older() { return Math.max(0, this.list.length - 1 - this.index); },
    /** Track n of total, counted from the oldest call in the list: going
     * back past 1 fetches older calls, which renumbers the same call. */
    renderNav() {
      const more = !!(this.source && this.source.hasMore && this.source.hasMore());
      const older = this.older(), newer = this.newer();
      const prev = $('#player-prev'), next = $('#player-next');
      prev.disabled = older === 0 && !more;
      next.disabled = newer === 0;
      prev.title = older ? 'Previous (older)' : more ? 'Previous: loads older calls' : 'No older calls';
      next.title = newer ? 'Next (newer)' : 'No newer calls';
      const track = $('#player-track');
      const n = this.list.length;
      track.textContent = n ? `${fmtCount(n - this.index)}/${fmtCount(n)}` : '';
      track.title = `${older} older and ${newer} newer in this list${more ? ', and more older ones to load' : ''}`;
      const src = $('#player-source');
      src.hidden = !this.source;
      if (this.source) {
        src.textContent = this.source.filtered ? `Filtered: ${this.source.label}` : this.source.label;
        src.title = this.source.title || `Previous and next follow: ${this.source.label}`;
      }
    },
    renderTime() {
      const audio = $('#audio');
      const dur = Number.isFinite(audio.duration) && audio.duration > 0 ? audio.duration : this.dur;
      const t = Math.min(audio.currentTime || 0, dur || Infinity);
      const seek = $('#player-seek');
      seek.max = String(dur || 0);
      if (!this.seeking) seek.value = String(t);
      seek.style.setProperty('--pct', `${dur ? (t / dur) * 100 : 0}%`);
      $('#player-time').textContent = `${clock(t)} / ${clock(dur)}`;
      const toggle = $('#player-toggle');
      const playing = !audio.paused && !audio.ended;
      if (toggle.dataset.icon !== (playing ? 'pause' : 'play')) {
        toggle.dataset.icon = playing ? 'pause' : 'play';
        toggle.replaceChildren(icon(toggle.dataset.icon, 22));
      }
      toggle.title = playing ? 'Pause' : 'Play';
      toggle.setAttribute('aria-label', toggle.title);
    },
    close() {
      const audio = $('#audio');
      duck.release();
      audio.pause(); audio.removeAttribute('src'); audio.load();
      this.open = false;
      liveBar.render();
    },
  };
  // Transport icons as inline SVG, so they share one size and weight
  // (the Unicode glyphs differ from font to font).
  const ICONS = {
    play: 'M8 5.5v13l11-6.5z',
    pause: 'M7 5h3.5v14H7zM13.5 5H17v14h-3.5z',
    prev: 'M6 5h2.5v14H6zM19 5.5v13L9.5 12z',
    next: 'M15.5 5H18v14h-2.5zM5 5.5v13l9.5-6.5z',
    volume: 'M4 9h4l5-4.5v15L8 15H4zM15.5 8.5a5 5 0 0 1 0 7l-1.2-1.2a3.3 3.3 0 0 0 0-4.6zM17.8 6.2a8.2 8.2 0 0 1 0 11.6l-1.2-1.2a6.5 6.5 0 0 0 0-9.2z',
  };
  // One icon size for the whole transport row; play/pause a little larger.
  function icon(name, size = 18) {
    const NS = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(NS, 'svg');
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('width', String(size)); svg.setAttribute('height', String(size));
    svg.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS(NS, 'path');
    path.setAttribute('d', ICONS[name]);
    path.setAttribute('fill', 'currentColor');
    svg.append(path);
    return svg;
  }
  $('#player-prev').replaceChildren(icon('prev'));
  $('#player-next').replaceChildren(icon('next'));
  $('#player-vol-icon').replaceChildren(icon('volume'));
  // The Autoplay knob carries the same icons: pause when off, play when on.
  function autoKnob() {
    $('#player-auto-knob').replaceChildren(icon($('#player-auto').checked ? 'play' : 'pause'));
  }

  /** m:ss for the player's clock. */
  function clock(secs) {
    const s = Math.max(0, Math.floor(secs || 0));
    return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
  }

  // A live transmission interrupts a recording: pause it while live audio
  // plays, and pick it up again RESUME_MS after the last of it is heard.
  // Pressing play (or picking another recording) meanwhile hands control
  // back to the person until the next transmission starts.
  const RESUME_MS = 2000;
  const duck = {
    held: false,      // we paused the recording and owe it a resume
    timer: null,
    start() {
      clearTimeout(this.timer); this.timer = null;
      const audio = $('#audio');
      if (player.open && !audio.paused && listen.audible()) {
        this.held = true;
        audio.pause();
      }
      liveBar.render();
    },
    end() {
      if (!this.held) return;
      clearTimeout(this.timer);
      this.timer = setTimeout(() => {
        this.timer = null;
        if (!this.held || listen.streams.size) return;
        this.held = false;
        $('#audio').play().catch(() => {});
        liveBar.render();
      }, listen.muted ? 0 : listen.queued() * 1000 + RESUME_MS);   // muting all hands straight back
      liveBar.render();
    },
    release() { this.held = false; clearTimeout(this.timer); this.timer = null; },
  };
  // A play we didn't start (the person pressed play) cancels the resume.
  $('#audio').addEventListener('play', () => { if (duck.held) { duck.release(); liveBar.render(); } });

  // The bar shows what is live while live audio plays, above the recording
  // if one is loaded, and stays up on its own for live audio alone. Each
  // call is a row like those in "On the air now" (headphone pin/mute,
  // mode badge, signal meter), kept and updated in place so a button
  // doesn't move under the pointer. The speaker mutes all live audio from
  // any tab; while muted it stays in the recording's controls to undo.
  const liveBar = {
    tick: null,
    rows: new Map(),   // stream id -> elements
    /** What the bar lists: the streams playing, or while live audio is
     * muted, what would be playing by this tab's mode, pins and mutes
     * (from the status, since the server sends no audio then). */
    calls() {
      if (!listen.muted) {
        return [...listen.streams.values()].sort((a, b) => a.started - b.started)
          .map((st) => ({ freq: st.freq, started: st.started, row: onAir.find(st.freq) }));
      }
      let rows = onAir.list().filter((r) => r.active && listen.pref(r.key) !== 'mute');
      if (listen.mode === 'selected') rows = rows.filter((r) => listen.pref(r.key) === 'pin');
      else if (listen.mode === 'best') rows = rows.sort((a, b) => (b.snr || 0) - (a.snr || 0)).slice(0, 1);
      return rows.map((r) => ({ freq: r.freq, started: null, row: r }));
    },
    row() {
      const e = {};
      e.hp = h('button', { type: 'button', class: 'icon-btn hp', onclick: () => listen.cycle(e.key) }, '\u{1F3A7}');
      e.dot = h('i', { class: 'air-dot on', 'aria-hidden': 'true' });
      e.freq = h('span', {});
      e.name = h('span', { class: 'n' });
      e.t = h('span', { class: 't' });
      e.mode = h('span', { class: 'badge mode' });
      e.bar = h('i', {});
      e.snr = h('div', { class: 'snr' }, e.bar);
      e.li = h('li', { class: 'on' },
        h('span', { class: 'f' }, e.hp, e.freq, e.dot), e.t,
        h('div', { class: 'info' }, e.name, e.mode), e.snr);
      return e;
    },
    update(e, st, now) {
      const r = st.row;
      const c = channelAt(st.freq);
      // Pin and mute the channel slot, as the Live page's rows do.
      e.key = r ? r.key : c && c.kind !== 'grid' ? c.freq_hz : st.freq;
      const pref = listen.pref(e.key);
      e.hp.className = `icon-btn hp ${pref}${listen.muted ? '' : ' live'}`;
      e.hp.textContent = pref === 'mute' ? '\u{1F507}' : '\u{1F3A7}';
      e.hp.title = hpTitle[pref];
      e.hp.setAttribute('aria-label', `Listen to ${MHZ(e.key, 4)}: ${pref === 'default' ? 'default' : pref === 'pin' ? 'pinned' : 'muted'}`);
      e.freq.textContent = MHZ(st.freq, 4);
      e.name.textContent = channelName(st.freq) || (c ? kindLabel[c.kind] : '');
      const snr = r && r.active && r.snr !== null ? r.snr : null;
      const secs = st.started !== null ? (now - st.started) / 1000 : r && r.secs;
      e.t.textContent = [snr !== null && snr > 0 ? fmtDb(snr) : null, secs != null ? fmtSecs(secs) : null].filter(Boolean).join(' · ');
      const m = (r && r.mode) || (c && c.mode);
      e.mode.textContent = m ? (modeLabel[m] || m.toUpperCase()) : '';
      e.mode.hidden = !m;
      e.bar.style.width = `${(Math.max(0, Math.min(40, snr || 0)) / 40) * 100}%`;
      e.snr.title = snr === null ? '' : `${snr.toFixed(1)} dB SNR`;
    },
    render() {
      const bar = $('#player'), box = $('#player-live'), list = $('#player-calls');
      const calls = this.calls();
      const live = calls.length > 0;
      bar.hidden = !(player.open || live);
      bar.classList.toggle('no-rec', !player.open);
      bar.classList.toggle('ducked', duck.held);
      const note = $('#player-note');
      note.hidden = !duck.held;
      note.textContent = duck.timer ? 'Resuming playback' : 'Playback disabled while streaming';
      document.body.classList.toggle('has-player', !bar.hidden);
      document.body.classList.toggle('has-live', live && player.open);
      // With nothing on the air, unmute sits with the recording instead.
      const unmute = $('#player-unmute');
      unmute.hidden = !(listen.muted && player.open && !live);
      if (!unmute.hidden) unmute.replaceChildren(this.muteButton());
      if (live && !this.tick) this.tick = setInterval(() => this.render(), 1000);
      if (!live && this.tick) { clearInterval(this.tick); this.tick = null; }
      box.hidden = !live;
      if (!live) { this.rows.clear(); list.replaceChildren(); return; }
      const now = Date.now();
      // Rows are keyed by channel so they survive muting and unmuting.
      const keyed = new Map();
      for (const c of calls) {
        const ch = channelAt(c.freq);
        keyed.set(c.row ? c.row.key : ch && ch.kind !== 'grid' ? ch.freq_hz : c.freq, c);
      }
      for (const k of [...this.rows.keys()]) if (!keyed.has(k)) { this.rows.get(k).li.remove(); this.rows.delete(k); }
      let prev = null;
      for (const [k, c] of keyed) {
        let e = this.rows.get(k);
        if (!e) { e = this.row(); this.rows.set(k, e); }
        this.update(e, c, now);
        if (prev ? prev.li.nextSibling !== e.li : list.firstChild !== e.li) {
          if (prev) prev.li.after(e.li); else list.prepend(e.li);
        }
        prev = e;
      }
      fill($('#player-live-head'),
        h('span', { class: 'live-tag', title: 'Live audio playing' }, 'Live'),
        h('span', { class: 'spacer' }),
        listen.audible() || listen.muted ? null : h('button', { type: 'button', class: 'mini', onclick: () => listen.unlock() }, 'Resume audio'),
        this.muteButton());
    },
    muteButton() {
      return h('button', {
        type: 'button', class: `mini live-mute${listen.muted ? ' off' : ''}`, 'aria-pressed': String(listen.muted),
        title: listen.muted ? 'Live audio is muted in this tab' : 'Silence live audio in this tab; the recording resumes',
        onclick: () => listen.toggleMute(),
      }, listen.muted ? '\u{1F507} Unmute live' : '\u{1F50A} Mute live');
    },
  };
  listen.listeners.add(() => liveBar.render());
  live.listeners.add((kind) => { if (kind === 'status' && (listen.streams.size || listen.muted || liveBar.rows.size)) liveBar.render(); });
  $('#player-prev').onclick = () => player.step(-1);
  $('#player-next').onclick = () => player.step(1);
  $('#player-close').onclick = () => player.close();
  $('#player-toggle').onclick = () => {
    const audio = $('#audio');
    if (audio.paused || audio.ended) audio.play().catch(() => {}); else audio.pause();
  };
  {
    const seek = $('#player-seek');
    seek.addEventListener('input', () => { player.seeking = true; $('#audio').currentTime = Number(seek.value); player.renderTime(); });
    seek.addEventListener('change', () => { player.seeking = false; });
    seek.addEventListener('pointerup', () => { player.seeking = false; });
    for (const ev of ['timeupdate', 'durationchange', 'play', 'pause', 'ended', 'loadedmetadata']) {
      $('#audio').addEventListener(ev, () => player.renderTime());
    }
    // Autoplay: when a call ends, play the next (newer) one. Remembered.
    const auto = $('#player-auto');
    try { auto.checked = localStorage.getItem(AUTOPLAY_KEY) === '1'; } catch (_) { /* storage blocked */ }
    autoKnob();
    auto.addEventListener('change', autoKnob);
    auto.addEventListener('change', () => { try { localStorage.setItem(AUTOPLAY_KEY, auto.checked ? '1' : '0'); } catch (_) { /* storage blocked */ } });
    // Recording volume, separate from live audio's. Remembered.
    const vol = $('#player-vol');
    try { const v = parseFloat(localStorage.getItem('scanner.playerVolume')); if (Number.isFinite(v)) vol.value = String(v); } catch (_) { /* storage blocked */ }
    const setVol = () => {
      $('#audio').volume = Number(vol.value);
      vol.style.setProperty('--pct', `${Number(vol.value) * 100}%`);
    };
    setVol();
    vol.addEventListener('input', () => { setVol(); try { localStorage.setItem('scanner.playerVolume', vol.value); } catch (_) { /* storage blocked */ } });
  }
  $('#audio').addEventListener('ended', () => { if ($('#player-auto').checked) player.step(1); });

  function playButton(list, index, source) {
    return h('button', { type: 'button', class: 'icon-btn', title: 'Play', 'aria-label': 'Play', onclick: (e) => { e.stopPropagation(); player.play(list, index, source); } }, '▶');
  }

  // ---------- views ----------
  let cleanup = null;
  const view = () => $('#view');

  // Each list page's filters and selection (its URL query), kept for this
  // tab so going back to the page from another one finds it as it was left.
  const TAB_KEY = 'scanner.tabs';
  const KEPT = ['recordings', 'packets'];
  const tabState = (() => { try { return JSON.parse(sessionStorage.getItem(TAB_KEY) || '{}') || {}; } catch (_) { return {}; } })();
  function keepQuery(name, query) {
    const q = new URLSearchParams(query);
    q.delete('play');   // a link's autoplay happens once
    tabState[name] = q.toString();
    try { sessionStorage.setItem(TAB_KEY, JSON.stringify(tabState)); } catch (_) { /* storage blocked */ }
  }
  /** Change a page's URL query without reloading the page, and keep it. */
  function setQuery(name, params) {
    const qs = params.toString();
    history.replaceState(null, '', `#/${name}${qs ? '?' + qs : ''}`);
    keepQuery(name, qs);
  }
  /** Clear a page's filters: forget what was kept and load it bare. */
  function clearQuery(name) {
    keepQuery(name, '');
    location.hash = `#/${name}`;
  }

  function route() {
    const hash = location.hash.replace(/^#\/?/, '') || 'live';
    const [name, query] = hash.split('?');
    // A bare page link (a tab) comes back to that page's last filters.
    if (KEPT.includes(name) && query === undefined && tabState[name]) {
      location.replace(`#/${name}?${tabState[name]}`);
      return;
    }
    if (KEPT.includes(name)) keepQuery(name, query || '');
    const params = new URLSearchParams(query || '');
    const views = { live: viewLive, recordings: viewRecordings, packets: viewPackets, ft8: viewFt8, channels: viewChannels, admin: viewAdmin };
    const fn = views[name] || viewLive;
    state.view = views[name] ? name : 'live';
    document.querySelectorAll('.tabs a').forEach((a) => {
      if (a.dataset.view === state.view) a.setAttribute('aria-current', 'page');
      else a.removeAttribute('aria-current');
    });
    if (cleanup) { cleanup(); cleanup = null; }
    view().replaceChildren();
    cleanup = fn(view(), params) || null;
    live.sendConfig();
  }

  function notice(title, text, action) {
    return h('div', { class: 'notice' }, h('strong', {}, title), h('p', {}, text), action || null);
  }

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
  const WF_KEY = 'scanner.waterfall';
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

    root.append(
      stats,
      h('div', { class: 'grid live-grid' },
        h('section', { class: 'panel' },
          h('div', { class: 'panel-head' },
            h('h2', {}, 'Spectrum'), h('span', { class: 'muted', id: 'span-label' }), h('span', { class: 'spacer' }),
            h('div', { class: 'controls' }, h('label', {}, 'Range', rangeSel), h('label', {}, 'Rate', rateSel))),
          scope),
        h('div', { class: 'grid' },
          h('section', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'On the air now'), h('span', { class: 'spacer' }), listenCtl), activeList),
          recentPanel)));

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
        const full = `${MHZ(a.freq_hz, 3)}${c && c.name ? ' ' + c.name : ''}`;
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
      if (!frame || !canRecordings()) return;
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
      if (st.recorded !== lastRecorded) { lastRecorded = st.recorded; loadRecent(); }
      if (frame) drawSpectrum();
    }

    // --- on the air now: one row per channel, kept and updated in place so
    // a button doesn't vanish under the pointer between status updates ---
    const rowEls = new Map();   // onAir row -> elements
    const quiet = h('li', { class: 'empty' }, 'Quiet. Nothing on the air right now.');
    function makeRow(r) {
      const e = {};
      e.hp = canAudio() && listen.supported
        ? h('button', { type: 'button', class: 'icon-btn hp', onclick: () => listen.cycle(r.key) }, '\u{1F3A7}')
        : null;
      e.dot = h('i', { class: 'air-dot', 'aria-hidden': 'true' });
      // The frequency opens this channel's recordings, where they're visible.
      e.freq = canRecordings()
        ? h('a', { class: 'freq-link', href: `#/recordings?freq=${MHZ(r.key, 4)}`, title: 'Recordings on this channel' })
        : h('span', {});
      e.name = h('a', { class: 'n', href: `#/channels?freq=${MHZ(r.key, 4)}` });
      e.t = h('span', { class: 't' });
      e.mode = h('span', { class: 'badge mode' });
      e.info = h('div', { class: 'info' }, e.name, h('span', { class: 'spacer' }),
        isAdmin() ? confirmButton('Lock out', 'Sure?', () => editChannel(r.key, { locked_out: true }), 'mini danger lock-btn') : null,
        e.mode);
      e.bar = h('i', {});
      e.snr = h('div', { class: 'snr' }, e.bar);
      e.li = h('li', {},
        h('span', { class: 'f' }, e.hp, e.freq, e.dot), e.t, e.info, e.snr);
      return e;
    }
    function updateRow(e, r, now) {
      const c = channelAt(r.key);
      const pref = listen.pref(r.key);
      const hanging = !r.active && r.last !== null;
      e.li.className = r.active ? 'on' : hanging ? 'hanging' : 'idle';
      if (e.hp) {
        e.hp.className = `icon-btn hp ${pref}${listen.isPlaying(r.freq) ? ' live' : ''}`;
        e.hp.textContent = pref === 'mute' ? '\u{1F507}' : '\u{1F3A7}';
        e.hp.title = hpTitle[pref];
        e.hp.setAttribute('aria-label', `Listen to ${MHZ(r.key, 4)}: ${pref === 'default' ? 'default' : pref === 'pin' ? 'pinned' : 'muted'}`);
      }
      e.dot.className = `air-dot ${r.active ? 'on' : hanging ? 'hang' : 'idle'}`;
      e.dot.title = r.active ? 'Receiving now' : hanging ? 'Signal ended' : 'Not heard yet';
      e.freq.textContent = MHZ(r.active ? r.freq : r.key, 4);
      e.name.textContent = c && c.name ? c.name : (c ? kindLabel[c.kind] : '');
      e.name.title = e.name.textContent ? `${e.name.textContent}: show in Channels` : '';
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
      if (!canRecordings()) {
        recentBody.replaceChildren(h('div', { class: 'empty' }, isAdmin() ? '' : 'Recordings are private on this scanner. Log in to see them.'));
        return;
      }
      try {
        const res = await api('/recordings?limit=8');
        const items = res.items;
        recentBody.replaceChildren(items.length ? h('ul', { class: 'rec-list' }, items.map((r, i) => {
          const when = nsDate(r.start_ns);
          return h('li', { dataset: { rec: r.id } },
            canAudio() ? playButton(items, i, { label: 'Latest recordings', title: 'Previous and next follow the latest recordings on the Live page' }) : null,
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
      const t = h('a', { class: 'toast', href: '#/packets', title: 'All packets' },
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

  /**
   * Run `fn` when the recorder stores new rows of `kind` (`recordings`,
   * `packets`), as the live socket says: at most every 2 s, and not while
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
  const FREQ_STEPS = [0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2];
  const mdFmt = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });

  /** Points the timelines ask for: enough for a busy week of nets. The
   * server runs calls on one frequency together when they're closer than a
   * pixel or two apart, so a long window still comes back small. */
  const TIMELINE_LIMIT = 20000;

  /**
   * Timeline rows kept in the browser (IndexedDB), one entry per page and
   * set of filters, so opening Recordings or Packets again asks the server
   * only for what's new. Rows are `[id, freq_hz, start_ms, secs]`, newest
   * first, unmerged; `from` is the start of the time they cover in full,
   * `cursor` where the next request starts (the server says: before it,
   * every row is final). Rows at or after the cursor are replaced by each
   * fetch, so late tags and calls that were still going show up. Without
   * IndexedDB (a private window, blocked storage) entries last as long as
   * the tab.
   */
  const tlCache = {
    VERSION: 1,
    /** A full fetch at least this often, for rows deleted or expired since. */
    MAX_AGE: 12 * 3600e3,
    /** Entries kept, least recently used dropped first. */
    MAX_ENTRIES: 12,
    mem: new Map(),
    db: null,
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
    async forget(path, id) {
      const all = await this.tx('readonly', (s) => s.getAll()) || [...this.mem.values()];
      for (const e of all) {
        if (!e.key.startsWith(`${path}?`)) continue;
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
   * up: calls as horizontal lines, packets as dots. Hover for details, click
   * to pick one (a merged run of calls zooms in on it), drag across to
   * narrow the page to that time range.
   *
   * `o`: `params` (the page's URL query), `page` (its hash route), `path`
   * (the API route), `query(params)` (the API filters), `noun` ([one,
   * many]), `label` (canvas aria-label), `hint` (idle header text),
   * `onPick(id)`, optional `selectedId()` and `describe(item)` (more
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
    let view = null;         // {t0, t1, f0, f1}
    let hoverId = null, drag = null;

    function css(name) { return getComputedStyle(document.documentElement).getPropertyValue(name).trim(); }
    const selectedId = () => (o.selectedId ? o.selectedId() : null);

    function computeView() {
      const now = Date.now();
      const since = defaultSince !== null ? defaultSince : new Date(params.get('since')).getTime();
      const until = params.get('until') ? new Date(params.get('until')).getTime() : NaN;
      let t0 = Infinity, t1 = -Infinity, f0 = Infinity, f1 = -Infinity;
      for (const [, f, s, secs] of spans) {
        t0 = Math.min(t0, s); t1 = Math.max(t1, s + secs * 1000);
        f0 = Math.min(f0, f); f1 = Math.max(f1, f);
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
        f0 = Math.min(f0, fq * 1e6 - tol); f1 = Math.max(f1, fq * 1e6 + tol);
      }
      const span = Math.max(f1 - f0, 25e3);
      const mid = (f0 + f1) / 2;
      f0 = mid - span * 0.56; f1 = mid + span * 0.56;
      view = { t0, t1, f0, f1 };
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
    const yOf = (f, H) => PAD.t + (1 - (f - view.f0) / (view.f1 - view.f0)) * (H - PAD.t - PAD.b);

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
      const fSpanMhz = (view.f1 - view.f0) / 1e6;
      const fStep = FREQ_STEPS.find((s) => (fSpanMhz / s) <= Math.max(2, plotH / 36)) || 5;
      const fDigits = Math.max(1, (String(fStep).split('.')[1] || '').length);
      ctx.textAlign = 'right'; ctx.textBaseline = 'middle';
      for (let k = Math.ceil(view.f0 / 1e6 / fStep); k * fStep <= view.f1 / 1e6; k++) {
        const m = k * fStep;
        const y = Math.round(yOf(m * 1e6, H)) + 0.5;
        ctx.strokeStyle = grid; ctx.beginPath(); ctx.moveTo(PAD.l, y); ctx.lineTo(W - PAD.r, y); ctx.stroke();
        ctx.fillStyle = muted; ctx.fillText(m.toFixed(fDigits), PAD.l - 8, y);
      }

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
        ctx.strokeStyle = grid; ctx.beginPath(); ctx.moveTo(x, PAD.t); ctx.lineTo(x, H - PAD.b); ctx.stroke();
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
    async function rows(since, until, cached) {
      const filters = o.query(params);
      filters.delete('since'); filters.delete('until');
      filters.sort();
      const key = `${o.path}?${filters}`;
      const ask = (from, to) => {
        const q = new URLSearchParams(filters);
        q.set('limit', String(TIMELINE_LIMIT));
        if (Number.isFinite(from)) q.set('since', String(from / 1000));
        if (!isNaN(to)) q.set('until', String(to / 1000));
        return api(`${o.path}?${q}`);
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
            show(await rows(since, until, spans.length ? null : show));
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
        return tlCache.forget(o.path, id);
      },
      dispose() { ro.disconnect(); audio.removeEventListener('play', draw); scheme.removeEventListener('change', draw); },
    };
  }

  // ----- Recordings -----
  /** "Copy link" for a list page's filter panel, shown while the page has
   * filters or a selection. With a selected recording, "autoplay" adds
   * play=1 so the link starts playing it. */
  function copyLinkControl(name, params, { autoplayOption = false } = {}) {
    const btn = h('button', { type: 'button', title: 'Copy a link to this page with its filters and selection' }, 'Copy link');
    const auto = h('input', { type: 'checkbox' });
    const autoLabel = autoplayOption ? h('label', { class: 'check', title: 'The link plays the selected recording when opened' }, auto, 'Autoplay') : null;
    const el = h('span', { class: 'copy-link' }, btn, autoLabel);
    btn.onclick = async () => {
      const q = new URLSearchParams(params);
      q.delete('play');
      if (autoplayOption && auto.checked && q.get('id')) q.set('play', '1');
      const url = `${location.origin}${location.pathname}#/${name}?${q}`;
      try { await navigator.clipboard.writeText(url); btn.textContent = 'Copied'; } catch (_) { btn.textContent = 'Copy failed'; }
      setTimeout(() => { btn.textContent = 'Copy link'; }, 1500);
    };
    const update = () => {
      el.hidden = [...params.keys()].filter((k) => k !== 'play').length === 0;
      if (autoLabel) autoLabel.hidden = !params.get('id');
    };
    update();
    return { el, update };
  }

  function viewRecordings(root, params) {
    root.append(h('div', { class: 'page-title' }, h('h1', {}, 'Recordings'), h('span', { class: 'muted', id: 'rec-count' })));
    if (!canRecordings()) {
      root.append(notice('Recordings are private', 'The operator hasn’t made recordings public on this scanner.', h('a', { href: '#/admin' }, 'Log in')));
      return null;
    }
    const named = state.channels.filter((c) => c.name).sort((a, b) => a.freq_hz - b.freq_hz);
    const freq = h('input', { type: 'number', step: '0.0025', min: '0', placeholder: '146.5200', value: params.get('freq') || '' });
    const tol = h('select', {}, [['0.005', '±5 kHz'], ['0.0125', '±12.5 kHz'], ['0.1', '±100 kHz'], ['1', '±1 MHz']]
      .map(([v, t]) => h('option', { value: v, selected: (params.get('tol') || '0.005') === v }, t)));
    const chan = h('select', {}, h('option', { value: '' }, 'Any channel'),
      named.map((c) => h('option', { value: MHZ(c.freq_hz, 4) }, `${MHZ(c.freq_hz, 4)} ${c.name}${c.kind === 'repeater_input' ? ' (input)' : ''}`)));
    chan.value = params.get('freq') || '';
    chan.onchange = () => { freq.value = chan.value; apply(); };
    const since = h('input', { type: 'datetime-local', value: params.get('since') || '' });
    const minSecs = h('input', { type: 'number', min: '0', step: '0.5', placeholder: '0', value: params.get('min') || '', style: 'width:80px' });
    const tone = h('input', { type: 'text', placeholder: '100.0 or D023N', value: params.get('tone') || '', style: 'width:120px', 'aria-label': 'Tone' });
    const dtmf = h('input', { type: 'text', placeholder: 'digits or any', value: params.get('dtmf') || '', style: 'width:110px', 'aria-label': 'DTMF digits' });
    const cw = h('input', { type: 'text', placeholder: 'text or any', value: params.get('cw') || '', style: 'width:110px', 'aria-label': 'CW (Morse) text' });
    const tg = h('input', { type: 'number', min: '0', placeholder: '91', value: params.get('tg') || '', style: 'width:100px', 'aria-label': 'Talkgroup or called radio id' });
    const radio = h('input', { type: 'number', min: '0', placeholder: '3171501', value: params.get('radio') || '', style: 'width:110px', 'aria-label': 'Calling radio id' });
    const callsign = h('input', { type: 'text', placeholder: 'KF7HVM', value: params.get('call') || '', style: 'width:100px', 'aria-label': 'Calling callsign' });
    const starredOnly = h('input', { type: 'checkbox', checked: params.get('starred') === '1' });
    const copy = copyLinkControl('recordings', params, { autoplayOption: canAudio() });
    const form = h('form', { class: 'filters', onsubmit: (e) => { e.preventDefault(); apply(); } },
      h('label', {}, 'Channel', chan),
      h('label', {}, 'Frequency (MHz)', freq),
      h('label', {}, 'Within', tol),
      h('label', {}, 'Since', since),
      h('label', {}, 'Min length (s)', minSecs),
      h('label', {}, 'Tone', tone),
      h('label', {}, 'DTMF', dtmf),
      h('label', { title: 'Text keyed in Morse, such as a repeater ID' }, 'CW', cw),
      h('label', { title: 'DMR talkgroup, or the radio a private call went to' }, 'Talkgroup', tg),
      h('label', { title: 'DMR radio id that made the call' }, 'Radio ID', radio),
      h('label', { title: 'Callsign that made the call: System Fusion, D-STAR, or DMR by the radio ids registered to it' }, 'Callsign', callsign),
      h('label', { class: 'check', title: 'Starred recordings are kept when old ones are deleted for space' }, starredOnly, 'Starred only'),
      h('button', { type: 'submit', class: 'primary' }, 'Search'),
      h('button', { type: 'button', onclick: () => clearQuery('recordings') }, 'Clear'),
      copy.el);
    const tbody = h('tbody');
    const table = h('table', {},
      h('thead', {}, h('tr', {}, h('th', {}, ''), h('th', { title: 'Starred recordings are kept when old ones are deleted for space' }, '★'), h('th', {}, 'Time'), h('th', {}, 'Frequency'), h('th', {}, 'Channel'), h('th', {}, 'Tone'), h('th', {}, 'DTMF'), h('th', { class: 'num' }, 'Length'), h('th', { class: 'num' }, 'Peak SNR'), h('th', {}, ''))),
      tbody);
    const more = h('button', { type: 'button' }, 'Load older');
    const status = h('div', { class: 'empty', hidden: true });
    const timeline = timelinePanel({
      params, page: 'recordings', path: '/recordings/timeline', query: recordingQuery,
      noun: ['call', 'calls'], label: 'Timeline of recordings, time across and frequency up',
      hint: canAudio() ? 'Hover a call for details, click to play' : 'Hover a call for details',
      onPick: pick,
      selectedId: () => selId,
      // Stars change, so a starred-only chart isn't cached.
      uncached: (p) => p.get('starred') === '1',
    });
    // From a waterfall click: the call nearest that time is picked out.
    const at = Number(params.get('at'));
    let atDone = !(at > 0);
    // The selected call: the one playing from this list, a linked one
    // (id=), or the one nearest a waterfall click (at=). Kept in the URL.
    let selId = Number(params.get('id')) || null;
    const linkPlay = params.get('play') === '1';
    root.append(
      h('section', { class: 'panel' }, h('div', { class: 'panel-body' }, form)),
      h('div', { style: 'height:16px' }),
      timeline.el,
      h('section', { class: 'panel' }, h('div', { class: 'table-wrap' }, table), status, h('div', { class: 'more' }, more)));

    function apply() {
      const p = new URLSearchParams();
      if (freq.value) { p.set('freq', freq.value); p.set('tol', tol.value); }
      if (since.value) p.set('since', since.value);
      if (minSecs.value) p.set('min', minSecs.value);
      if (tone.value.trim()) p.set('tone', tone.value.trim().toUpperCase());
      if (dtmf.value.trim()) p.set('dtmf', dtmf.value.trim().toUpperCase());
      if (cw.value.trim()) p.set('cw', cw.value.trim().toUpperCase());
      if (tg.value) p.set('tg', tg.value);
      if (radio.value) p.set('radio', radio.value);
      if (callsign.value.trim()) p.set('call', callsign.value.trim().toUpperCase());
      if (starredOnly.checked) p.set('starred', '1');
      if (since.value && params.get('until')) p.set('until', params.get('until'));
      location.hash = `#/recordings${p.toString() ? '?' + p : ''}`;
    }

    const items = [];
    let next = null, lastDay = null;
    // What previous/next in the player follow when a call is played here.
    const source = {
      label: recordingFilterLabel(params),
      filtered: recordingFilterLabel(params) !== 'All recordings',
      title: `Previous and next follow the Recordings list: ${recordingFilterLabel(params, true)}`,
      hasMore: () => next !== null,
      more: () => load(),
    };
    // Where fetching only what's new starts (Unix ms, from the server).
    let cursor = null;
    const recDay = (r) => dayLabel(nsDate(r.start_ns));
    const dayRow = (day) => h('tr', { class: 'day' }, h('td', { colspan: 10 }, day));
    function rowEl(r) {
      const when = nsDate(r.start_ns);
      // Rows can be deleted or added, so look the index up when clicked.
      const play = () => player.play(items, items.indexOf(r), source);
      const tr = h('tr', { dataset: { rec: r.id }, class: `${canAudio() ? 'clickable' : ''}${r.id === selId ? ' selected' : ''}`, onclick: canAudio() ? play : () => select(r.id) },
        h('td', {}, canAudio() ? h('button', { type: 'button', class: 'icon-btn', title: 'Play', 'aria-label': 'Play', onclick: (e) => { e.stopPropagation(); play(); } }, '▶') : null),
        h('td', { class: 'star-cell' }, starControl(r)),
        h('td', { class: 'mono' }, timeFmt.format(when)),
        h('td', { class: 'mono' }, MHZ(r.freq_hz, 4)),
        h('td', { class: 'grow' }, r.channel || channelName(r.freq_hz) || h('span', { class: 'muted' }, kindLabel[r.origin] || r.origin),
          r.mode === 'usb' || r.mode === 'lsb' ? h('div', { class: 'muted call', title: 'Single sideband: the frequency is the suppressed carrier' }, r.mode.toUpperCase()) : null,
          r.cw ? h('div', { class: 'muted call cw', title: cwTitle(r.cw) }, `CW ${r.cw.text}`) : null,
          callLabel(r) ? h('div', { class: 'muted call', title: callTitle(r) }, callLabel(r)) : null),
        h('td', { class: 'mono', title: r.tone ? (r.tone.startsWith('D') ? 'DCS code' : 'CTCSS tone (Hz)') : '' }, r.tone || ''),
        h('td', { class: 'mono dtmf', title: r.dtmf ? 'DTMF digits heard' : '' }, r.dtmf || ''),
        h('td', { class: 'num mono' }, fmtSecs(r.audio_secs)),
        h('td', { class: 'num mono' }, r.peak_snr_db === null ? '' : fmtDb(r.peak_snr_db)),
        h('td', { class: 'actions' },
          canAudio() ? h('a', { href: r.wav_url, download: '', onclick: (e) => e.stopPropagation(), title: 'Download WAV' }, 'WAV') : null,
          canAudio() && r.amb_bytes ? h('a', { href: `/api/v1/recordings/${r.id}/audio?format=amb`, download: '', onclick: (e) => e.stopPropagation(), title: 'Download the raw AMBE voice frames (.amb, as dsd writes them)' }, 'AMB') : null,
          isAdmin() ? confirmButton('Delete', 'Delete?', () => removeRecording(r, tr), 'mini danger') : null));
      return tr;
    }
    const trOf = (r) => tbody.querySelector(`[data-rec="${r.id}"]`);
    function showCount() {
      $('#rec-count').textContent = `${fmtCount(items.length)}${next !== null ? '+' : ''} shown`;
      status.hidden = items.length > 0;
      status.textContent = 'No recordings match.';
    }
    function markPlaying() {
      if (player.list.length && player.open) {
        const cur = player.list[player.index];
        if (cur) document.querySelectorAll(`[data-rec="${cur.id}"]`).forEach((el) => el.classList.add('playing'));
        if (player.list === items) player.renderNav();
      }
    }
    async function load() {
      if (more.disabled) return;
      const q = recordingQuery(params);
      q.set('limit', '100');
      if (next !== null) q.set('before_id', String(next));
      more.disabled = true;
      try {
        const res = await api(`/recordings?${q}`);
        if (cursor === null) cursor = res.cursor;
        const start = items.length;
        items.push(...res.items);
        for (let i = start; i < items.length; i++) {
          const r = items[i];
          const day = recDay(r);
          if (day !== lastDay) { lastDay = day; tbody.append(dayRow(day)); }
          tbody.append(rowEl(r));
        }
        next = res.items.length === 100 ? res.next_before_id : null;
        more.hidden = next === null;
        showCount();
        markPlaying();
        if (!atDone) { atDone = true; pickNearest(); }
        if (!linked) { linked = true; openLinked(); }
      } catch (e) {
        status.hidden = false; status.textContent = e.message;
      } finally { more.disabled = false; }
    }

    /** A recording that just came in: into the table where its start
     * time puts it, under its day. */
    function insertRow(r) {
      let i = items.findIndex((x) => x.start_ns < r.start_ns || (x.start_ns === r.start_ns && x.id < r.id));
      if (i < 0) {
        // Older than everything shown: "Load older" brings it if there's more.
        if (next !== null) return;
        i = items.length;
      }
      const prev = items[i - 1], after = items[i], day = recDay(r);
      const tr = rowEl(r);
      if (prev && recDay(prev) === day) trOf(prev).after(tr);
      else if (after && recDay(after) === day) trOf(after).before(tr);
      else {
        // A day of its own: before the next day's heading, or at the end.
        const head = dayRow(day);
        if (after) trOf(after).previousElementSibling.before(head, tr);
        else { tbody.append(head, tr); lastDay = day; }
      }
      items.splice(i, 0, r);
      if (player.list === items && player.open) {
        if (player.index >= i) player.index += 1;
        player.renderNav();   // the track total grows
      }
      tr.classList.add('fresh');
    }

    /** What has come in since the table was loaded (or last updated). */
    async function loadNew() {
      if (cursor === null) return;
      const q = recordingQuery(params);
      const since = q.has('since') ? Number(q.get('since')) * 1000 : -Infinity;
      q.set('since', String(Math.max(cursor, since) / 1000));
      q.set('limit', '1000');
      try {
        const res = await api(`/recordings?${q}`);
        cursor = Math.max(cursor, res.cursor);
        const have = new Set(items.map((r) => r.id));
        for (const r of res.items.reverse()) if (!have.has(r.id)) insertRow(r);
        showCount();
        markPlaying();
      } catch (_) { /* try again with the next one */ }
    }
    /** Star toggle for admins; a plain mark for everyone else. */
    function starControl(r) {
      if (!isAdmin()) return r.starred ? h('span', { class: 'star on', title: 'Starred: kept when old recordings are deleted' }, '★') : null;
      const b = h('button', { type: 'button', class: 'star-btn' });
      const show = () => {
        b.textContent = r.starred ? '★' : '☆';
        b.classList.toggle('on', r.starred);
        b.setAttribute('aria-pressed', String(r.starred));
        b.title = r.starred ? 'Starred: kept when old recordings are deleted. Click to unstar.' : 'Star to keep it when old recordings are deleted';
        b.setAttribute('aria-label', r.starred ? 'Unstar' : 'Star');
      };
      show();
      b.onclick = async (e) => {
        e.stopPropagation();
        b.disabled = true;
        try {
          const res = await api(`/recordings/${r.id}`, { method: 'PATCH', body: { starred: !r.starred } });
          r.starred = res.starred;
          show();
        } catch (ex) {
          b.title = ex.message;
        } finally { b.disabled = false; }
      };
      return b;
    }

    async function removeRecording(r, tr) {
      await api(`/recordings/${r.id}`, { method: 'DELETE' });
      const i = items.indexOf(r);
      if (i < 0) return;
      if (player.list === items && player.open) {
        if (player.index === i) player.close();
        else if (player.index > i) player.index -= 1;
        player.renderNav();
      }
      items.splice(i, 1);
      // Drop the day heading too when this was its last row.
      const prev = tr.previousElementSibling, nextRow = tr.nextElementSibling;
      tr.remove();
      if (prev && prev.classList.contains('day') && (!nextRow || nextRow.classList.contains('day'))) {
        prev.remove();
        if (!nextRow) lastDay = items.length ? recDay(items[items.length - 1]) : null;
      }
      showCount();
      timeline.forget(r.id);
    }

    /** Select the call closest in time to `at` (0 when it was on the air then). */
    function pickNearest() {
      const atNs = at * 1e6;
      let best = null, bestD = Infinity;
      for (const r of items) {
        const end = r.start_ns + (r.audio_secs || 0) * 1e9;
        const d = atNs < r.start_ns ? r.start_ns - atNs : atNs > end ? atNs - end : 0;
        if (d < bestD) { bestD = d; best = r; }
      }
      if (!best) return;
      select(best.id, true);
    }

    /** Make `id` the selected call: its row marked, the timeline's mark,
     * and id= in the URL (so a tab change or a copied link keeps it). */
    function select(id, scroll) {
      selId = id;
      tbody.querySelectorAll('tr.selected').forEach((el) => el.classList.remove('selected'));
      const row = tbody.querySelector(`[data-rec="${id}"]`);
      if (row) {
        row.classList.add('selected');
        if (scroll) row.scrollIntoView({ block: 'center', behavior: 'smooth' });
      }
      params.set('id', String(id));
      params.delete('at'); params.delete('play');
      setQuery('recordings', params);
      copy.update();
      timeline.draw();
    }

    /** A link's id= (and play=1): select that call, and load it into the
     * player, playing only when the link asks. A call older than the
     * first page is fetched on its own. */
    let linked = !selId;
    async function openLinked() {
      const id = selId;
      const i = items.findIndex((r) => r.id === id);
      select(id, true);
      if (!canAudio()) return;
      if (i >= 0) { player.play(items, i, source, { autoplay: linkPlay }); return; }
      try {
        player.play([await api(`/recordings/${id}`)], 0, { label: 'Single call', title: 'Opened from a link; it isn’t in the table, so there is no previous or next' }, { autoplay: linkPlay });
      } catch (_) { /* gone since */ }
    }

    // Whatever plays from this list (next, previous, autoplay) becomes the
    // selection.
    const onPlay = (r, list) => { if (list === items && r.id !== selId) select(r.id); };
    player.listeners.add(onPlay);

    more.onclick = load;
    load();
    timeline.load();
    // New recordings show up as they're stored, unless the page ends at an
    // Until.
    const stopLive = params.get('until') ? null : whenStored('recordings', () => { loadNew(); timeline.load(); });

    // A call picked on the timeline: play it from the table when it's
    // there (so next and previous follow the table), else on its own.
    async function pick(id) {
      const i = items.findIndex((r) => r.id === id);
      const row = tbody.querySelector(`[data-rec="${id}"]`);
      if (row) row.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
      select(id);
      if (!canAudio()) return;
      if (i >= 0) { player.play(items, i, source); return; }
      try { player.play([await api(`/recordings/${id}`)], 0, { label: 'Single call', title: 'Played from the timeline; it isn’t in the table, so there is no previous or next' }); } catch (_) { /* gone since */ }
    }
    return () => { player.listeners.delete(onPlay); if (stopLive) stopLive(); timeline.dispose(); };
  }

  // ----- Packets -----
  /** The packet list's filters (from the page's URL) as API query
   * parameters, shared by the table and the timeline. */
  function packetQuery(params) {
    const q = new URLSearchParams();
    const f = parseFloat(params.get('freq'));
    if (!isNaN(f)) {
      const t = parseFloat(params.get('tol') || '0.005');
      q.set('freq_min', String(Math.round((f - t) * 1e6)));
      q.set('freq_max', String(Math.round((f + t) * 1e6)));
    }
    for (const k of ['since', 'until']) {
      if (!params.get(k)) continue;
      const t = new Date(params.get(k)).getTime();
      if (!isNaN(t)) q.set(k, String(t / 1000));
    }
    if (params.get('q')) q.set('q', params.get('q'));
    return q;
  }

  /** `text` with each match of `needle` (any case) in a <mark>. */
  function marked(text, needle) {
    if (!needle) return [text];
    const out = [];
    const lo = text.toLowerCase(), n = needle.toLowerCase();
    let i = 0;
    for (let j = lo.indexOf(n); j >= 0; j = lo.indexOf(n, i)) {
      if (j > i) out.push(text.slice(i, j));
      out.push(h('mark', {}, text.slice(j, j + n.length)));
      i = j + n.length;
    }
    if (i < text.length) out.push(text.slice(i));
    return out;
  }

  function viewPackets(root, params) {
    root.append(h('div', { class: 'page-title' }, h('h1', {}, 'Packets'), h('span', { class: 'muted', id: 'pk-count' })));
    if (!canRecordings()) {
      root.append(notice('Packets are private', 'The operator hasn’t made recordings public on this scanner.', h('a', { href: '#/admin' }, 'Log in')));
      return null;
    }
    const packetChans = state.channels.filter((c) => c.mode === 'afsk1200').sort((a, b) => a.freq_hz - b.freq_hz);
    const freq = h('input', { type: 'number', step: '0.0025', min: '0', placeholder: '144.3900', value: params.get('freq') || '' });
    const tol = h('select', {}, [['0.005', '±5 kHz'], ['0.0125', '±12.5 kHz'], ['0.1', '±100 kHz'], ['1', '±1 MHz']]
      .map(([v, t]) => h('option', { value: v, selected: (params.get('tol') || '0.005') === v }, t)));
    const chan = h('select', {}, h('option', { value: '' }, 'Any channel'),
      packetChans.map((c) => h('option', { value: MHZ(c.freq_hz, 4) }, `${MHZ(c.freq_hz, 4)}${c.name ? ' ' + c.name : ''}`)));
    chan.value = params.get('freq') || '';
    chan.onchange = () => { freq.value = chan.value; apply(); };
    const since = h('input', { type: 'datetime-local', step: '1', value: params.get('since') || '' });
    const until = h('input', { type: 'datetime-local', step: '1', value: params.get('until') || '' });
    const text = h('input', { type: 'search', placeholder: 'callsign or any text', value: params.get('q') || '', style: 'width:200px', 'aria-label': 'Text the packet contains' });
    const copy = copyLinkControl('packets', params);
    const form = h('form', { class: 'filters', onsubmit: (e) => { e.preventDefault(); apply(); } },
      packetChans.length ? h('label', {}, 'Channel', chan) : null,
      h('label', {}, 'Frequency (MHz)', freq),
      h('label', {}, 'Within', tol),
      h('label', {}, 'Since', since),
      h('label', {}, 'Until', until),
      h('label', { title: 'Matches anywhere in SRC>DEST,PATH:info, any case' }, 'Contains', text),
      h('button', { type: 'submit', class: 'primary' }, 'Search'),
      h('button', { type: 'button', onclick: () => clearQuery('packets') }, 'Clear'),
      copy.el);
    function apply() {
      const p = new URLSearchParams();
      if (freq.value) { p.set('freq', freq.value); p.set('tol', tol.value); }
      if (since.value) p.set('since', since.value);
      if (until.value) p.set('until', until.value);
      if (text.value.trim()) p.set('q', text.value.trim());
      location.hash = `#/packets${p.toString() ? '?' + p : ''}`;
    }

    const needle = params.get('q') || '';
    const known = new Map();     // id -> packet, for the timeline's details
    // The selected packet (clicked in the table or on the timeline, or
    // linked with id=), kept in the URL.
    let picked = Number(params.get('id')) || null;
    let linkDone = !picked;
    const timeline = timelinePanel({
      params, page: 'packets', path: '/packets/timeline', query: packetQuery, dots: true,
      noun: ['packet', 'packets'], label: 'Timeline of decoded packets, time across and frequency up',
      hint: 'Hover a packet for details, click to show it',
      onPick: pickPacket,
      selectedId: () => picked,
      describe: (sp) => {
        const p = known.get(sp[0]);
        return p ? [h('span', { class: 'mono packet' }, marked(p.text, needle))] : [];
      },
    });
    const tbody = h('tbody');
    const status = h('div', { class: 'empty', hidden: true });
    const more = h('button', { type: 'button' }, 'Load older');
    root.append(
      h('section', { class: 'panel' }, h('div', { class: 'panel-body' }, form)),
      h('div', { style: 'height:16px' }),
      timeline.el,
      h('section', { class: 'panel' },
        h('div', { class: 'table-wrap' }, h('table', {},
          h('thead', {}, h('tr', {}, h('th', {}, 'Time'), h('th', {}, 'Frequency'), h('th', {}, 'Packet'))),
          tbody)),
        status, h('div', { class: 'more' }, more)));
    let newest = 0, oldest = null;
    const row = (p) => {
      known.set(p.id, p);
      const when = nsDate(p.time_ns);
      return h('tr', { dataset: { pk: p.id }, class: `clickable${p.id === picked ? ' selected' : ''}`, onclick: () => pickPacket(p.id) },
        h('td', { class: 'mono' }, `${dayLabel(when)} ${timeFmt.format(when)}`),
        h('td', { class: 'mono' }, MHZ(p.freq_hz, 4)),
        h('td', { class: 'grow mono packet' }, marked(p.text, needle)));
    };
    const filtered = [...packetQuery(params).keys()].length > 0;
    async function load(older) {
      const q = packetQuery(params);
      q.set('limit', '100');
      if (older && oldest !== null) q.set('before_id', String(oldest));
      try {
        const res = await api(`/packets?${q}`);
        let fresh = 0;
        if (older || newest === 0) {
          if (!older) fresh = res.items.length;
          tbody.append(...res.items.map(row));
          if (res.items.length) oldest = res.items[res.items.length - 1].id;
          more.hidden = res.next_before_id === null;
        } else {
          const items = res.items.filter((p) => p.id > newest);
          fresh = items.length;
          tbody.prepend(...items.map((p) => { const tr = row(p); tr.classList.add('fresh'); return tr; }));
        }
        if (res.items.length) newest = Math.max(newest, res.items[0].id);
        if (!linkDone) { linkDone = true; pickPacket(picked, true); }
        const n = tbody.children.length;
        $('#pk-count').textContent = n ? `${fmtCount(n)}${more.hidden ? '' : '+'} shown` : '';
        status.hidden = n > 0;
        status.textContent = filtered
          ? 'No packets match.'
          : 'No packets decoded yet. Channels with mode afsk1200 (144.390 APRS, 144.920) decode them.';
        return fresh;
      } catch (e) {
        status.hidden = false; status.textContent = e.message;
        return 0;
      }
    }

    /** A packet clicked on the timeline: highlight its row when the table
     * has it, and show its text in the timeline's header either way. */
    async function pickPacket(id, center) {
      picked = id;
      tbody.querySelectorAll('tr.selected').forEach((r) => r.classList.remove('selected'));
      const tr = tbody.querySelector(`[data-pk="${id}"]`);
      if (tr) { tr.classList.add('selected'); tr.scrollIntoView({ block: center ? 'center' : 'nearest', behavior: 'smooth' }); }
      params.set('id', String(id));
      setQuery('packets', params);
      copy.update();
      if (!known.has(id)) {
        try {
          const res = await api(`/packets?before_id=${id + 1}&limit=1`);
          if (res.items[0] && res.items[0].id === id) known.set(id, res.items[0]);
        } catch (_) { /* gone since */ }
      }
      timeline.refresh();
    }

    more.onclick = () => load(true);
    load(false);
    timeline.load();
    // New packets show up on top, and on the chart, as they're stored,
    // unless the page ends at an Until.
    const stopLive = params.get('until') ? null : whenStored('packets', async () => {
      if (await load(false)) timeline.load();
    });
    return () => { if (stopLive) stopLive(); timeline.dispose(); };
  }

  // ----- FT8 -----
  function viewFt8(root, params) {
    root.append(h('div', { class: 'page-title' }, h('h1', {}, 'FT8'), h('span', { class: 'muted', id: 'ft8-count' })));
    if (!canRecordings()) {
      root.append(notice('FT8 messages are private', 'The operator hasn’t made recordings public on this scanner.', h('a', { href: '#/admin' }, 'Log in')));
      return null;
    }
    // FT8 decoding runs all the time, so it can be switched off: that locks
    // the FT8 channel out (an override, like any lockout), which stops its
    // demodulation and decoding until it is switched back on.
    const decodeCtl = h('div', { class: 'ft8-switch' });
    function renderDecode() {
      const chans = state.channels.filter((c) => c.mode === 'ft8');
      fill(decodeCtl, chans.map((c) => {
        const label = chans.length > 1 ? `Decode ${MHZ(c.freq_hz, 3)}` : 'Decode FT8';
        if (!isAdmin()) {
          return h('span', { class: `badge${c.locked_out ? ' lock' : ''}` }, c.locked_out ? `${label}: off` : `${label}: on`);
        }
        const box = h('input', { type: 'checkbox', checked: !c.locked_out });
        box.onchange = async () => {
          box.disabled = true;
          try {
            await editChannel(c.freq_hz, { locked_out: !box.checked });
            renderDecode();
            load(false);
          } catch (e) {
            box.checked = !box.checked;
            box.disabled = false;
            decodeCtl.append(h('span', { class: 'muted' }, e.message));
          }
        };
        return h('label', { class: 'check', title: 'Off: the FT8 channel is locked out, and neither demodulated nor decoded' }, box, label);
      }));
    }
    root.querySelector('.page-title').append(decodeCtl);
    renderDecode();
    let call = (params && params.get('call')) || '';
    const search = h('input', { type: 'search', placeholder: 'Callsign', 'aria-label': 'Only messages from or to this callsign', value: call });
    const tbody = h('tbody');
    const status = h('div', { class: 'empty', hidden: true });
    const more = h('button', { type: 'button' }, 'Load older');
    root.append(h('section', { class: 'panel' },
      h('div', { class: 'panel-head' }, h('h2', {}, 'Decoded messages'), h('span', { class: 'spacer' }), search),
      h('div', { class: 'table-wrap' }, h('table', { class: 'ft8' },
        h('thead', {}, h('tr', {}, ['Time', 'MHz', 'dB', 'DT', 'Hz', 'Message', 'Grid'].map((t, i) => h('th', { class: i >= 2 && i <= 4 ? 'num' : null }, t)))),
        tbody)),
      status, h('div', { class: 'more' }, more)));
    let newest = 0, oldest = null;
    const pick = (c) => { search.value = c; setCall(c); };
    // The message with its callsigns as links that filter by them.
    const message = (m) => {
      const calls = new Set([m.call_de, m.call_to].filter((c) => c && c !== 'CQ' && !c.startsWith('CQ ') && c !== 'QRZ'));
      return m.message.split(' ').flatMap((w, i) => {
        const bare = w.replace(/^<|>$/g, '');
        const word = calls.has(bare)
          ? h('a', { href: `#/ft8?call=${encodeURIComponent(bare)}`, onclick: (e) => { e.preventDefault(); pick(bare); } }, w)
          : w;
        return i ? [' ', word] : [word];
      });
    };
    // Slot of the last row made (rows are made newest first), and of the
    // row on top.
    let lastSlot = null, topSlot = null;
    const row = (m) => {
      const when = nsDate(m.time_ns);
      const first = m.time_ns !== lastSlot;
      lastSlot = m.time_ns;
      const cq = m.call_to === 'CQ' || (m.call_to || '').startsWith('CQ ');
      return h('tr', { class: [first ? 'slot-first' : '', cq ? 'cq' : ''].join(' ').trim() || null },
        h('td', { class: 'mono', title: `${when.toISOString().slice(11, 19)} UTC` }, first ? [h('span', { class: 'day' }, `${dayLabel(when)} `), timeFmt.format(when)] : ''),
        h('td', { class: 'mono' }, MHZ(m.freq_hz, 3)),
        h('td', { class: 'mono num' }, String(Math.round(m.snr_db))),
        h('td', { class: 'mono num' }, m.dt.toFixed(1)),
        h('td', { class: 'mono num' }, String(Math.round(m.offset_hz))),
        h('td', { class: 'grow mono' }, message(m)),
        h('td', { class: 'mono' }, m.grid || ''));
    };
    async function load(older) {
      const q = new URLSearchParams({ limit: '200' });
      if (call) q.set('call', call);
      if (older && oldest !== null) q.set('before_id', String(oldest));
      try {
        const res = await api(`/ft8?${q}`);
        if (older || newest === 0) {
          tbody.append(...res.items.map(row));
          if (res.items.length) oldest = res.items[res.items.length - 1].id;
          more.hidden = res.next_before_id === null;
        } else {
          const fresh = res.items.filter((m) => m.id > newest);
          if (fresh.length) {
            // Newer rows go on top, grouped by slot among themselves; the
            // old top row loses its time if it is in the same slot.
            const bottom = lastSlot;
            lastSlot = null;
            const rows = fresh.map(row);
            const top = tbody.firstElementChild;
            if (top && topSlot === fresh[fresh.length - 1].time_ns) {
              top.classList.remove('slot-first');
              top.firstElementChild.textContent = '';
            }
            tbody.prepend(...rows);
            lastSlot = bottom;
          }
        }
        if (res.items.length && res.items[0].id > newest) {
          newest = res.items[0].id;
          topSlot = res.items[0].time_ns;
        }
        const n = tbody.children.length;
        $('#ft8-count').textContent = n ? `${fmtCount(n)} shown` : '';
        status.hidden = n > 0;
        const ft8 = state.channels.filter((c) => c.mode === 'ft8');
        status.textContent = call
          ? `Nothing from or to ${call} yet.`
          : ft8.length && ft8.every((c) => c.locked_out)
            ? 'FT8 decoding is switched off.'
            : 'No FT8 decoded yet. A channel with mode ft8 (144.174 on 2 m) is decoded every 15 s.';
      } catch (e) {
        status.hidden = false; status.textContent = e.message;
      }
    }
    function setCall(c) {
      call = c.trim().toUpperCase();
      history.replaceState(null, '', call ? `#/ft8?call=${encodeURIComponent(call)}` : '#/ft8');
      tbody.replaceChildren();
      newest = 0; oldest = null; lastSlot = null; topSlot = null;
      load(false);
    }
    let typing = null;
    search.oninput = () => { clearTimeout(typing); typing = setTimeout(() => setCall(search.value), 300); };
    more.onclick = () => load(true);
    load(false);
    const timer = setInterval(() => load(false), 5000);
    return () => { clearInterval(timer); clearTimeout(typing); };
  }

  // ----- Channels -----
  function viewChannels(root, params) {
    root.append(h('div', { class: 'page-title' }, h('h1', {}, 'Channels'), h('span', { class: 'muted', id: 'ch-count' })));
    const filters = [['named', 'Named'], ['repeaters', 'Repeaters'], ['all', 'All'], ['grid', 'Grid'], ['priority', 'Priority'], ['locked', 'Locked out']];
    let filter = 'named';
    // #/channels?freq=146.5200 (from a Live row): show and mark that channel.
    const linked = channelAt(parseFloat(params.get('freq')) * 1e6);
    let selectedHz = linked ? linked.freq_hz : null;
    const search = h('input', { type: 'search', placeholder: 'Search name, tone or MHz', 'aria-label': 'Search channels' });
    const chips = h('div', { class: 'chips' }, filters.map(([k, t]) =>
      h('button', { type: 'button', class: 'chip', 'aria-pressed': String(k === filter), onclick: () => { filter = k; chips.querySelectorAll('.chip').forEach((c, i) => c.setAttribute('aria-pressed', String(filters[i][0] === k))); render(); } }, t)));
    const tbody = h('tbody');
    root.append(
      h('section', { class: 'panel' },
        h('div', { class: 'panel-head' }, chips, h('span', { class: 'spacer' }), search),
        h('div', { class: 'table-wrap' }, h('table', {},
          h('thead', {}, h('tr', {}, ['Frequency', 'Name', 'Type', 'Mode', 'Bandwidth', '', 'Pair', isAdmin() ? 'Change' : ''].map((t) => h('th', {}, t)))),
          tbody))));
    search.oninput = render;

    function matches(c) {
      switch (filter) {
        case 'named': if (!c.name) return false; break;
        case 'repeaters': if (!c.kind.startsWith('repeater')) return false; break;
        case 'grid': if (c.kind !== 'grid') return false; break;
        case 'priority': if (!c.priority) return false; break;
        case 'locked': if (!c.locked_out) return false; break;
        default: break;
      }
      const q = search.value.trim().toLowerCase();
      const sites = (c.sites || []).map((st) => `${st.name} ${st.tone || ''}`).join(' ');
      return !q || `${c.name || ''} ${sites}`.toLowerCase().includes(q) || MHZ(c.freq_hz, 4).includes(q);
    }

    function render() {
      const active = new Set(((state.status && state.status.active) || []).map((a) => {
        const c = channelAt(a.freq_hz); return c ? c.freq_hz : null;
      }));
      const rows = state.channels.filter(matches).sort((a, b) => a.freq_hz - b.freq_hz);
      $('#ch-count').textContent = `${fmtCount(rows.length)} of ${fmtCount(state.channels.length)} watched`;
      tbody.replaceChildren(...(rows.length ? rows.map((c) => h('tr', {
        id: `ch-${Math.round(c.freq_hz)}`,
        class: `${canRecordings() ? 'clickable' : ''}${active.has(c.freq_hz) ? ' is-active' : ''}${c.freq_hz === selectedHz ? ' selected' : ''}`,
        title: canRecordings() ? 'Show recordings' : null,
        onclick: canRecordings() ? () => { location.hash = `#/recordings?freq=${MHZ(c.freq_hz, 4)}`; } : null,
      },
      h('td', { class: 'mono' }, MHZ(c.freq_hz, 4)),
      h('td', { class: 'grow' }, c.name || h('span', { class: 'muted' }, '–'),
        // Repeaters sharing this frequency, told apart by tone.
        c.sites ? h('ul', { class: 'sites' }, c.sites.map((st) =>
          h('li', {}, h('span', { class: 'mono' }, st.tone || 'no tone'), ' ', st.name))) : null),
      h('td', {}, kindLabel[c.kind] || c.kind),
      h('td', {}, c.mode.toUpperCase()),
      h('td', { class: 'mono' }, `${(c.bandwidth_hz / 1e3).toFixed(c.bandwidth_hz % 1e3 ? 1 : 0)} kHz`),
      h('td', {}, active.has(c.freq_hz) ? h('span', { class: 'badge live' }, 'On air') : null,
        c.priority ? h('span', { class: 'badge prio' }, 'Priority') : null,
        c.locked_out ? h('span', { class: 'badge lock' }, 'Locked out') : null,
        c.spur ? h('span', { class: 'badge', title: 'Locked out automatically: a carrier that stayed on with a steady level, like a birdie or a beacon. Reset or Remove to unlock.' }, 'Spur') : null,
        c.overridden && !c.spur ? h('span', { class: 'badge', title: 'Changed in the web UI; Reset goes back to the config file' }, 'Edited') : null),
      h('td', { class: 'mono' }, c.pair_hz ? h('a', { href: `#/channels`, onclick: (e) => { e.preventDefault(); e.stopPropagation(); jump(c.pair_hz); } }, `${c.kind === 'repeater_output' ? 'in' : 'out'} ${MHZ(c.pair_hz, 4)}`) : null),
      h('td', { class: 'actions' }, isAdmin() ? actions(c) : null))) :
        [h('tr', {}, h('td', { colspan: 8, class: 'empty' }, state.channels.length ? 'No channels match.' : 'No channel list (is live status private?).'))]));
    }

    function actions(c) {
      const run = (fn) => async (e) => {
        e.stopPropagation();
        const b = e.currentTarget; b.disabled = true;
        try { await fn(); render(); } catch (ex) { b.disabled = false; b.textContent = ex.message; }
      };
      return [
        c.kind === 'lockout' ? null : h('button', { type: 'button', class: 'mini', onclick: run(() => editChannel(c.freq_hz, { locked_out: !c.locked_out })) }, c.locked_out ? 'Unlock' : 'Lock out'),
        c.kind === 'lockout' ? null : h('button', { type: 'button', class: 'mini', onclick: run(() => editChannel(c.freq_hz, { priority: !c.priority })) }, c.priority ? 'No priority' : 'Priority'),
        c.overridden ? h('button', { type: 'button', class: 'mini', title: 'Back to the config file', onclick: run(() => resetChannel(c.freq_hz)) }, c.kind === 'lockout' ? 'Remove' : 'Reset') : null,
      ];
    }

    function jump(hz) {
      const row = document.getElementById(`ch-${Math.round(hz)}`);
      if (!row) { filter = 'all'; chips.querySelectorAll('.chip').forEach((c, i) => c.setAttribute('aria-pressed', String(filters[i][0] === 'all'))); render(); }
      const r = document.getElementById(`ch-${Math.round(hz)}`);
      if (r) { r.scrollIntoView({ block: 'center', behavior: 'smooth' }); r.classList.add('playing'); setTimeout(() => r.classList.remove('playing'), 1600); }
    }

    const listener = (kind) => { if (kind === 'status') render(); };
    live.listeners.add(listener);
    render();
    if (selectedHz !== null) {
      // A channel the current filter hides: show them all.
      if (!document.getElementById(`ch-${Math.round(selectedHz)}`)) {
        filter = 'all'; chips.querySelectorAll('.chip').forEach((c, i) => c.setAttribute('aria-pressed', String(filters[i][0] === 'all'))); render();
      }
      const r = document.getElementById(`ch-${Math.round(selectedHz)}`);
      if (r) r.scrollIntoView({ block: 'center' });
    }
    return () => live.listeners.delete(listener);
  }

  // ----- Admin -----
  function viewAdmin(root) {
    root.append(h('div', { class: 'page-title' }, h('h1', {}, isAdmin() ? 'Admin' : 'Log in')));
    if (!isAdmin()) {
      if (state.session && !state.session.accounts_configured) {
        root.append(notice('No accounts on this scanner', 'Logins aren’t set up here.'));
        return null;
      }
      const user = h('input', { type: 'text', autocomplete: 'username', required: true, autofocus: true });
      const pw = h('input', { type: 'password', autocomplete: 'current-password', required: true });
      const err = h('div', { class: 'error', role: 'alert' });
      const btn = h('button', { type: 'submit', class: 'primary' }, 'Log in');
      const form = h('form', { class: 'form', onsubmit: async (e) => {
        e.preventDefault(); err.textContent = ''; btn.disabled = true;
        try {
          state.session = await api('/auth/login', { method: 'POST', body: { username: user.value.trim(), password: pw.value } });
          await afterLoginChange();
          location.hash = '#/live';
        } catch (ex) {
          err.textContent = ex.status === 401 ? 'Wrong username or password.' : ex.message;
          pw.value = ''; pw.focus();
        } finally { btn.disabled = false; }
      } },
      h('label', {}, 'Username', user), h('label', {}, 'Password', pw), err, h('div', { class: 'row' }, btn),
      h('p', { class: 'muted' }, 'Accounts are created on the scanner with ', h('code', {}, 'scanner admin create <name>'), '.'));
      root.append(h('section', { class: 'panel', style: 'max-width:440px' }, h('div', { class: 'panel-body' }, form)));
      return null;
    }

    const s = state.session;
    const logout = h('button', { type: 'button', onclick: async () => {
      try { await api('/auth/logout', { method: 'POST' }); } catch (_) { /* already gone */ }
      state.session = null; await afterLoginChange(); location.hash = '#/live';
    } }, 'Log out');
    const p = pub();
    const yes = (b) => (b ? h('span', { class: 'ok' }, 'Yes') : h('span', { class: 'muted' }, 'No'));
    const account = h('section', { class: 'panel' },
      h('div', { class: 'panel-head' }, h('h2', {}, 'Account'), h('span', { class: 'spacer' }), logout),
      h('div', { class: 'panel-body' },
        h('dl', { class: 'kv' },
          h('dt', {}, 'Signed in as'), h('dd', {}, s.username),
          h('dt', {}, 'Session ends'), h('dd', {}, s.expires_ns ? dateTimeFmt.format(nsDate(s.expires_ns)) : '–'))));

    const visitors = h('section', { class: 'panel' },
      h('div', { class: 'panel-head' }, h('h2', {}, 'What visitors can see')),
      h('div', { class: 'panel-body' },
        h('dl', { class: 'kv' },
          h('dt', {}, 'Live spectrum and status'), h('dd', {}, yes(p.live)),
          h('dt', {}, 'Recordings list'), h('dd', {}, yes(p.recordings)),
          h('dt', {}, 'Recording audio'), h('dd', {}, yes(p.audio))),
        h('p', { class: 'muted' }, 'Set when starting the scanner with ', h('code', {}, '--public-recordings'), ', ', h('code', {}, '--public-audio'), ' and ', h('code', {}, '--private-live'), '.')));

    // Storage: what the recordings use and what retention has deleted.
    const storageBody = h('div', { class: 'panel-body' }, h('p', { class: 'muted' }, 'Loading…'));
    const storage = h('section', { class: 'panel' },
      h('div', { class: 'panel-head' }, h('h2', {}, 'Storage')), storageBody);
    api('/storage').then((st) => {
      const r = st.retention;
      const rows = [];
      if (r && r.budget_bytes) {
        rows.push(h('dt', {}, 'Recordings'), h('dd', {},
          `${fmtBytes(r.used_bytes)} of ${fmtBytes(r.budget_bytes)}`,
          h('meter', { class: 'disk', min: 0, max: r.budget_bytes, high: 0.95 * r.budget_bytes, low: 0.85 * r.budget_bytes, optimum: 0, value: r.used_bytes })));
      } else {
        rows.push(h('dt', {}, 'Recordings'), h('dd', {}, `${fmtBytes(st.used_bytes)}${r ? ', no budget' : ''}`));
      }
      if (r && r.free_bytes !== null) {
        rows.push(h('dt', {}, 'Free on disk'), h('dd', {}, fmtBytes(r.free_bytes),
          r.min_free_bytes ? h('span', { class: 'muted' }, ` (keeps ${fmtBytes(r.min_free_bytes)})`) : null));
      }
      if (st.oldest_ns) {
        const t = nsDate(st.oldest_ns);
        rows.push(h('dt', {}, 'Oldest recording'), h('dd', {}, `${dayLabel(t)} ${timeFmt.format(t)}`));
      }
      if (r) rows.push(h('dt', {}, 'Deleted to make room'), h('dd', {}, r.expired ? `${fmtCount(r.expired)} (${fmtBytes(r.expired_bytes)}) since the scanner started` : 'None since the scanner started'));
      storageBody.replaceChildren(h('dl', { class: 'kv' }, rows),
        h('p', { class: 'muted' }, r
          ? ['Past 95 % of the budget the oldest recordings are deleted until under 85 %. Set with ', h('code', {}, '--disk-budget-gb'), ' and ', h('code', {}, '--min-free-gb'), '.']
          : 'Retention is off: nothing is deleted.'));
    }).catch((ex) => storageBody.replaceChildren(h('p', { class: 'error' }, ex.message)));

    // Data sent: what the uplink has carried this month, by role.
    const dataBody = h('div', { class: 'panel-body' }, h('p', { class: 'muted' }, 'Loading…'));
    const data = h('section', { class: 'panel' },
      h('div', { class: 'panel-head' }, h('h2', {}, 'Data sent')), dataBody);
    api('/egress').then((eg) => {
      const c = eg.current;
      if (!c) { dataBody.replaceChildren(h('p', { class: 'muted' }, 'Not counted on this scanner.')); return; }
      const levels = { ok: null, low: h('span', { class: 'badge' }, 'Slowed'), spent: h('span', { class: 'badge warn' }, 'Used up') };
      const rows = [
        h('dt', {}, 'Visitors'), h('dd', {},
          c.budget_bytes ? `${fmtBytes(c.anonymous_bytes)} of ${fmtBytes(c.budget_bytes)} ` : `${fmtBytes(c.anonymous_bytes)}, no limit`,
          levels[c.level],
          c.budget_bytes ? h('meter', { class: 'disk', min: 0, max: c.budget_bytes, low: 0.8 * c.budget_bytes, high: 0.999 * c.budget_bytes, optimum: 0, value: Math.min(c.anonymous_bytes, c.budget_bytes) }) : null),
        h('dt', {}, 'Admins'), h('dd', {}, fmtBytes(c.admin_bytes)),
      ];
      if (c.budget_bytes) rows.push(h('dt', {}, 'Allowance resets'), h('dd', {}, dateTimeFmt.format(nsDate(c.resets_ns))));
      const months = new Map();
      for (const e of eg.history) {
        if (e.month === c.month) continue;
        const m = months.get(e.month) || { anonymous: 0, admin: 0 };
        m[e.role] = e.bytes; months.set(e.month, m);
      }
      const past = months.size ? h('table', { class: 'table compact' },
        h('thead', {}, h('tr', {}, h('th', {}, 'Month'), h('th', { class: 'num' }, 'Visitors'), h('th', { class: 'num' }, 'Admins'))),
        h('tbody', {}, [...months].map(([m, v]) => h('tr', {}, h('td', { class: 'mono' }, m), h('td', { class: 'num mono' }, fmtBytes(v.anonymous)), h('td', { class: 'num mono' }, fmtBytes(v.admin)))))) : null;
      dataBody.replaceChildren(...[h('dl', { class: 'kv' }, rows), past].filter(Boolean),
        h('p', { class: 'muted' }, 'This month is ', h('span', { class: 'mono' }, c.month), ' (UTC). Past 80 % of the visitor allowance their spectrum slows; once it is used up their audio and spectrum stop. Set with ', h('code', {}, '--anon-egress-gb'), '.'));
    }).catch((ex) => dataBody.replaceChildren(h('p', { class: 'error' }, ex.message)));

    // Password.
    const cur = h('input', { type: 'password', autocomplete: 'current-password', required: true });
    const nw = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 10 });
    const nw2 = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 10 });
    const pwMsg = h('div', { role: 'status' });
    const pwForm = h('form', { class: 'form', onsubmit: async (e) => {
      e.preventDefault(); pwMsg.className = ''; pwMsg.textContent = '';
      if (nw.value !== nw2.value) { pwMsg.className = 'error'; pwMsg.textContent = 'The new passwords don’t match.'; return; }
      try {
        const r = await api('/auth/password', { method: 'POST', body: { current: cur.value, new: nw.value } });
        state.session.csrf_token = r.csrf_token;
        cur.value = nw.value = nw2.value = '';
        pwMsg.className = 'ok'; pwMsg.textContent = 'Password changed. Other browsers have been logged out.';
      } catch (ex) {
        pwMsg.className = 'error'; pwMsg.textContent = ex.status === 401 ? 'The current password is wrong.' : ex.message;
      }
    } },
    h('label', {}, 'Current password', cur), h('label', {}, 'New password (10+ characters)', nw), h('label', {}, 'New password again', nw2),
    pwMsg, h('div', { class: 'row' }, h('button', { type: 'submit' }, 'Change password')));
    const password = h('section', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Password')), h('div', { class: 'panel-body' }, pwForm));

    // Tokens.
    const tokBody = h('tbody');
    const tokName = h('input', { type: 'text', placeholder: 'e.g. backup script', required: true, maxlength: 64 });
    const tokDays = h('input', { type: 'number', min: '1', max: '3650', placeholder: 'never', style: 'width:96px' });
    const tokMsg = h('div');
    const tokForm = h('form', { class: 'filters', onsubmit: async (e) => {
      e.preventDefault(); tokMsg.replaceChildren();
      try {
        const body = { name: tokName.value.trim() };
        if (tokDays.value) body.expires_days = Number(tokDays.value);
        const r = await api('/auth/tokens', { method: 'POST', body });
        const code = h('code', {}, r.token);
        const copy = h('button', { type: 'button', onclick: async () => {
          try { await navigator.clipboard.writeText(r.token); copy.textContent = 'Copied'; } catch (_) { copy.textContent = 'Select and copy'; }
        } }, 'Copy');
        tokMsg.replaceChildren(h('div', { class: 'secret' }, code, copy),
          h('p', { class: 'muted' }, `Token “${r.name}” created. It won’t be shown again; use it as `, h('code', {}, 'Authorization: Bearer scn_…'), '.'));
        tokName.value = ''; tokDays.value = '';
        loadTokens();
      } catch (ex) { tokMsg.replaceChildren(h('div', { class: 'error' }, ex.message)); }
    } },
    h('label', {}, 'Name', tokName), h('label', {}, 'Expires after (days)', tokDays), h('button', { type: 'submit', class: 'primary' }, 'Create token'));
    const tokens = h('section', { class: 'panel', style: 'grid-column: 1 / -1' },
      h('div', { class: 'panel-head' }, h('h2', {}, 'API tokens')),
      h('div', { class: 'panel-body' }, tokForm, tokMsg),
      h('div', { class: 'table-wrap' }, h('table', {},
        h('thead', {}, h('tr', {}, ['Name', 'Created', 'Last used', 'Expires', '', ''].map((t) => h('th', {}, t)))), tokBody)));

    async function loadTokens() {
      try {
        const list = await api('/auth/tokens');
        const now = Date.now() * 1e6;
        tokBody.replaceChildren(...(list.length ? list.map((t) => {
          const expired = t.expires_ns && t.expires_ns <= now;
          const st = t.revoked ? h('span', { class: 'badge lock' }, 'Revoked') : expired ? h('span', { class: 'badge' }, 'Expired') : h('span', { class: 'badge live' }, 'Active');
          return h('tr', {},
            h('td', { class: 'grow' }, t.name),
            h('td', {}, dateTimeFmt.format(nsDate(t.created_ns))),
            h('td', {}, t.last_used_ns ? dateTimeFmt.format(nsDate(t.last_used_ns)) : h('span', { class: 'muted' }, 'Never')),
            h('td', {}, t.expires_ns ? dateTimeFmt.format(nsDate(t.expires_ns)) : h('span', { class: 'muted' }, 'Never')),
            h('td', {}, st),
            h('td', {}, t.revoked ? null : h('button', { type: 'button', class: 'danger', onclick: async (e) => {
              const b = e.currentTarget;
              if (b.dataset.confirm !== '1') { b.dataset.confirm = '1'; b.textContent = 'Really revoke?'; return; }
              try { await api(`/auth/tokens/${t.id}`, { method: 'DELETE' }); loadTokens(); } catch (ex) { b.textContent = ex.message; }
            } }, 'Revoke')));
        }) : [h('tr', {}, h('td', { colspan: 6, class: 'empty' }, 'No tokens yet.'))]));
      } catch (ex) { tokBody.replaceChildren(h('tr', {}, h('td', { colspan: 6, class: 'error' }, ex.message))); }
    }
    loadTokens();

    root.append(h('div', { class: 'grid two-col' }, account, visitors, storage, data, password, tokens));
    return null;
  }

  async function afterLoginChange() {
    if (!state.session) await loadSession(); else renderWho();
    await loadChannels();
    // Reopen the socket so it runs as the new role.
    live.reconnect();
  }

  // ---------- start ----------
  window.addEventListener('hashchange', route);
  view().before(budgetBanner);
  (async () => {
    await loadSession();
    await loadChannels();
    live.connect();
    // Pick up this tab's listening from before a reload.
    if (listen.wants() && canAudio() && listen.supported) listen.apply();
    route();
  })();
})();
