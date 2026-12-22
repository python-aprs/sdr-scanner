// The Nets page.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ----- Nets -----
// Nets someone has written down, and conversations that look like one: the
// same channel busy at the same time week after week (/api/v1/nets). Opening
// one lines up what was heard each time on one time scale
// (/api/v1/nets/sessions), so a missed net is easy to pick out and play.
const NET_DAYS = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];
const NET_DAYS_LONG = ['Mondays', 'Tuesdays', 'Wednesdays', 'Thursdays', 'Fridays', 'Saturdays', 'Sundays'];
const HEARD = { yes: 'Heard', little: 'A few calls', no: 'Nothing heard', off: 'Scanner wasn’t recording' };
/** WAV audio sent to be transcribed: 8 kHz, 16 bit. */
const WAV_BYTES_PER_SEC = 16000;

function netDays(days) {
  if (days === 127) return 'Daily';
  if (days === 31) return 'Weekdays';
  if (days === 96) return 'Weekends';
  const on = NET_DAYS.map((_, i) => i).filter((i) => days & (1 << i));
  return on.length === 1 ? NET_DAYS_LONG[on[0]] : on.map((i) => NET_DAYS[i]).join(', ');
}
const minutesFmt = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit', timeZone: 'UTC' });
/** A time of day from minutes after midnight. */
const netTime = (min) => minutesFmt.format(new Date(min * 60000));
const netWhen = (n) => `${netDays(n.days)} ${netTime(n.start_min)}`;
/** What to call one that has no name yet: its channel. */
function netTitle(n) {
  if (n.name) return n.name;
  const named = [...new Set(n.freqs.map(channelName).filter(Boolean))];
  return n.talkgroup_name || named[0] || `${MHZ(n.freqs[0], 3)} MHz`;
}
const netPlace = (n) => [
  n.freqs.map((f) => MHZ(f, 3)).join(', '),
  n.talkgroup ? `talkgroup ${n.talkgroup_name || n.talkgroup}` : null,
].filter(Boolean).join(' · ');
/** The page for one: by id, or by its schedule while it has none. */
function netHref(n) {
  if (n.id !== null) return `#/nets?net=${n.id}`;
  const q = new URLSearchParams({ days: n.days, start: n.start_min, len: n.minutes, freqs: n.freqs.join(',') });
  if (n.talkgroup) q.set('tg', n.talkgroup);
  return `#/nets?${q}`;
}

function viewNets(root, params) {
  let stopped = false, stop = null;
  if (!canRecordings()) {
    root.append(h('div', { class: 'page-title' }, h('h1', {}, 'Nets')), notice('Recordings are private', 'Log in to see the nets heard on this scanner.', h('a', { href: '#/admin' }, 'Log in')));
    return null;
  }
  const status = h('div', { class: 'empty' }, 'Looking through the last weeks’ recordings…');
  root.append(status);
  (async () => {
    let all;
    try { all = await api('/nets'); } catch (e) { status.textContent = e.message; return; }
    if (stopped) return;
    status.remove();
    // The scanner's local time, wherever the browser is.
    const zone = all.tz || undefined;
    const fmt = (o) => new Intl.DateTimeFormat(undefined, { ...o, timeZone: zone });
    const f = {
      day: fmt({ weekday: 'short', month: 'short', day: 'numeric' }),
      time: fmt({ hour: 'numeric', minute: '2-digit' }),
      secs: fmt({ hour: '2-digit', minute: '2-digit', second: '2-digit' }),
      zone,
      zoneName: (fmt({ timeZoneName: 'short' }).formatToParts(new Date()).find((p) => p.type === 'timeZoneName') || {}).value || '',
    };
    if (params.get('net') || params.get('freqs')) stop = netPage(root, params, all, f);
    else netList(root, all, f);
  })();
  return () => { stopped = true; if (stop) stop(); };
}

