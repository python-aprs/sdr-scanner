// The Data page: everything decoded in one list, and the pictures.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ----- Data -----
// Its views: what the address calls each ('' is All), its name, the
// permission it takes, what draws it, and its Help section.
const DATA_VIEWS = [
  ['', 'All', null, 'viewAllData', 'data'],
  ['aprs', 'APRS', 'packets.view', 'viewPackets', 'packets'],
  ['winlink', 'Winlink', 'winlink.view', 'viewWinlink', 'winlink'],
  ['pictures', 'Pictures', 'data.view', 'viewPictures', 'pictures'],
  ['ft8', 'FT8', 'ft8.view', 'viewFt8', 'ft8'],
  ['raw', 'Raw', 'packets.view', 'viewPackets', 'packets'],
  ['unidentified', 'Unidentified', 'data.view', 'viewUnidentified', 'unidentified'],
];
// Each kind of entry: its name on the chart, and the view it leads to.
const DATA_KINDS = {
  aprs: ['APRS', 'aprs'], winlink: ['Winlink', 'winlink'], picture: ['Pictures', 'pictures'],
  ft8: ['FT8', 'ft8'], packets: ['Other packets', 'raw'], session: ['VARA, Modem73', 'raw'],
  unidentified: ['Unidentified', 'unidentified'],
};
const kindDot = (kind) => h('i', { class: `kind-dot k-${kind}`, 'aria-hidden': 'true' });

function viewData(root, params) {
  const draw = { viewAllData, viewPackets, viewWinlink, viewPictures, viewFt8, viewUnidentified };
  const mine = DATA_VIEWS.filter(([, , perm]) => perm && can(perm));
  // With one kind to see, the list of all is that one.
  if (!params.get('view') && new Set(mine.map((v) => v[4])).size === 1) params.set('view', mine[0][0]);
  const now = DATA_VIEWS.find(([v]) => v === (params.get('view') || '')) || DATA_VIEWS[0];
  // The filters every view has carry over from one to the next.
  const link = ([v, label]) => {
    const p = new URLSearchParams();
    if (v) p.set('view', v);
    for (const k of ['freq', 'tol', 'since', 'until', 'q']) if (params.get(k)) p.set(k, params.get(k));
    return h('a', { class: 'chip', href: `#/data?${p}`, 'aria-pressed': String(v === now[0]) }, label);
  };
  root.append(h('div', { class: 'page-title data-title' }, h('h1', {}, 'Data'), helpLink(now[4]),
    h('div', { class: 'chips' }, (mine.length > 1 ? [DATA_VIEWS[0], ...mine] : mine).map(link)),
    h('span', { class: 'muted', id: 'pk-count' })));
  if (now[2] && !can(now[2])) { root.append(privateNotice()); return null; }
  return draw[now[3]](root, params);
}

/** What a recording holds, in its row of the Recordings page. */
function dataTag(r) {
  if (!r.data || !can('data.view')) return null;
  if (r.data.kind === 'session') {
    const p = r.data.mode === 'Modem73'
      ? { view: 'raw', with: 'modem73', since: localInput(r.start_ns / 1e6), freq: MHZ(r.freq_hz, 4) }
      : { view: 'raw', with: 'vara', id: String(r.data.id) };
    return h('div', { class: 'call' }, h('a', {
      class: 'data-tag', href: `#/data?${new URLSearchParams(p)}`, title: 'See what was sent', onclick: (e) => e.stopPropagation(),
    }, kindDot('session'), r.data.mode));
  }
  if (r.data.kind === 'unidentified') {
    return h('div', { class: 'call' }, h('a', {
      class: 'data-tag', href: `#/data?view=unidentified&id=${r.data.id}`, title: 'Sounds like data, but nothing here could read it', onclick: (e) => e.stopPropagation(),
    }, kindDot('unidentified'), 'Unidentified data'));
  }
  return h('div', { class: 'call' }, h('a', {
    class: 'data-tag', href: `#/data?view=pictures&id=${r.data.id}`, title: 'See the picture in this recording', onclick: (e) => e.stopPropagation(),
  }, kindDot(r.data.kind), `Picture${r.data.mode ? ` (${r.data.mode})` : ''}`));
}

