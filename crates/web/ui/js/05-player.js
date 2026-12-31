// The player bar and the live bar.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ---------- player ----------
// Play the small Opus copy where the browser can (all current ones,
// Safari since 17), else the WAV.
const playsOpus = (() => {
  try { return document.createElement('audio').canPlayType('audio/ogg; codecs=opus') !== ''; } catch (_) { return false; }
})();
/** Marks a recording's rows. Ids are each site's own, so in a list of
 * several sites' (which name the site) it takes both. */
const recKey = (r) => (r.site ? `${r.site}/${r.id}` : String(r.id));
const splitKey = (key) => { const at = key.indexOf('/'); return { site: key.slice(0, Math.max(at, 0)), id: Number(key.slice(at + 1)) }; };
const playUrl = (r) => (r.opus_path && playsOpus ? r.audio_url : r.wav_url);
// Transcripts (speech to text), fetched once each and kept for the page.
// `transcripts.text(r)` is what to show for a recording: its text, or a
// word on where it stands.
const transcripts = {
  got: new Map(),   // id -> { status, text, segments }
  /** Fetch those of `rows` that are done and not yet here. */
  async load(rows) {
    const want = rows.filter((r) => r && r.transcript === 'done' && !this.got.has(r.id)).map((r) => r.id);
    for (let i = 0; i < want.length; i += 200) {
      const res = await api(`/transcripts?ids=${want.slice(i, i + 200).join(',')}`);
      for (const t of res.items) this.got.set(t.id, t);
    }
  },
  /** Ask for these recordings' transcripts; `follow` carries on along
   * their QSO as new overs come in. */
  async request(ids, follow = false) {
    const res = await api('/transcripts', { method: 'POST', body: { ids, follow } });
    return res.queued;
  },
  /** The text to show under a recording, or null. */
  said(r) {
    if (!r || !r.transcript) return null;
    if (r.transcript === 'pending') return h('div', { class: 'said pending' }, 'Transcribing…');
    if (r.transcript === 'failed') return h('div', { class: 'said pending', title: 'Transcription failed; ask again to retry' }, 'Transcript failed');
    const t = this.got.get(r.id);
    return t && t.text ? h('div', { class: 'said' }, t.text) : null;
  },
};
const canTranscribe = () => can('transcripts.request') && state.session.transcribe;
const canSummarize = () => can('summaries.request') && state.session.transcribe;