// ----- the list -----
function netList(root, all, f) {
  const known = all.nets.filter((n) => n.is_net).sort((a, b) => b.on_now - a.on_now || a.next_ms - b.next_ms);
  const others = all.nets.filter((n) => !n.is_net);
  const adding = h('div', { hidden: true });
  const add = isAdmin() ? h('button', { type: 'button', onclick: () => {
    adding.hidden = !adding.hidden;
    adding.replaceChildren(adding.hidden ? '' : netForm({ id: null, name: '', is_net: true, days: 0, start_min: 19 * 60, minutes: 30, freqs: [], talkgroup: null, auto_transcribe: false, note: '' }, () => { adding.hidden = true; }));
  } }, 'Add a net') : null;
  root.append(
    h('div', { class: 'page-title' }, h('h1', {}, 'Nets'), helpLink('nets'),
      h('span', { class: 'muted' }, all.since_ms ? `Heard since ${f.day.format(new Date(all.since_ms))}. Times are the scanner’s${f.zoneName ? ` (${f.zoneName})` : ''}.` : ''),
      h('span', { class: 'spacer' }), add),
    adding,
    netTable('Known nets', known, f, isAdmin() ? 'None yet. Add one, or save one from the list below.' : 'None yet.'),
    netTable('Might be nets', all.maybe, f, 'Nothing else repeats at the same time each week.',
      'Not identified yet: the same channel is busy at the same time on the same weekday, at least three weeks. Open one to compare the weeks and listen.'));
  if (others.length) {
    root.append(h('details', { class: 'nets-not' }, h('summary', {}, `Not nets (${others.length})`), netTable(null, others, f, '')));
  }
}

/** One square per time it was due, oldest first. */
function heardStrip(sessions, f) {
  return h('span', { class: 'heard-strip', role: 'img', 'aria-label': `Heard ${sessions.filter((s) => s.heard === 'yes').length} of the last ${sessions.length} times` },
    [...sessions].reverse().map((s) => h('i', { class: `heard-${s.heard}`, title: `${f.day.format(new Date(s.due_ms))}: ${HEARD[s.heard]}${s.overs ? `, ${s.overs} call${s.overs === 1 ? '' : 's'}` : ''}` })));
}

function netTable(title, nets, f, none, about) {
  const open = (n) => { location.hash = netHref(n); };
  const last = (n) => n.sessions.find((s) => s.heard === 'yes');
  return h('section', { class: 'panel nets-panel' },
    title ? h('div', { class: 'panel-head' }, h('h2', {}, title), about ? h('span', { class: 'muted nets-about' }, about) : null) : null,
    nets.length ? h('div', { class: 'table-wrap' }, h('table', { class: 'stack nets-table' },
      h('thead', {}, h('tr', {}, ['Net', 'When', 'Where', 'Each time it was due', 'Last heard'].map((t) => h('th', {}, t)))),
      h('tbody', {}, nets.map((n) => h('tr', { class: 'clickable', onclick: (e) => { if (!e.target.closest('a')) open(n); } },
        h('td', { class: 'grow' }, h('a', { class: 'net-name', href: netHref(n) }, netTitle(n)),
          n.on_now ? h('span', { class: 'badge live' }, 'On now') : null,
          n.auto_transcribe ? h('span', { class: 'badge', title: 'Each session is transcribed as it’s heard' }, 'Transcribed') : null),
        h('td', { class: 'net-when' }, netWhen(n)),
        h('td', { class: 'net-where mono' }, h('span', {}, n.freqs.map((x) => MHZ(x, 3)).join(', ')),
          n.talkgroup ? h('div', { class: 'muted call' }, `Talkgroup ${n.talkgroup_name || n.talkgroup}`) : null),
        h('td', {}, heardStrip(n.sessions, f), h('span', { class: 'muted heard-count' }, `${n.heard} of ${n.recorded}`)),
        h('td', { dataset: { label: 'Last heard' } }, last(n) ? f.day.format(new Date(last(n).due_ms)) : '–')))))) :
      h('div', { class: 'empty' }, none));
}