/** How far the decoder is behind, kept up to date. Nothing while it isn't,
 * or where nothing gets decoded. */
function decodeQueue() {
  const el = h('span', { class: 'muted decode-queue', role: 'status' });
  const show = async () => {
    if (!can('data.view') || document.visibilityState !== 'visible') return;
    let q;
    try { q = await api('/data/queue'); } catch (_) { el.textContent = ''; return; }
    const behind = q.since_ns ? Math.max(0, (Date.now() - q.since_ns / 1e6) / 1000) : 0;
    const age = behind < 60 ? `${Math.round(behind)} s` : behind < 5400 ? `${Math.round(behind / 60)} min` : `${Math.round(behind / 3600)} h`;
    el.textContent = q.waiting
      ? `Decoding: ${fmtCount(q.waiting)} recording${q.waiting === 1 ? '' : 's'} waiting, ${age} behind`
      : q.backfill ? `Looking through ${fmtCount(q.backfill)} older recordings` : '';
  };
  show();
  const timer = setInterval(show, 15000);
  return { el, stop: () => clearInterval(timer) };
}

/** `14:05` or `13:50 – 14:05` for two times (ns). */
const timeRange = (a, b) => hmFmt.formatRange(nsDate(a), nsDate(b));

/** A line of the list: when and where on the left, what it is, and buttons
 * or a picture on the right. */
function dataRow(kind, when, freqHz, head, body, side) {
  const name = freqHz ? channelName(freqHz) : '';
  return h('article', { class: `data-row k-${kind}` },
    h('div', { class: 'data-when mono' }, h('span', { class: 'at' }, when), freqHz ? h('span', { title: name || null }, MHZ(freqHz, 4)) : null),
    h('div', { class: 'data-main' }, h('div', { class: 'data-head' }, kindDot(kind), head), body),
    side ? h('div', { class: 'data-side' }, side) : null);
}

/** A button that plays the recording something was found in. */
const playSound = (d, label, title) => (d.recording && canPlay() ? h('button', { type: 'button', class: 'mini', onclick: async (e) => {
  const b = e.currentTarget;
  b.disabled = true;
  try {
    player.play([await api(`/recordings/${d.recording}`)], 0, { label, title });
  } catch (_) { b.textContent = 'The sound is gone'; return; }
  b.disabled = false;
} }, 'Play sound') : null);

/** A picture's own line or card. */
function pictureParts(d) {
  const x = d.detail || {};
  const cut = x.lines && x.height && x.lines < x.height;
  const facts = [x.width ? `${x.width} × ${x.height}` : null, fmtSecs((d.end_ns - d.start_ns) / 1e9)].filter(Boolean).join(' · ');
  const play = playSound(d, 'Picture', 'The sound this picture was sent as');
  const alt = `Picture received on ${MHZ(d.freq_hz, 4)} MHz, ${dayLabel(nsDate(d.start_ns))} ${timeFmt.format(nsDate(d.start_ns))}`;
  return {
    head: [h('strong', {}, 'Picture'), d.mode ? h('span', { class: 'badge' }, d.mode) : null,
      cut ? h('span', { class: 'badge prio', title: x.gaps ? 'The signal dropped out, so some lines are missing' : 'The signal ended or was lost before the picture did' }, `${x.gaps ? '' : 'First '}${Math.floor((100 * x.lines) / x.height)}%${x.gaps ? ' received' : ''}`) : null],
    facts,
    image: d.image_url
      ? h('a', { class: 'data-picture', href: d.image_url, target: '_blank', rel: 'noopener', title: 'Open full size' }, h('img', { src: d.image_url, alt, loading: 'lazy', width: x.width || null, height: x.height || null }))
      : h('p', { class: 'muted data-gone' }, 'The picture was deleted to make space.'),
    buttons: h('div', { class: 'data-buttons' }, play,
      d.recording && can('recordings.view') ? h('a', { class: 'mini-link', href: `#/recordings?id=${d.recording}` }, 'Recording') : null),
  };
}

