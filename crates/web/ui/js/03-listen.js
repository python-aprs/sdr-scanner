// Live listening: pins, mutes and the audio streams.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ---------- live listening ----------
// Opus over /api/v1/audio, decoded with WebCodecs and scheduled on a Web
// Audio clock with a short jitter buffer. See crates/web/src/audio.rs.
//
// On an "On the air now" row the headphone button pins that channel
// (always heard) or unpins it, and the Mute button mutes it (never heard)
// or unmutes it; a channel is pinned, muted or neither. The mode decides
// the rest: "selected" plays pins only, "best" the strongest
// transmission that isn't muted (pins don't matter), "all" everything
// that isn't muted. Pins, mutes and the mode belong to this tab
// (sessionStorage), so other tabs and visitors keep their own.
const LISTEN_KEY = siteKey('scanner.listen');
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
  sources: new Set(),     // sounds scheduled and not over yet
  gen: 0,                 // goes up when everything queued is dropped
  mark: null,             // {wall, t}: the audio clock at the last check
  stalled: false,         // the audio clock stands still (computer asleep)
  tails: new Map(),       // Hz -> audio clock time its last call ends
  ending: new Set(),      // calls that ended, until their last sound is queued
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
  /** Headphone button: pin, or unpin. Pinning a muted channel unmutes it. */
  togglePin(hz) { this.setPref(hz, this.pref(hz) === 'pin' ? 'default' : 'pin'); },
  /** A row's Mute button: mute, or unmute. Muting a pinned channel unpins it. */
  toggleChannelMute(hz) { this.setPref(hz, this.pref(hz) === 'mute' ? 'default' : 'mute'); },
  setPref(hz, next) {
    for (const f of [...this.prefs.keys()]) if (Math.abs(f - hz) <= MATCH_HZ) this.prefs.delete(f);
    if (next !== 'default') this.prefs.set(hz, next);
    this.apply();
  },
  apply() {
    this.save();
    if (this.wants() && canListen() && this.supported) { this.unlock(); this.connect(); }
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
      this.ctx.onstatechange = () => {
        this.mark = null;
        this.stalled = false;
        if (this.ready()) this.join(); else this.drop();
        this.changed();
      };
    }
    if (this.ctx.state !== 'running') this.ctx.resume().catch(() => {});
  },
  /** Whether sound scheduled now would be heard now. */
  ready() { return !!this.ctx && this.ctx.state === 'running' && !this.stalled; },
  /** Compare the audio clock with the wall clock. It stands still while the
   * computer sleeps or has no sound output, and calls queued meanwhile would
   * all play at once afterwards: drop them and the connection (with whatever
   * the network still holds for it), and join again once the clock runs. */
  watch() {
    if (!this.ctx || this.ctx.state !== 'running') return;
    const wall = Date.now(), t = this.ctx.currentTime, m = this.mark;
    if (m && wall >= m.wall && wall - m.wall < 1000) return;
    this.mark = { wall, t };
    if (!m || wall < m.wall) return;
    const stalled = (wall - m.wall) / 1000 - (t - m.t) > 0.6;
    if (stalled === this.stalled) return;
    this.stalled = stalled;
    if (stalled) this.drop(); else this.join();
    this.changed();
  },
  /** Leave the stream and silence everything queued. */
  drop() {
    const ws = this.ws;
    this.ws = null;
    if (ws) { ws.onopen = ws.onmessage = ws.onclose = null; ws.close(); }
    this.gen++;
    for (const st of this.streams.values()) try { st.decoder.close(); } catch (_) { /* closed */ }
    this.streams.clear();
    for (const src of this.sources) src.stop();
    this.sources.clear();
    this.tail = 0;
    this.tails.clear();
    duck.end();
  },
  join() { if (this.wants() && canListen() && this.supported) this.connect(); },
  suspended() { return !!this.ctx && this.ctx.state !== 'running' && this.wants() && !this.muted; },
  setVolume(v) { this.volume = v; if (this.master && !this.muted) this.master.gain.value = v; this.save(); },
  send() {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify({ type: 'listen', mode: this.muted ? 'off' : this.mode, pins: this.list('pin'), mutes: this.list('mute') }));
    }
  },
  connect() {
    // Audio nobody would hear isn't asked for: `join` runs when the clock does.
    if (this.ws || this.paused || !this.ready()) return;
    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const ws = new WebSocket(`${proto}//${location.host}${API}/audio`);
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
        this.watch();
        if (this.ws !== ws) return;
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
    const st = { freq: m.freq_hz, next: 0, decoder: null, started: Date.now(), gen: this.gen };
    // Decoders run side by side: wait for the channel's last call to be
    // queued to its end, so this one goes after it.
    const before = [...this.ending].filter((o) => Math.abs(o.freq - st.freq) <= MATCH_HZ).map((o) => o.queued);
    st.after = before.length ? Promise.all(before) : null;
    st.decoder = new AudioDecoder({
      output: (data) => { if (st.after) st.after.then(() => this.play(st, data)); else this.play(st, data); },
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
    this.ending.add(st);
    st.queued = st.decoder.flush().catch(() => {}).then(() => {
      try { st.decoder.close(); } catch (_) { /* closed */ }
      return st.after;
    }).then(() => { this.ending.delete(st); });
    this.changed();
  },
  play(st, data) {
    // Nothing is heard until the audio clock runs: queueing it would play the
    // call late once it does, not where it is now.
    if (st.gen !== this.gen || !this.ready()) { data.close(); st.next = 0; return; }
    const n = data.numberOfFrames;
    const buf = this.ctx.createBuffer(1, n, data.sampleRate);
    data.copyTo(buf.getChannelData(0), { planeIndex: 0, format: 'f32-planar' });
    data.close();
    const now = this.ctx.currentTime;
    // Late (start, or a network hiccup): restart a quarter second ahead, or
    // after the channel's call before this one. A network that comes back
    // delivers the calls it held all at once: they play in turn.
    if (st.next < now + 0.02) st.next = Math.max(now + 0.25, this.channelTail(st.freq));
    const src = this.ctx.createBufferSource();
    src.buffer = buf;
    src.connect(this.master);
    src.onended = () => this.sources.delete(src);
    this.sources.add(src);
    src.start(st.next);
    st.next += buf.duration;
    this.tail = Math.max(this.tail, st.next);
    this.tails.set(st.freq, Math.max(this.tails.get(st.freq) || 0, st.next));
  },
  /** Audio clock time the last call queued on this channel ends. */
  channelTail(hz) {
    let t = 0;
    for (const [f, end] of this.tails) if (Math.abs(f - hz) <= MATCH_HZ) t = Math.max(t, end);
    return t;
  },
  /** Seconds of live audio still queued to play. */
  queued() { return this.ctx ? Math.max(0, this.tail - this.ctx.currentTime) : 0; },
  /** Whether live audio is actually reaching the speakers. */
  audible() { return this.ready() && !this.muted; },
  playing() { return [...this.streams.values()].map((s) => s.freq); },
  isPlaying(hz) { return this.playing().some((f) => Math.abs(f - hz) <= MATCH_HZ); },
  changed() { for (const fn of this.listeners) fn(); },
};
listen.restore();
// The live socket's status counts too: hidden tabs' timers may run only once
// a minute.
setInterval(() => listen.watch(), 1000);
live.listeners.add((kind) => { if (kind === 'status') listen.watch(); });
document.addEventListener('visibilitychange', () => listen.watch());
// After a reload the audio clock waits for a click (autoplay rules).
for (const ev of ['pointerdown', 'keydown']) {
  document.addEventListener(ev, () => { if (listen.ctx && listen.wants()) listen.unlock(); }, { capture: true });
}

const hpTitle = {
  default: 'Not pinned: plays in Best and All. Click to pin',
  pin: 'Pinned: always plays. Click to unpin',
  mute: 'Muted: never plays. Click to pin instead',
};

/** Set a row's headphone (pin) button to the channel's state. */
function setHp(b, hz, live) {
  const pref = listen.pref(hz);
  b.className = `icon-btn hp${pref === 'pin' ? ' pin' : ''}${live ? ' live' : ''}`;
  b.title = hpTitle[pref];
  b.setAttribute('aria-pressed', String(pref === 'pin'));
  b.setAttribute('aria-label', `Pin ${MHZ(hz, 4)}`);
}

/** A row's Mute button: silences that channel in this tab only. Locking a
 * channel out (for everyone) is on the Channels page. */
function chMuteButton(key) {
  return h('button', { type: 'button', class: 'mini ch-mute', onclick: (e) => { e.stopPropagation(); listen.toggleChannelMute(key()); } });
}
function setChMute(b, hz) {
  const muted = listen.pref(hz) === 'mute';
  b.classList.toggle('off', muted);
  b.textContent = muted ? 'Unmute' : 'Mute';
  b.title = muted ? 'Muted in this tab: never plays. Click to unmute' : 'Mute this channel in this tab (only for you)';
  b.setAttribute('aria-pressed', String(muted));
}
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
    if (budgetSpent() && can('live.listen')) { wrap.replaceChildren(h('span', { class: 'muted', title: 'The shared data allowance is used up this month' }, 'Listening paused')); return; }
    if (!canListen()) { wrap.replaceChildren(h('span', { class: 'muted', title: 'Live audio is private on this scanner' }, signedIn() ? 'No live audio' : 'Listening: log in')); return; }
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