// ----- one net -----
function netPage(root, params, all, f) {
  let net;
  if (params.get('net')) {
    net = all.nets.find((n) => String(n.id) === params.get('net'));
  } else {
    const num = (k) => Number(params.get(k));
    const freqs = params.get('freqs').split(',').map(Number).filter(Boolean);
    net = all.maybe.find((n) => n.days === num('days') && n.start_min === num('start') && n.freqs.join() === freqs.join() && (n.talkgroup || 0) === num('tg'))
      || { id: null, name: '', is_net: true, days: num('days'), start_min: num('start'), minutes: num('len') || 30, freqs, talkgroup: num('tg') || null, auto_transcribe: false, note: '', sessions: [], heard: 0, recorded: 0, week_secs: 0 };
  }
  const back = h('a', { href: '#/nets', class: 'nets-back' }, '← All nets');
  if (!net || !net.freqs.length) {
    root.append(back, notice('No such net', 'It may have been deleted.'));
    return null;
  }

  // ---- what it is, and changing that ----
  const formBox = h('div', { hidden: true });
  const problem = h('span', { class: 'error', role: 'alert' });
  const edit = (patch) => {
    formBox.hidden = !formBox.hidden;
    formBox.replaceChildren(formBox.hidden ? '' : netForm({ ...net, ...patch }, () => { formBox.hidden = true; }));
    if (!formBox.hidden) formBox.querySelector('input').focus();
  };
  const body = (patch) => ({ ...netBody(net), ...patch });
  const setNet = async (patch, then) => {
    problem.textContent = '';
    try {
      if (net.id === null) await api('/nets', { method: 'POST', body: body(patch) });
      else await api(`/nets/${net.id}`, { method: 'PUT', body: body(patch) });
      then();
    } catch (e) { problem.textContent = e.message; }
  };
  const toList = () => { location.hash = '#/nets'; };
  const buttons = !isAdmin() ? [] : net.id === null
    ? [h('button', { type: 'button', class: 'primary', onclick: () => edit({}) }, 'Save as a net'),
      h('button', { type: 'button', title: 'Take it off the list of what might be a net', onclick: () => setNet({ is_net: false }, toList) }, 'Not a net')]
    : net.is_net ? [h('button', { type: 'button', onclick: () => edit({}) }, 'Edit')]
      : [h('button', { type: 'button', onclick: () => edit({ is_net: true }) }, 'It is a net'),
        confirmButton('Forget', 'Forget it?', async () => { await api(`/nets/${net.id}`, { method: 'DELETE' }); toList(); })];
  let auto = null;
  if (canTranscribe() && net.id !== null && net.is_net) {
    const box = h('input', { type: 'checkbox', checked: net.auto_transcribe });
    box.onchange = () => setNet({ auto_transcribe: box.checked }, () => { net.auto_transcribe = box.checked; }).then(() => { box.checked = net.auto_transcribe; });
    auto = h('label', { class: 'check net-auto', title: 'Speech to text for each session as it’s heard, one copy of each call, for as long as the net usually runs' }, box,
      `Transcribe each session automatically${net.week_secs ? ` (about ${fmtBytes(net.week_secs * WAV_BYTES_PER_SEC)} sent a week)` : ''}`);
  }
  root.append(...[back,
    h('div', { class: 'page-title' }, h('h1', {}, netTitle(net)), helpLink('nets'), !net.is_net ? h('span', { class: 'badge' }, 'Not a net') : net.id === null ? h('span', { class: 'badge' }, 'Might be a net') : null,
      net.on_now ? h('span', { class: 'badge live' }, 'On now') : null, h('span', { class: 'spacer' }), buttons),
    h('p', { class: 'net-facts' }, `${netWhen(net)}, about ${net.minutes} minutes · `, h('span', { class: 'mono' }, netPlace(net)),
      net.recorded ? ` · heard ${net.heard} of ${net.recorded} times` : ''),
    net.note ? h('p', { class: 'muted net-facts' }, net.note) : null,
    auto, problem, formBox].filter(Boolean));

  // ---- its sessions, on one time scale ----
  const LEAD = 5, TAIL = 15;   // minutes shown either side; the server's too
  const span = LEAD + net.minutes + TAIL;
  const pct = (min) => `${Math.max(0, Math.min(100, ((min + LEAD) / span) * 100)).toFixed(3)}%`;
  const items = new Map();     // due_ms -> session, with `list` once played
  const open = new Set();
  let nextBefore;
  const step = [5, 10, 15, 30, 60].find((s) => net.minutes / s <= 5) || 60;
  const ticks = [];
  for (let m = 0; m < net.minutes + TAIL; m += step) ticks.push(m);
  const list = h('ol', { class: 'net-sessions' });
  const status = h('div', { class: 'empty' }, 'Loading…');
  const more = h('button', { type: 'button', hidden: true }, 'Load older');
  root.append(h('section', { class: 'panel' },
    h('div', { class: 'panel-head' }, h('h2', {}, 'Each time it was due')),
    h('div', { class: 'net-axis', 'aria-hidden': 'true' }, h('span', {}), h('div', { class: 'net-ticks' },
      ticks.map((m) => { const t = h('span', {}, netTime((net.start_min + m) % 1440)); t.style.left = pct(m); return t; }))),
    list, status, h('div', { class: 'more' }, more)));

  const recsOf = (s) => s.takes.map((t) => t.rec).filter(Boolean);
  /** Newest first, like every playlist; one array per session, so one
   * playing grows in place. */
  function playlist(s) {
    const fresh = recsOf(s).reverse();
    if (!s.list) s.list = fresh;
    else s.list.splice(0, s.list.length, ...fresh);
    return s.list;
  }
  function play(s, k = 0) {
    const l = playlist(s);
    if (!l.length) return;
    player.play(l, l.length - 1 - k, {
      label: `Net · ${netTitle(net)}`, continuous: true,
      title: `${netTitle(net)}, ${f.day.format(new Date(s.due_ms))}: it plays straight through, quiet left out`,
    });
  }

  function lane(s) {
    const bars = recsOf(s).map((r, k) => {
      const at = (r.start_ns / 1e6 - s.due_ms) / 60000;
      const when = f.time.format(nsDate(r.start_ns));
      const b = h('i', { class: `net-bar${canAudio() ? ' clickable' : ''}`, dataset: { rec: r.id }, title: `${when}, ${fmtSecs(r.audio_secs)}${callLabel(r) ? ` · ${callLabel(r)}` : ''}`, onclick: canAudio() ? () => play(s, k) : null });
      b.style.left = pct(at);
      b.style.width = `${((r.audio_secs || 0) / 60 / span * 100).toFixed(3)}%`;
      return b;
    });
    const mark = (min) => { const m = h('span', { class: 'net-mark' }); m.style.left = pct(min); return m; };
    return h('div', { class: `net-lane heard-${s.heard}` }, mark(0), mark(net.minutes), bars,
      bars.length ? null : h('span', { class: 'muted net-none' }, HEARD[s.heard]));
  }

  async function ask(s, recs, b) {
    b.disabled = true;
    try {
      await transcripts.request(recs.map((r) => r.id));
      for (const r of recs) r.transcript = 'pending';
      open.add(s.due_ms);
      render();
    } catch (e) { b.disabled = false; b.title = e.message; b.textContent = 'Didn’t work, try again'; }
  }
  function tools(s) {
    const recs = recsOf(s);
    const done = recs.filter((r) => r.transcript === 'done');
    const pending = recs.filter((r) => r.transcript === 'pending');
    const left = recs.filter((r) => !r.transcript || r.transcript === 'failed');
    const out = [];
    const isOpen = open.has(s.due_ms);
    out.push(h('button', { type: 'button', class: 'calls-toggle', 'aria-expanded': String(isOpen), onclick: () => { if (isOpen) open.delete(s.due_ms); else open.add(s.due_ms); render(); } },
      h('span', { class: 'chev', 'aria-hidden': 'true' }), `Calls (${fmtCount(recs.length)})`));
    if (done.length || pending.length) out.push(h('span', { class: 'muted call' }, `${pending.length ? 'Transcribing' : 'Transcribed'} ${done.length}/${recs.length}`));
    if (canTranscribe() && left.length) {
      if (!done.length && !pending.length) {
        // A net opens with its name: enough to tell what it is.
        const opening = [];
        for (const r of recs) { opening.push(r); if (opening.reduce((a, x) => a + (x.audio_secs || 0), 0) >= 120) break; }
        if (opening.length < recs.length) out.push(h('button', { type: 'button', class: 'mini', title: 'Speech to text for the first two minutes, where a net usually says what it is', onclick: (e) => ask(s, opening, e.currentTarget) }, 'Transcribe opening'));
      }
      out.push(h('button', { type: 'button', class: 'mini', onclick: (e) => ask(s, left, e.currentTarget) }, done.length || pending.length ? 'Transcribe the rest' : 'Transcribe'));
    }
    if (done.length && canTranscribe() && !(s.summary && s.summary.overs >= done.length)) {
      out.push(h('button', { type: 'button', class: 'mini', onclick: async (e) => {
        const b = e.currentTarget;
        b.disabled = true; b.textContent = 'Summarizing…';
        try { s.summary = await api(`/qsos/${s.id}/summary`, { method: 'POST', body: { ids: done.map((r) => r.id) } }); render(); } catch (ex) { b.disabled = false; b.textContent = 'Summarize'; b.title = ex.message; }
      } }, s.summary ? 'Update summary' : 'Summarize'));
    }
    return h('div', { class: 'net-tools' }, out);
  }
  function calls(s) {
    return h('ul', { class: 'net-calls' }, recsOf(s).map((r, k) => h('li', { class: canAudio() ? 'clickable' : '', dataset: { rec: r.id }, onclick: canAudio() ? () => play(s, k) : null },
      h('span', { class: 'mono muted' }, f.secs.format(nsDate(r.start_ns))),
      h('span', { class: 'mono muted num' }, fmtSecs(r.audio_secs)),
      h('div', {}, transcripts.said(r) || h('span', { class: 'muted' }, callLabel(r) || r.channel || `${MHZ(r.freq_hz, 4)} MHz`)))));
  }
  function row(s) {
    const recs = recsOf(s);
    return h('li', { class: 'net-session' },
      h('div', { class: 'net-session-head' },
        canAudio() && recs.length ? h('button', { type: 'button', class: 'icon-btn', title: 'Play it straight through', 'aria-label': `Play ${f.day.format(new Date(s.due_ms))}`, onclick: () => play(s) }, '▶') : h('span', { class: 'net-noplay' }),
        h('div', {}, h('strong', {}, f.day.format(new Date(s.due_ms))),
          h('div', { class: 'muted call' }, recs.length ? `${f.time.format(new Date(s.start_ms))}, ${fmtSecs(s.talk_secs)} of talk` : HEARD[s.heard]))),
      lane(s),
      recs.length ? h('div', { class: 'net-more' }, s.summary ? h('div', { class: open.has(s.due_ms) ? 'summary-text' : 'summary-line' }, s.summary.text) : null, tools(s), open.has(s.due_ms) ? calls(s) : null) : null);
  }
  /** Mark the call playing, on its lane and in its list. */
  function mark() {
    const cur = player.open && player.list[player.index];
    list.querySelectorAll('[data-rec]').forEach((x) => x.classList.toggle('playing', !!cur && x.dataset.rec === String(cur.id)));
  }
  function render() {
    const all = [...items.values()].sort((a, b) => b.due_ms - a.due_ms);
    list.replaceChildren(...all.map(row));
    status.hidden = all.length > 0;
    status.textContent = 'It hasn’t been due since the oldest recording.';
    more.hidden = !nextBefore;
    mark();
    // The words of the opened ones.
    const had = transcripts.got.size;
    transcripts.load(all.filter((s) => open.has(s.due_ms)).flatMap(recsOf)).then(() => { if (transcripts.got.size !== had) render(); }).catch(() => {});
  }

  function query(extra) {
    const q = new URLSearchParams(extra);
    if (net.id !== null) q.set('id', net.id);
    else {
      q.set('days', net.days); q.set('start_min', net.start_min); q.set('minutes', net.minutes); q.set('freqs', net.freqs.join(','));
      if (net.talkgroup) q.set('talkgroup', net.talkgroup);
    }
    return `/nets/sessions?${q}`;
  }
  function merge(res) {
    for (const s of res.items) {
      const old = items.get(s.due_ms);
      if (old && old.list) {
        s.list = old.list;
        const playing = player.list === s.list && player.open ? s.list[player.index] : null;
        playlist(s);
        const j = playing ? s.list.findIndex((r) => r.id === playing.id) : -1;
        if (j >= 0) player.index = j;
      }
      items.set(s.due_ms, s);
    }
  }
  async function load() {
    more.disabled = true;
    try {
      const res = await api(query(nextBefore ? { before: nextBefore } : {}));
      merge(res);
      nextBefore = res.next_before;
      render();
    } catch (e) { status.hidden = false; status.textContent = e.message; }
    more.disabled = false;
  }
  more.onclick = load;
  load();

  // Fetch again only what can have changed: sessions being transcribed, and
  // one on the air.
  const stopLive = whenStored('recordings', async () => {
    const now = Date.now();
    const busy = [...items.values()].filter((s) => recsOf(s).some((r) => r.transcript === 'pending') || now < s.due_ms + (net.minutes + TAIL) * 60000);
    try {
      for (const s of busy) merge(await api(query({ since: s.due_ms / 1000 - 1, before: s.due_ms / 1000 + 1 })));
    } catch (_) { return; }
    if (busy.length) render();
  });
  player.listeners.add(mark);
  return () => { player.listeners.delete(mark); stopLive(); };
}