/** What one data modem session was: its line's headline and a few words. */
function sessionParts(x, needle) {
  const d = x.detail || {};
  const badge = h('span', { class: 'badge' }, x.mode);
  const one = (n, what) => `${fmtCount(n)} ${what}${n === 1 ? '' : 's'}`;
  const secs = fmtSecs((x.end_ns - x.start_ns) / 1e9);
  switch (d.type) {
    case 'link': {
      const [a, b] = d.sent || [0, 0];
      const facts = !d.answered ? ['No answer heard']
        : [`${fmtBytes(a)} sent, ${fmtBytes(b)} back`, secs, d.ended ? null : 'its end wasn’t heard'];
      if (d.via && d.via.length) facts.push(`via ${d.via.join(', ')}`);
      return {
        head: [h('strong', {}, marked(d.from, needle), ' → ', marked(d.to, needle)), badge,
          d.missing ? h('span', { class: 'badge prio', title: 'Parts of it were damaged on the way to the scanner' }, one(d.missing, 'gap')) : null],
        facts: facts.filter(Boolean).join(' · '), opens: d.answered,
      };
    }
    case 'call': return { head: [h('strong', {}, marked(d.from, needle)), ' called everyone', badge], facts: d.count > 1 ? `${fmtCount(d.count)} times` : '' };
    case 'ping': return { head: [h('strong', {}, marked(d.from, needle)), ' tested whether ', h('strong', {}, marked(d.to, needle)), ' hears it', badge], facts: '' };
    case 'packets': return {
      head: [h('strong', {}, d.stations.length ? marked(d.stations.join(', '), needle) : 'Unknown stations'), badge],
      facts: [one(d.count, 'packet'), d.other && d.other.length ? one(d.other.length, 'other frame') : null, secs].filter(Boolean).join(' · '),
      packets: d.count > 0,
    };
    default: return {
      head: [h('strong', {}, 'Not decoded'), badge],
      facts: d.why === 'program' ? 'This scanner has no program to read it.' : 'The start of the link wasn’t heard, and nothing after it can be read without that.',
    };
  }
}
/** What the stations of a link sent each other, as a conversation. */
async function conversation(x) {
  const d = await api(`/data/${x.id}`);
  if (d.private) return h('p', { class: 'muted' }, 'This link passed Winlink mail. Seeing it takes the permission to read mail.');
  const { from, to, turns } = d.detail;
  if (!turns || !turns.length) return h('p', { class: 'muted' }, 'Nothing was sent.');
  // One station's transmissions in a row are one text.
  const said = [];
  for (const t of turns) {
    let last = said[said.length - 1];
    if (!last || last.from !== t.from) { last = { from: t.from, at: t.at, parts: [] }; said.push(last); }
    last.parts.push(t.hex === undefined ? h('span', { class: 'gap' }, '[part missing]') : t.text);
  }
  return said.map((s) => h('div', { class: `said said-${s.from}` },
    h('div', {}, h('strong', {}, s.from ? to : from), ' ', h('span', { class: 'muted mono' }, timeFmt.format(nsDate(d.start_ns + s.at * 1e9)))),
    h('pre', {}, s.parts)));
}
const recordingLink = (x) => (x.recording && can('recordings.view')
  ? h('div', { class: 'data-buttons' }, h('a', { class: 'mini-link', href: `#/recordings?id=${x.recording}` }, 'Recording')) : null);

/** Gives a line a button that opens `make()` under it. */
function folding(row, label, make) {
  const b = h('button', { type: 'button', class: 'mini', 'aria-expanded': 'false' }, label);
  const inside = h('div', { class: 'data-inside', hidden: true });
  row.append(h('div', { class: 'data-side' }, b), inside);
  b.onclick = async () => {
    const open = inside.hidden;
    if (open) {
      b.disabled = true;
      try { fill(inside, await make()); } catch (e) { fill(inside, h('p', { class: 'muted' }, e.message)); }
      b.disabled = false;
    }
    inside.hidden = !open;
    b.textContent = open ? 'Hide' : label;
    b.setAttribute('aria-expanded', String(open));
  };
  return row;
}