// The playlist is the list a recording was started from (newest first),
// with a source saying which filters made it and how to fetch more of
// it: "next" is newer (index - 1), "previous" older (index + 1).
const AUTOPLAY_KEY = 'scanner.autoplay';
const player = {
  list: [], index: -1,
  // `continuous`: the list is one recording in parts (a QSO's overs): it
  // plays straight through, and the seek bar and clock span all of it.
  source: null,  // { label, title, continuous?, more?: () => Promise<boolean>, hasMore?: () => bool }
  open: false,   // a recording is loaded (the bar can also be up for live audio alone)
  listeners: new Set(),   // fn(recording, list) when a recording is loaded
  /** `autoplay: false` loads the call paused (a link without play=1). */
  play(list, index, source, { autoplay = true, at = 0 } = {}) {
    this.list = list; this.index = index;
    this.seekTo = at;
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
    $('#player-meta').textContent = [recordingName(r), `${dayLabel(when)} ${timeFmt.format(when)}`, callLabel(r), r.tone && `Tone ${r.tone}`, r.dtmf && `DTMF ${r.dtmf}`, r.cw && `CW ${r.cw.text}`]
      .filter(Boolean).join(' · ');
    this.dur = r.audio_secs || 0;
    this.caption = null;
    if (r.transcript === 'done') {
      transcripts.load([r]).then(() => { if (this.list[this.index] === r) { this.caption = transcripts.got.get(r.id) || null; this.renderTime(); } }).catch(() => {});
    }
    this.renderNav();
    this.renderTime();
    document.querySelectorAll('tr.playing, li.playing').forEach((el) => el.classList.remove('playing'));
    document.querySelectorAll(`[data-rec="${recKey(r)}"]`).forEach((el) => el.classList.add('playing'));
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
  /** Where the playing part starts in a continuous list, and the whole
   * length (s): parts not loaded count their recorded length. */
  span() {
    const audio = $('#audio');
    const dur = Number.isFinite(audio.duration) && audio.duration > 0 ? audio.duration : this.dur;
    if (!(this.source && this.source.continuous)) return { before: 0, dur, total: dur };
    let before = 0, total = 0;
    this.list.forEach((r, i) => {
      const d = i === this.index ? dur : r.audio_secs || 0;
      if (i > this.index) before += d;
      total += d;
    });
    return { before, dur, total };
  },
  /** Seek a continuous list to `t` seconds from its start. */
  seekAll(t) {
    let at = t;
    for (let i = this.list.length - 1; i >= 0; i--) {
      const d = i === this.index ? this.span().dur : this.list[i].audio_secs || 0;
      if (at < d || i === 0) {
        if (i === this.index) $('#audio').currentTime = Math.max(0, Math.min(at, d));
        else this.play(this.list, i, undefined, { autoplay: !$('#audio').paused, at: Math.max(0, at) });
        return;
      }
      at -= d;
    }
  },
  renderTime() {
    const audio = $('#audio');
    const { before, dur, total } = this.span();
    const t = before + Math.min(audio.currentTime || 0, dur || Infinity);
    const seek = $('#player-seek');
    seek.max = String(total || 0);
    if (!this.seeking) seek.value = String(t);
    seek.style.setProperty('--pct', `${total ? (t / total) * 100 : 0}%`);
    $('#player-time').textContent = `${clock(t)} / ${clock(total)}`;
    // The transcript's line at this point: the one being said, or the last
    // one until the next starts.
    const cap = $('#player-caption');
    const segs = this.caption && this.caption.segments;
    cap.hidden = !(segs && segs.length);
    if (!cap.hidden) {
      const at = audio.currentTime || 0;
      let line = '';
      for (const s of segs) if (s.start <= at + 0.2) line = s.text;
      if (cap.textContent !== line) cap.textContent = line;
    }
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
// call is a row like those in "On the air now" (headphone pin, Mute,
// mode badge, signal meter), kept and updated in place so a button
// doesn't move under the pointer. The speaker mutes all live audio from
// any tab; while muted it stays in the recording's controls to undo.
const liveBar = {
  tick: null,
  rows: new Map(),   // stream id -> elements
  /** What the bar lists: the streams playing, or while live audio is
   * muted or waits for a click, what would be playing by this tab's mode,
   * pins and mutes
   * (from the status, since the server sends no audio then). */
  calls() {
    if (!listen.muted && !listen.suspended()) {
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
    e.hp = h('button', { type: 'button', class: 'icon-btn hp', onclick: () => listen.togglePin(e.key) }, '\u{1F3A7}');
    e.mute = chMuteButton(() => e.key);
    e.dot = h('i', { class: 'air-dot on', 'aria-hidden': 'true' });
    e.freq = h('span', {});
    e.name = h('span', { class: 'n' });
    e.t = h('span', { class: 't' });
    e.mode = h('span', { class: 'badge mode' });
    e.bar = h('i', {});
    e.snr = h('div', { class: 'snr' }, e.bar);
    e.li = h('li', { class: 'on' },
      h('span', { class: 'f' }, e.hp, e.freq, e.dot), e.t,
      h('div', { class: 'info' }, e.name, e.mode, e.mute), e.snr);
    return e;
  },
  update(e, st, now) {
    const r = st.row;
    const c = channelAt(st.freq);
    // Pin and mute the channel slot, as the Live page's rows do.
    e.key = r ? r.key : c && c.kind !== 'grid' ? c.freq_hz : st.freq;
    setHp(e.hp, e.key, listen.audible());
    setChMute(e.mute, e.key);
    e.freq.textContent = MHZ(st.freq, 4);
    e.name.textContent = (r && r.name ? `${r.name}${c && c.kind === 'repeater_input' ? ' (input)' : ''}` : channelName(st.freq)) || (c ? kindLabel[c.kind] : '');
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
    // More calls than fit scroll in the band; say how many there are.
    const more = list.scrollHeight > list.clientHeight + 1;
    fill($('#player-live-head'),
      h('span', { class: 'live-tag', title: 'Live audio playing' }, 'Live'),
      more ? h('span', { class: 'live-count', title: 'Scroll the list for the rest' }, `${calls.length} calls`) : null,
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
// The page leaves room below for the bar at its real height.
new ResizeObserver(([e]) => {
  document.body.style.setProperty('--player-h', `${Math.ceil(e.borderBoxSize ? e.borderBoxSize[0].blockSize : e.target.offsetHeight)}px`);
}).observe($('#player'));
live.listeners.add((kind) => { if (kind === 'status' && (listen.streams.size || listen.muted || listen.suspended() || liveBar.rows.size)) liveBar.render(); });
$('#player-prev').onclick = () => player.step(-1);
$('#player-next').onclick = () => player.step(1);
$('#player-close').onclick = () => player.close();
$('#player-toggle').onclick = () => {
  const audio = $('#audio');
  if (audio.paused || audio.ended) audio.play().catch(() => {}); else audio.pause();
};
{
  const seek = $('#player-seek');
  seek.addEventListener('input', () => {
    player.seeking = true;
    if (player.source && player.source.continuous) player.seekAll(Number(seek.value));
    else $('#audio').currentTime = Number(seek.value);
    player.renderTime();
  });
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
// A continuous list (a QSO) always runs on to its next part.
$('#audio').addEventListener('ended', () => {
  if ($('#player-auto').checked || (player.source && player.source.continuous && player.index > 0)) player.step(1);
});
// A seek into a part that wasn't loaded lands once it is.
$('#audio').addEventListener('loadedmetadata', () => {
  if (player.seekTo) { $('#audio').currentTime = player.seekTo; player.seekTo = 0; }
});

function playButton(list, index, source) {
  return h('button', { type: 'button', class: 'icon-btn', title: 'Play', 'aria-label': 'Play', onclick: (e) => { e.stopPropagation(); player.play(list, index, source); } }, '▶');
}