// ----- writing one down -----
/** The part of a net the server saves. */
const netBody = (n) => ({ name: n.name, is_net: n.is_net, days: n.days, start_min: n.start_min, minutes: n.minutes, freqs: n.freqs, talkgroup: n.talkgroup, auto_transcribe: n.auto_transcribe, note: n.note });

function netForm(n, close) {
  const pad = (x) => String(x).padStart(2, '0');
  const name = h('input', { type: 'text', value: n.name, maxlength: 80, required: true, placeholder: 'Cowlitz County ACS' });
  const days = NET_DAYS.map((d, i) => h('input', { type: 'checkbox', checked: !!(n.days & (1 << i)), 'aria-label': NET_DAYS_LONG[i] }));
  const start = h('input', { type: 'time', required: true, value: `${pad(Math.floor(n.start_min / 60))}:${pad(n.start_min % 60)}` });
  const minutes = h('input', { type: 'number', min: 5, max: 360, required: true, value: n.minutes });
  const freqs = h('input', { type: 'text', required: true, inputmode: 'text', value: n.freqs.map((f) => MHZ(f, 4)).join(', '), placeholder: '147.26, 147.86' });
  const tg = h('input', { type: 'number', min: 1, value: n.talkgroup || '', placeholder: 'any' });
  const note = h('input', { type: 'text', maxlength: 500, value: n.note });
  const problem = h('span', { class: 'error', role: 'alert' });
  const form = h('form', { class: 'net-form' },
    h('label', { class: 'wide' }, 'Name', name),
    h('fieldset', { class: 'wide' }, h('legend', {}, 'Days'), h('div', { class: 'chips' }, days.map((b, i) => h('label', { class: 'check' }, b, NET_DAYS[i])))),
    h('label', {}, 'Starts (scanner’s local time)', start),
    h('label', {}, 'Usual length (minutes)', minutes),
    h('label', {}, 'Frequencies (MHz, commas between)', freqs),
    h('label', {}, 'DMR talkgroup number', tg),
    h('label', { class: 'wide' }, 'Note', note),
    h('div', { class: 'wide net-form-foot' }, h('button', { type: 'submit', class: 'primary' }, 'Save'), h('button', { type: 'button', onclick: close }, 'Cancel'), problem, h('span', { class: 'spacer' }),
      n.id !== null ? confirmButton('Delete', 'Delete this net?', async () => { await api(`/nets/${n.id}`, { method: 'DELETE' }); location.hash = '#/nets'; }, 'danger') : null));
  form.onsubmit = async (e) => {
    e.preventDefault();
    const [hh, mm] = start.value.split(':').map(Number);
    const body = netBody({
      ...n, name: name.value.trim(), days: days.reduce((a, b, i) => a | (b.checked ? 1 << i : 0), 0), start_min: hh * 60 + mm, minutes: Number(minutes.value),
      freqs: freqs.value.split(/[,\s]+/).filter(Boolean).map((x) => Math.round(parseFloat(x) * 1e6)), talkgroup: tg.value ? Number(tg.value) : null, note: note.value.trim(),
    });
    if (body.freqs.some((x) => !Number.isFinite(x))) { problem.textContent = 'Frequencies are numbers in MHz, such as 147.26.'; return; }
    try {
      const res = await api(n.id === null ? '/nets' : `/nets/${n.id}`, { method: n.id === null ? 'POST' : 'PUT', body });
      const to = `#/nets?net=${res.id}`;
      if (location.hash === to) route(); else location.hash = to;
    } catch (ex) { problem.textContent = ex.message; }
  };
  return h('section', { class: 'panel nets-panel' }, h('div', { class: 'panel-body' }, form));
}