/** A data modem session's line. */
function sessionRow(x, needle, day) {
  const p = sessionParts(x, needle);
  const row = dataRow('session', (day ? `${dayLabel(nsDate(x.start_ns))} ` : '') + timeRange(x.start_ns, x.end_ns), x.freq_hz, p.head,
    [p.facts ? h('p', { class: 'muted data-facts' }, p.facts) : null, recordingLink(x)]);
  if (p.opens) return folding(row, 'Show what was sent', () => conversation(x));
  if (p.packets && can('packets.view')) {
    return folding(row, 'Show packets', async () => {
      const q = new URLSearchParams({ modem: x.mode, freq_min: String(x.freq_hz - 500), freq_max: String(x.freq_hz + 500), since: String(x.start_ns / 1e9 - 0.001), until: String(x.end_ns / 1e9 + 0.001), limit: '1000' });
      return (await api(`/packets?${q}`)).items.map((k) => h('p', { class: 'mono' }, h('span', { class: 'muted' }, timeFmt.format(nsDate(k.time_ns))), ' ', packetText(k, needle)));
    });
  }
  return row;
}

/** The chart above the list: a lane for each kind, over the last day or the
 * filters' time. */
function dataLanes(params) {
  const plot = h('div', { class: 'lanes' });
  const axis = h('div', { class: 'lanes-axis mono', 'aria-hidden': 'true' });
  const title = h('h2', {}, 'Last 24 hours');
  const el = h('section', { class: 'panel lanes-panel', hidden: true }, h('div', { class: 'panel-head' }, title), h('div', { class: 'lanes-body' }, plot, axis));
  const NS = 'http://www.w3.org/2000/svg';
  let thin = 2;
  const rect = (x, w, kind, label, strength) => {
    const r = document.createElementNS(NS, 'rect');
    r.setAttribute('x', x); r.setAttribute('width', Math.max(w, thin)); r.setAttribute('y', 5); r.setAttribute('height', 14);
    r.setAttribute('class', `k-${kind}`);
    r.style.opacity = strength;
    const t = document.createElementNS(NS, 'title');
    t.textContent = label;
    r.append(t);
    return r;
  };
  async function load() {
    const q = packetQuery(params);
    let res;
    try { res = await api(`/data/timeline?${q}`); } catch (_) { return; }
    if (params.get('since') || params.get('until')) title.textContent = 'Timeline';
    const { since_ms: t0, until_ms: t1, step_ms: step } = res;
    const x = (t) => (1000 * (t - t0)) / (t1 - t0);
    const day = t1 - t0 > 86400e3 * 1.5;
    const at = (t) => (day ? `${dayLabel(new Date(t))} ` : '') + hmFmt.format(new Date(t));
    el.hidden = !res.lanes.length;
    const width = axis.clientWidth || 800;
    thin = 2000 / width;   // 2 px
    const order = Object.keys(DATA_KINDS);
    const lanes = res.lanes.sort((a, b) => order.indexOf(a.kind) - order.indexOf(b.kind));
    fill(plot, lanes.map((l) => {
      const [name, v] = DATA_KINDS[l.kind];
      const svg = document.createElementNS(NS, 'svg');
      svg.setAttribute('viewBox', '0 0 1000 24'); svg.setAttribute('preserveAspectRatio', 'none'); svg.setAttribute('role', 'img');
      let total = 0;
      if (l.counts) {
        const most = Math.max(1, ...l.counts.map((c) => c[1]));
        for (const [t, n] of l.counts) {
          total += n;
          svg.append(rect(x(t), x(t0 + step) - 0.4, l.kind, `${fmtCount(n)} around ${at(t)}`, 0.3 + 0.7 * Math.sqrt(n / most)));
        }
      } else {
        total = l.spans.length;
        for (const [a, b] of l.spans) svg.append(rect(x(a), x(t0 + b - a), l.kind, at(a), 1));
      }
      svg.setAttribute('aria-label', `${name}: ${total ? fmtCount(total) : 'none'}`);
      const p = new URLSearchParams(params);
      p.set('view', v);
      if (l.kind === 'session') p.set('with', 'vara');
      return h('div', { class: 'lane' },
        h('a', { href: `#/data?${p}` }, kindDot(l.kind), name),
        svg,
        h('span', { class: 'mono lane-n' }, total ? fmtCount(total) : '–'));
    }));
    // Labels at round hours, or days, some 70 px apart.
    const steps = [300, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400, 172800, 604800, 2592000].map((s) => s * 1000);
    const every = steps.find((s) => ((t1 - t0) / s) * 70 < width) || steps[steps.length - 1];
    const tz = new Date(t1).getTimezoneOffset() * 60000;
    const marks = [];
    for (let t = Math.ceil((t0 - tz) / every) * every + tz; t < t1; t += every) {
      const pct = (100 * (t - t0)) / (t1 - t0);
      if (pct < 3 || pct > 97) continue;
      marks.push(h('span', { style: `left:${pct}%` }, every >= 86400e3 ? mdFmt.format(new Date(t)) : hmFmt.format(new Date(t))));
    }
    fill(axis, marks);
  }
  return { el, load };
}

/** Everything decoded, newest first. The far more numerous APRS packets,
 * other packets and FT8 messages are one line for each stretch between two
 * other entries; its button lists them in place. */
function viewAllData(root, params) {
  const needle = params.get('q') || '';
  const queue = decodeQueue();
  const { form } = packetFilters(params, 'Matches callsigns, packets, mail and modes, any case', queue.el);
  const lanes = dataLanes(params);
  const list = h('div', { class: 'data-list' });
  const status = h('div', { class: 'empty', hidden: true });
  const more = h('button', { type: 'button', hidden: true }, 'Load older');
  root.append(
    h('section', { class: 'panel' }, h('div', { class: 'panel-body' }, form)),
    lanes.el,
    h('section', { class: 'panel data-panel' }, list, status, h('div', { class: 'more' }, more)));

  const whole = new Map();
  const { sessionEl, received } = winlinkEls(needle, whole);
  let shown = [];        // { key, t (ns), day, json, item, el }, newest first
  let next = null;       // where the next page starts, a string of ns
  let loaded = false;
  const time = (x) => (x.count ? x.end_ns : x.start_ns);
  const keyOf = (x) => (x.count ? `${x.type} ${x.start_ns}` : `${x.type} ${x.id}`);

  const MANY = 50;
  /** Whether a packet is one of a session listed here. */
  const inSession = (p) => shown.some(({ item: s }) => s.type === 'winlink'
    && p.time_ns >= s.start_ns - 60e9 && p.time_ns <= s.end_ns + 60e9
    && ((p.source === s.caller && p.dest === s.called) || (p.source === s.called && p.dest === s.caller)));
  async function members(g) {
    const q = packetQuery(params);
    q.delete('q');
    // A little room for what the numbers lose on the way.
    q.set('since', String(g.start_ns / 1e9 - 0.001)); q.set('until', String(g.end_ns / 1e9 + 0.001));
    q.set('limit', '1000');
    if (g.type !== 'ft8') { q.set('ui', String(g.type === 'aprs')); if (needle) q.set('q', needle); }
    const res = await api(`/${g.type === 'ft8' ? 'ft8' : 'packets'}?${q}`);
    const text = (x) => (g.type === 'ft8' ? marked(x.message, needle) : packetText(x, needle));
    const items = res.items.filter((x) => (g.type === 'ft8' ? x.message.toLowerCase().includes(needle.toLowerCase()) : g.type === 'aprs' || (!inSession(x) && !(x.modem && can('data.view')))));
    const p = new URLSearchParams(params);
    p.set('view', DATA_KINDS[g.type][1]);
    if (g.type !== 'ft8') { p.set('since', localInput(g.start_ns / 1e6)); p.set('until', localInput(g.end_ns / 1e6 + 1000)); }
    return [
      ...items.slice(0, MANY).map((x) => h('p', { class: 'mono' }, h('span', { class: 'muted' }, timeFmt.format(nsDate(x.time_ns))), ' ', text(x))),
      g.count > MANY ? h('p', {}, h('a', { href: `#/data?${p}` }, g.type === 'ft8' ? 'More under FT8' : `See all ${fmtCount(g.count)}`)) : null,
    ];
  }

  function rowOf(x) {
    if (x.count) {
      const one = x.count === 1;
      const what = { aprs: one ? 'APRS packet' : 'APRS packets', ft8: one ? 'FT8 message' : 'FT8 messages', packets: one ? 'other packet' : 'other packets' }[x.type];
      const row = dataRow(x.type, timeRange(x.start_ns, x.end_ns), x.freq_hz,
        h('span', {}, `${fmtCount(x.count)} ${what} from ${x.stations === 1 ? 'one station' : `${fmtCount(x.stations)} stations`}`));
      row.classList.add('many');
      return folding(row, x.type === 'ft8' ? 'Show messages' : one ? 'Show it' : 'Show packets', () => members(x));
    }
    if (x.type === 'winlink') {
      const row = dataRow('winlink', timeRange(x.start_ns, x.end_ns), x.freq_hz,
        [h('strong', {}, marked(x.caller, needle), ' → ', marked(x.called, needle)), h('span', { class: 'badge' }, 'Winlink'), x.modem ? h('span', { class: 'badge', title: 'What it was sent with' }, x.modem) : null],
        x.transfers.map((t) => h('p', { class: 'data-mail' },
          marked(t.message.subject || t.message.title || 'No subject received', needle), ' ',
          h('span', { class: 'muted' }, t.message.to.length === 1 ? `to ${t.message.to[0]} ` : t.message.to.length ? `to ${t.message.to.length} people ` : ''),
          received(t, t.message).badge)));
      return folding(row, 'Read mail', () => sessionEl(x));
    }
    if (x.kind === 'session') return sessionRow(x, needle);
    if (x.kind === 'unidentified') return unidentifiedRow(x);
    const p = pictureParts(x);
    return dataRow(x.kind, timeRange(x.start_ns, x.start_ns), x.freq_hz, p.head,
      [h('p', { class: 'muted data-facts' }, p.facts), p.buttons], p.image);
  }

  /** Put a page's entries in, in place of those of the same time. Lines
   * that didn't change stay as they are, opened or not. */
  function show(items, from) {
    const old = new Map(shown.map((e) => [e.key, e]));
    const fresh = items.map((x) => {
      const key = keyOf(x), json = JSON.stringify(x), was = old.get(key);
      if (was && was.json === json) return was;
      // One that is open stays open: only its count and time go on.
      if (was && was.el.querySelector('.data-inside:not([hidden])')) {
        if (!x.count) return was;
        const e = { ...was, t: time(x), json, item: x };
        const anew = rowOf(x);
        e.el.querySelector('.data-head').replaceWith(anew.querySelector('.data-head'));
        e.el.querySelector('.data-when').replaceWith(anew.querySelector('.data-when'));
        return e;
      }
      return { key, t: time(x), json, item: x, day: dayLabel(nsDate(time(x))), el: rowOf(x) };
    });
    const keys = new Set(fresh.map((e) => e.key));
    const lo = from.lo === null ? -Infinity : from.lo;
    const rest = shown.filter((e) => !keys.has(e.key) && (e.t < lo || e.t >= from.hi));
    shown = [...rest, ...fresh].sort((a, b) => b.t - a.t);
    let day = null;
    const kids = [];
    for (const e of shown) {
      if (e.day !== day) { day = e.day; kids.push(h('h2', { class: 'data-day' }, day)); }
      kids.push(e.el);
    }
    // Moving a line closes nothing, but only move what has to.
    const now = [...list.children];
    if (now.length !== kids.length || kids.some((k, i) => k !== now[i] && !(k.matches('h2') && now[i].matches('h2') && k.textContent === now[i].textContent))) list.replaceChildren(...kids);
    status.hidden = shown.length > 0;
    status.textContent = [...packetQuery(params).keys()].length ? 'Nothing matches.' : 'Nothing decoded yet.';
    more.hidden = next === null;
  }
  async function load(older) {
    const q = packetQuery(params);
    if (older && next !== null) q.set('before', next);
    const hi = older ? Number(next) : Infinity;
    try {
      const res = await api(`/data?${q}`);
      if (older || !loaded) next = res.next_before;
      loaded = true;
      show(res.items, { hi, lo: res.next_before === null ? null : Number(res.next_before) });
    } catch (e) {
      status.hidden = false; status.textContent = e.message;
    }
  }
  more.onclick = async () => { more.disabled = true; await load(true); more.disabled = false; };
  load(false);
  lanes.load();
  if (params.get('until')) return queue.stop;
  // Packets come in all the time: a picture shows at once, the count of
  // packets catches up now and then.
  let last = Date.now(), later = null;
  const refresh = () => { last = Date.now(); later = null; lanes.load(); return load(false); };
  const soon = () => { if (!later) later = setTimeout(refresh, Math.max(0, 20000 - (Date.now() - last))); };
  const stops = [whenStored('data', refresh), whenStored('packets', soon), whenStored('ft8', soon), queue.stop];
  return () => { stops.forEach((f) => f()); clearTimeout(later); };
}

// ----- VARA links, unidentified data -----
/** The Raw view of what VARA sent: one line a link, call or test. */
const viewLinks = (root, params) => viewOneKind(root, params, {
  only: { kind: 'session', modem: MODEMS.vara[1] },
  hint: 'Matches callsigns and the text sent, any case',
  row: (d) => sessionRow(d, params.get('q') || '', true),
  none: 'No VARA heard yet.', noMatch: 'No VARA links match.', gone: 'That link is gone.',
});
/** What sounds like data, but nothing here could read. */
const viewUnidentified = (root, params) => viewOneKind(root, params, {
  only: { kind: 'unidentified' },
  hint: 'Matches the channel’s name, any case',
  row: (d) => unidentifiedRow(d, true),
  none: 'Nothing yet. Steady signals that sound like data, but that nothing here can read, show up here.',
  noMatch: 'Nothing matches.', gone: 'That is gone.',
});
function unidentifiedRow(x, day) {
  const d = x.detail || {};
  const facts = [d.count > 1 ? `${fmtCount(d.count)} recordings` : null, fmtSecs(d.secs), `${fmtCount(d.low_hz)} to ${fmtCount(d.high_hz)} Hz`];
  return dataRow('unidentified', (day ? `${dayLabel(nsDate(x.start_ns))} ` : '') + timeRange(x.start_ns, x.end_ns), x.freq_hz, h('strong', {}, 'Unidentified data'),
    [h('p', { class: 'muted data-facts' }, facts.filter(Boolean).join(' · ')),
      h('div', { class: 'data-buttons' }, playSound(x, 'Unidentified data', 'What it sounded like'),
        x.recording && can('recordings.view') ? h('a', { class: 'mini-link', href: `#/recordings?id=${x.recording}` }, 'Recording') : null)]);
}

/** A list of one kind of entry, newest first. */
function viewOneKind(root, params, of) {
  const queue = decodeQueue();
  const { form } = packetFilters(params, of.hint, queue.el);
  const list = h('div', { class: 'data-list' });
  const status = h('div', { class: 'empty', hidden: true });
  const more = h('button', { type: 'button', hidden: true }, 'Load older');
  // Opened from a recording or a session: that entry first.
  const picked = Number(params.get('id')) || null;
  const bare = new URLSearchParams(params);
  bare.delete('id');
  root.append(h('section', { class: 'panel' }, h('div', { class: 'panel-body' }, form)),
    h('p', { class: 'more', hidden: !picked }, h('a', { href: `#/data?${bare}` }, 'Show the newest')),
    h('section', { class: 'panel data-panel' }, list, status, h('div', { class: 'more' }, more)));
  const shown = new Set();
  let next = null, loaded = false;
  async function load(older) {
    const q = packetQuery(params);
    for (const [k, v] of Object.entries(of.only)) q.set(k, v);
    try {
      if (older) q.set('before', next);
      // A little room: numbers this long lose their last digits.
      else if (picked) q.set('before', String((await api(`/data/${picked}`)).start_ns + 1000));
      const res = await api(`/data?${q}`);
      if (older || !loaded) next = res.next_before;
      const fresh = res.items.filter((d) => !shown.has(d.id));
      fresh.forEach((d) => shown.add(d.id));
      const rows = fresh.map(of.row);
      if (older) list.append(...rows); else list.prepend(...rows);
      if (picked && !loaded && fresh[0] && fresh[0].id === picked) { const b = rows[0].querySelector('.data-side button'); if (b) b.click(); }
      loaded = true;
      $('#pk-count').textContent = shown.size ? `${fmtCount(shown.size)}${next === null ? '' : '+'} shown` : '';
      status.hidden = shown.size > 0;
      status.textContent = [...packetQuery(params).keys()].length ? of.noMatch : of.none;
      more.hidden = next === null;
    } catch (e) {
      status.hidden = false; status.textContent = e.status === 404 ? of.gone : e.message;
    }
  }
  more.onclick = async () => { more.disabled = true; await load(true); more.disabled = false; };
  load(false);
  const stop = params.get('until') || picked ? null : whenStored('data', () => load(false));
  return () => { queue.stop(); if (stop) stop(); };
}

// ----- Pictures -----
function viewPictures(root, params) {
  const queue = decodeQueue();
  const { form } = packetFilters(params, 'Matches the mode and the channel’s name, any case', queue.el);
  const list = h('div', { class: 'pictures' });
  const status = h('div', { class: 'empty', hidden: true });
  const more = h('button', { type: 'button', hidden: true }, 'Load older');
  // Opened from a recording: that picture first, and those before it.
  const picked = Number(params.get('id')) || null;
  const bare = new URLSearchParams(params);
  bare.delete('id');
  const newest = h('p', { class: 'more', hidden: !picked }, h('a', { href: `#/data?${bare}` }, 'Show the newest'));
  root.append(h('section', { class: 'panel' }, h('div', { class: 'panel-body' }, form)), newest, list, status, h('div', { class: 'more' }, more));
  const shown = new Set();
  let next = null, loaded = false;
  function card(d) {
    const p = pictureParts(d);
    return h('article', { class: `panel picture${d.id === picked ? ' selected' : ''}` }, p.image,
      h('div', { class: 'picture-text' },
        h('div', { class: 'data-head' }, p.head.slice(1)),
        h('div', { class: 'mono' }, `${dayLabel(nsDate(d.start_ns))} ${timeFmt.format(nsDate(d.start_ns))}`),
        h('div', { class: 'muted' }, [MHZ(d.freq_hz, 4), d.channel || channelName(d.freq_hz), p.facts].filter(Boolean).join(' · ')),
        p.buttons));
  }
  async function load(older) {
    const q = packetQuery(params);
    q.set('kind', 'picture');
    q.set('limit', '24');
    try {
      if (older) q.set('before', next);
      else if (picked) q.set('before', String((await api(`/data/${picked}`)).start_ns + 1000));
      const res = await api(`/data?${q}`);
      if (older || !loaded) next = res.next_before;
      loaded = true;
      const fresh = res.items.filter((d) => !shown.has(d.id));
      fresh.forEach((d) => shown.add(d.id));
      if (older) list.append(...fresh.map(card)); else list.prepend(...fresh.map(card));
      $('#pk-count').textContent = shown.size ? `${fmtCount(shown.size)}${next === null ? '' : '+'} shown` : '';
      status.hidden = shown.size > 0;
      status.textContent = [...packetQuery(params).keys()].length
        ? 'No pictures match.'
        : 'No pictures yet. Slow-scan TV heard on any FM or SSB channel shows up here.';
      more.hidden = next === null;
    } catch (e) {
      status.hidden = false; status.textContent = e.status === 404 ? 'That picture is gone.' : e.message;
    }
  }
  more.onclick = async () => { more.disabled = true; await load(true); more.disabled = false; };
  load(false);
  const stop = params.get('until') || picked ? null : whenStored('data', () => load(false));
  return () => { queue.stop(); if (stop) stop(); };
}
