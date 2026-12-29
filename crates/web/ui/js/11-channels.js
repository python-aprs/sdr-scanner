// The Channels pages: the list, and a page per frequency to name, describe
// and comment on it.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ----- Channels -----
// state.channels is what the scanner watches; the channel list proper (what
// people edit: names, notes, tones, radio settings) comes from
// /api/v1/channels/entries. An entry writes frequencies as config files do,
// "146.5200 MHz".
const FREQ_UNITS = { hz: 1, khz: 1e3, mhz: 1e6, ghz: 1e9 };
/** An entry's "146.5200 MHz" or "-600 kHz" in Hz. */
function toHz(v) {
  const m = /^\s*([-+]?[\d.]+)\s*([a-z]*)\s*$/i.exec(String(v));
  return m ? Math.round(Number(m[1]) * (FREQ_UNITS[m[2].toLowerCase() || 'hz'] || NaN)) : NaN;
}
/** Hz as someone would type it in this unit: no trailing zeros. */
const inUnit = (v, unit) => (v === undefined || v === null || v === '' ? '' : String(Number((toHz(v) / FREQ_UNITS[unit]).toFixed(6))));
const canLabel = () => can('channels.label') || can('channels.edit');
const channelHref = (hz) => `#/channels?freq=${MHZ(hz, 5).replace(/0$/, '')}`;
const kHz = (hz) => `${Number((hz / 1e3).toFixed(3))} kHz`;
const ENTRY_KINDS = { channel: 'Channel', repeater: 'Repeater', lockout: 'Never recorded' };
const ENTRY_MODES = [['nbfm', 'FM (digital voice is found by itself)'], ['afsk1200', 'Packet (1200 baud)'], ['usb', 'USB'], ['lsb', 'LSB'], ['dmr', 'DMR'], ['ysf', 'System Fusion'], ['dstar', 'D-STAR']];

// What RepeaterBook says about a repeater is corrected there, so entries
// from it link to the listing and lock those fields (the server does too).
const fromRepeaterBook = (x) => (x.source || '').split('+').some((s) => s.trim() === 'RepeaterBook');
const siteName = (s) => s.name || [s.call, s.location].filter(Boolean).join(' ');
/** The listing (`id` is "41-123"), or while its id isn't known, its callsign's listings. */
function repeaterBookUrl(id, call) {
  const at = 'https://www.repeaterbook.com/repeaters/';
  if (id) { const [state, n] = id.split('-'); return `${at}details.php?state_id=${state}&ID=${n}`; }
  return call ? `${at}callResult.php?call=${encodeURIComponent(call.split('/')[0].trim())}` : 'https://www.repeaterbook.com/';
}
const outLink = (href, text) => h('a', { href, target: '_blank', rel: 'noopener' }, text);
/** An entry's id at RepeaterBook from what someone pasted: the listing's address, or the id. */
function listingId(text) {
  const t = text.trim();
  if (!t) return undefined;
  const q = /[?&]/.test(t) ? new URLSearchParams(t.slice(t.indexOf('?') + 1)) : null;
  const id = q ? `${q.get('state_id')}-${q.get('ID')}` : t;
  if (!/^[A-Za-z0-9]+-\d+$/.test(id)) throw new Error('Paste the address of the repeater’s page on RepeaterBook.');
  return id;
}
/** The repeaters sharing an entry's output, if several do: those of the list, then those added here. */
function sharing(x) {
  const sites = x.sites || [];
  const own = { name: x.name, call: x.call, tone: x.tone, dcs: x.dcs, repeaterbook: x.repeaterbook };
  return sites.length && sites.every((s) => s.local) ? [own, ...sites] : sites;
}

/** What a frequency goes by: the first repeater on it, or its name. */
const shownName = (x) => (sharing(x).length ? siteName(sharing(x)[0]) : x.name) || null;

/** Loads the channel list, and again when someone changes it. */
function channelList(changed) {
  const list = { entries: [], comments: {}, band: null, error: null };
  let stopped = false;
  list.load = async () => {
    try {
      const v = await api('/channels/entries');
      list.entries = v.entries; list.comments = Object.fromEntries(v.comments); list.band = v; list.error = null;
    } catch (e) { list.error = e; }
    if (!stopped) changed();
  };
  /** The entry a watched frequency comes from: a repeater's for its input too. */
  list.at = (hz) => list.entries.find((e) => e.entry.kind !== 'lockout' && (Math.abs(e.freq_hz - hz) < 2 || Math.abs((e.input_hz || 0) - hz) < 2));
  list.commentsOn = (hzs) => hzs.reduce((n, f) => n + (list.comments[Math.round(f)] || 0), 0);
  const listener = (kind) => { if (kind === 'channels') list.load(); };
  live.listeners.add(listener);
  list.stop = () => { stopped = true; live.listeners.delete(listener); };
  return list;
}

function viewChannels(root, params) {
  const freq = parseFloat(params.get('freq')) * 1e6;
  if (freq) return channelPage(root, freq);
  return channelsPage(root);
}

/** Lock out, priority and reset: they work at once and for everyone.
 * `after` is called when one is done. */
function channelButtons(c, after) {
  const run = (fn) => async (e) => {
    e.stopPropagation();
    const b = e.currentTarget; b.disabled = true;
    try { await fn(); after(); } catch (ex) { b.disabled = false; b.textContent = ex.message; }
  };
  return [
    // Locking out stops decoding and recording for everyone, so it asks
    // first. (To silence a channel just for yourself, use its Mute on
    // the Live page.)
    c.kind === 'lockout' ? null : c.locked_out
      ? h('button', { type: 'button', class: 'mini', onclick: run(() => editChannel(c.freq_hz, { locked_out: false })) }, 'Unlock')
      : lockOutButton(c, after),
    c.kind === 'lockout' ? null : h('button', { type: 'button', class: 'mini', onclick: run(() => editChannel(c.freq_hz, { priority: !c.priority })) }, c.priority ? 'No priority' : 'Priority'),
    c.overridden ? h('button', { type: 'button', class: 'mini', title: 'Back to what the channel list says', onclick: run(() => resetChannel(c.freq_hz)) }, c.kind === 'lockout' ? 'Remove' : 'Reset') : null,
  ];
}

// The first click asks, the second (within 4 s) locks out. The buttons are
// rebuilt on every status update, so the question is kept here rather than
// on the button.
const lockingOut = { freq: null, timer: null };
function lockOutButton(c, after) {
  const b = h('button', {
    type: 'button', class: 'mini danger',
    title: 'Stop decoding and recording this channel for everyone. To silence it just for you, use Mute on the Live page',
    onclick: async (e) => {
      e.stopPropagation();
      clearTimeout(lockingOut.timer);
      if (lockingOut.freq !== c.freq_hz) {
        lockingOut.freq = c.freq_hz;
        lockingOut.timer = setTimeout(() => { lockingOut.freq = null; after(); }, 4000);
        after();
        return;
      }
      lockingOut.freq = null;
      b.disabled = true;
      try { await editChannel(c.freq_hz, { locked_out: true }); after(); } catch (ex) { b.disabled = false; b.textContent = ex.message; }
    },
  }, lockingOut.freq === c.freq_hz ? 'Lock out for everyone?' : 'Lock out');
  return b;
}

function channelBadges(c, onAirNow) {
  return [
    onAirNow ? h('span', { class: 'badge live' }, 'On air') : null,
    c.priority ? h('span', { class: 'badge prio' }, 'Priority') : null,
    c.locked_out ? h('span', { class: 'badge lock' }, 'Locked out') : null,
    c.record === false ? h('span', { class: 'badge', title: 'Plays live, but isn’t recorded' }, 'Live only') : null,
    c.transcribe ? h('span', { class: 'badge', title: 'Each recording is transcribed' }, 'Transcribed') : null,
    c.wide_audio ? h('span', { class: 'badge', title: 'Recorded up to 6.8 kHz instead of 3.4, for data modes that need it' }, 'Wide audio') : null,
    c.unwatched ? h('span', { class: 'badge', title: 'In the list, but the scanner isn’t watching it: it is in a range that is never recorded, or outside what the receiver covers' }, 'Not watched') : null,
    c.spur ? h('span', { class: 'badge', title: 'Locked out automatically: a carrier that stayed on with a steady level, like a birdie or a beacon. Reset or Remove to unlock.' }, 'Spur') : null,
    c.overridden && !c.spur ? h('span', { class: 'badge', title: 'Lock out or Priority was set with its button; Reset goes back to what the channel list says' }, 'Overridden') : null,
  ];
}

const activeChannels = () => new Set(((state.status && state.status.active) || []).map((a) => {
  const c = channelAt(a.freq_hz); return c ? c.freq_hz : null;
}));

/** A list entry nothing watches, as the channels the scanner watches look. */
function unwatched(e, band) {
  const x = e.entry;
  return {
    freq_hz: e.freq_hz, name: shownName(x), kind: x.kind === 'repeater' ? 'repeater_output' : 'channel', mode: x.mode || '',
    bandwidth_hz: toHz(x.bandwidth || band.bandwidth), priority: !!x.priority, pair_hz: e.input_hz, unwatched: true,
  };
}

// ----- the list -----
function channelsPage(root) {
  const adding = h('div', { hidden: true });
  const count = h('span', { class: 'muted', id: 'ch-count' });
  const list = channelList(render);
  const openForm = (el) => { adding.hidden = !el; adding.replaceChildren(el || ''); if (el) { const i = adding.querySelector('input'); if (i) i.focus(); } };
  const add = canLabel() ? h('button', { type: 'button', onclick: () => openForm(adding.hidden && list.band ? entryForm(list, null, null, () => openForm(null), (e) => { location.hash = e.kind === 'lockout' ? '#/channels' : channelHref(toHz(e.output || e.freq)); openForm(null); }) : null) }, 'Add a channel') : null;
  root.append(h('div', { class: 'page-title' }, h('h1', {}, 'Channels'), helpLink('channels'), count, h('span', { class: 'spacer' }), add), adding);
  const filters = [['named', 'Named'], ['repeaters', 'Repeaters'], ['all', 'All'], ['grid', 'Grid'], ['priority', 'Priority'], ['locked', 'Locked out'], ['comments', 'Commented']];
  let filter = 'named', page = 0;
  const PAGE = 50;
  const search = h('input', { type: 'search', placeholder: 'Search names, notes, MHz', 'aria-label': 'Search channels' });
  const chips = h('div', { class: 'chips' }, filters.map(([k, t]) =>
    h('button', { type: 'button', class: 'chip', 'aria-pressed': String(k === filter), onclick: () => setFilter(k) }, t)));
  function setFilter(k) {
    filter = k; page = 0;
    chips.querySelectorAll('.chip').forEach((c, i) => c.setAttribute('aria-pressed', String(filters[i][0] === k)));
    render();
  }
  const tbody = h('tbody');
  const ranges = h('div', { class: 'ch-ranges' });
  root.append(
    h('section', { class: 'panel' },
      h('div', { class: 'panel-head' }, chips, h('span', { class: 'spacer' }), search),
      h('div', { class: 'table-wrap' }, h('table', { class: 'stack channels-table' },
        h('thead', {}, h('tr', {}, ['Frequency', 'Name', 'Type', 'Mode', 'Bandwidth', '', 'Pair', can('channels.edit') ? 'Change' : ''].map((t) => h('th', {}, t)))),
        tbody))),
    ranges, channelFiles(list));
  const pager = h('div', { class: 'pager' });
  root.querySelector('.channels-table').parentElement.after(pager);
  search.oninput = () => { page = 0; render(); };

  function matches(c) {
    switch (filter) {
      case 'named': if (!c.name) return false; break;
      case 'repeaters': if (!c.kind.startsWith('repeater')) return false; break;
      case 'grid': if (c.kind !== 'grid') return false; break;
      case 'priority': if (!c.priority) return false; break;
      case 'locked': if (!c.locked_out) return false; break;
      case 'comments': if (!list.commentsOn([c.freq_hz])) return false; break;
      default: break;
    }
    const q = search.value.trim().toLowerCase();
    if (!q || MHZ(c.freq_hz, 4).includes(q)) return true;
    const x = (list.at(c.freq_hz) || { entry: {} }).entry;
    const sites = (c.sites || []).map((st) => `${st.name} ${st.tone || ''}`);
    return [c.name, ...sites, x.notes, x.tone, x.dcs, x.call, x.location].filter(Boolean).join(' ').toLowerCase().includes(q);
  }

  /** Watched channels, and what's in the list but not watched. */
  function rowsOf() {
    const have = new Set(state.channels.map((c) => Math.round(c.freq_hz)));
    const rest = list.entries.filter((e) => e.entry.kind !== 'lockout' && !have.has(e.freq_hz));
    // Comments on frequencies nothing else is known about.
    const known = new Set([...have, ...rest.map((e) => e.freq_hz)]);
    const only = Object.keys(list.comments).map(Number).filter((f) => !known.has(f))
      .map((f) => ({ freq_hz: f, name: null, kind: 'none', mode: '', bandwidth_hz: 0 }));
    return [...state.channels, ...rest.map((e) => unwatched(e, list.band)), ...only];
  }

  function render() {
    const active = activeChannels();
    const rows = rowsOf().filter(matches).sort((a, b) => a.freq_hz - b.freq_hz);
    count.textContent = list.error ? list.error.message : `${fmtCount(rows.length)} of ${fmtCount(state.channels.length)} watched`;
    page = Math.max(0, Math.min(page, Math.ceil(rows.length / PAGE) - 1));
    const from = page * PAGE, shown = rows.slice(from, from + PAGE);
    drawPager(rows.length, from, shown.length);
    tbody.replaceChildren(...(rows.length ? shown.map((c) => row(c, active)) :
      [h('tr', {}, h('td', { colspan: 8, class: 'empty' }, 'No channels match.'))]));
    renderRanges();
  }

  // Drawn again only when it changes: the status redraws the list every second.
  let paged = '';
  function drawPager(all, from, n) {
    if (paged === `${all} ${from}`) return;
    paged = `${all} ${from}`;
    const go = (by) => () => { page += by; render(); root.scrollIntoView(); };
    fill(pager, all <= PAGE ? null : [
      h('button', { type: 'button', disabled: from === 0, onclick: go(-1) }, 'Previous'),
      h('span', { class: 'muted' }, `${fmtCount(from + 1)}–${fmtCount(from + n)} of ${fmtCount(all)}`),
      h('button', { type: 'button', disabled: from + n >= all, onclick: go(1) }, 'Next')]);
  }

  function row(c, active) {
    const e = list.at(c.freq_hz);
    const said = list.commentsOn([c.freq_hz]);
    const notes = e && c.kind !== 'repeater_input' && e.entry.notes;
    return h('tr', {
      class: `clickable${active.has(c.freq_hz) ? ' is-active' : ''}`,
      onclick: (ev) => { if (!ev.target.closest('a, button')) location.hash = channelHref(c.freq_hz); },
    },
    h('td', { class: 'mono' }, can('recordings.view') ? h('a', { class: 'freq-link', href: `#/recordings?freq=${MHZ(c.freq_hz, 4)}`, title: 'Recordings on this channel' }, MHZ(c.freq_hz, 4)) : MHZ(c.freq_hz, 4)),
    h('td', { class: 'grow' }, h('a', { class: c.name ? 'ch-link' : 'ch-link muted', href: channelHref(c.freq_hz) }, c.name || unnamed(c)),
      said ? h('span', { class: 'badge', title: 'Comments' }, `${said} comment${said === 1 ? '' : 's'}`) : null,
      // The other repeaters on it, told apart by tone.
      c.sites && c.sites.length > 1 ? h('ul', { class: 'sites' }, c.sites.slice(1).map((st) =>
        h('li', {}, h('span', { class: 'mono' }, st.tone || 'no tone'), ' ', st.name))) : null,
      notes ? h('div', { class: 'muted ch-notes-line' }, notes) : null),
    h('td', {}, kindLabel[c.kind] || ''),
    h('td', {}, c.mode.toUpperCase()),
    h('td', { class: 'mono' }, c.bandwidth_hz ? kHz(c.bandwidth_hz) : ''),
    h('td', {}, channelBadges(c, active.has(c.freq_hz))),
    h('td', { class: 'mono' }, c.pair_hz ? h('a', { href: channelHref(c.pair_hz) }, `${c.kind === 'repeater_output' ? 'in' : 'out'} ${MHZ(c.pair_hz, 4)}`) : null),
    h('td', { class: 'actions' }, can('channels.edit') && !c.unwatched && c.kind !== 'none' ? channelButtons(c, render) : null));
  }

  // Ranges the list says never to record. Kept as they are while one is
  // being edited.
  let drawn = null;
  function renderRanges() {
    if (drawn === list.entries) return;
    drawn = list.entries;
    const all = list.entries.filter((e) => e.entry.kind === 'lockout').sort((a, b) => a.freq_hz - b.freq_hz);
    if (!all.length) { ranges.replaceChildren(); return; }
    ranges.replaceChildren(h('section', { class: 'panel' },
      h('div', { class: 'panel-head' }, h('h2', {}, 'Never recorded')),
      h('div', { class: 'table-wrap' }, h('table', { class: 'stack ranges-table' }, h('tbody', {}, all.map((e) => h('tr', {},
        h('td', { class: 'mono' }, `${MHZ(e.freq_hz, 4)}${e.entry.stop ? ` to ${MHZ(toHz(e.entry.stop), 4)}` : ''}`),
        h('td', { class: 'grow' }, e.entry.reason || h('span', { class: 'muted' }, 'No reason given')),
        h('td', { class: 'actions' }, can('channels.edit') ? h('button', { type: 'button', class: 'mini', onclick: () => {
          openForm(entryForm(list, e, null, () => openForm(null), () => openForm(null)));
          adding.scrollIntoView({ block: 'nearest' });
        } }, 'Edit') : null))))))));
  }

  const listener = (kind) => { if (kind === 'status') render(); };
  live.listeners.add(listener);
  render();
  list.load();
  return () => { live.listeners.delete(listener); list.stop(); };
}

// ----- the list as a file -----
function channelFiles(list) {
  const body = h('div', { class: 'panel-body access-file' },
    h('p', { class: 'muted' }, 'The channels, repeaters and ranges here as a config file (TOML): to keep a copy, change in an editor, or load into another scanner. Comments aren’t in it, nor are repeaters from RepeaterBook, whose data may not be passed on.'),
    h('div', {}, downloadLink(`${API}/channels/export`, 'Download', 'Download the channel list (.toml)')));
  if (can('channels.edit')) {
    const mode = h('select', {},
      h('option', { value: 'update' }, 'Add new ones and update those here'),
      h('option', { value: 'add' }, 'Only add ones on new frequencies'),
      h('option', { value: 'replace' }, 'Replace the whole list'));
    const file = h('input', { type: 'file', accept: '.toml,application/toml,text/plain' });
    const plan = h('div', { role: 'status' });
    let text = null, asked = 0;
    const send = (dry) => api(`/channels/import?mode=${mode.value}${dry ? '&dry_run=true' : ''}`, { method: 'POST', text });
    const show = (x, done) => fill(plan,
      x.left_out.length ? h('details', { class: 'left-out' }, h('summary', {}, `${x.left_out.length} left out`), h('ul', { class: 'plan' }, x.left_out.map((l) => h('li', {}, l)))) : null,
      done ? h('p', { class: 'ok' }, `Loaded: ${changesCount(x.changes)}. Each can be undone on its channel’s page.`)
        : x.changes.length ? [h('p', {}, `${changesCount(x.changes)}:`), h('ul', { class: 'plan ch-plan' }, x.changes.map((c) => h('li', {}, changeText(c)))),
          h('button', { type: 'button', class: 'primary', onclick: async (e) => {
            e.currentTarget.disabled = true;
            try { const r = await send(false); await loadChannels(); show(r, true); file.value = ''; list.load(); } catch (ex) { fill(plan, h('p', { class: 'error' }, ex.message)); }
          } }, 'Make these changes')]
          : h('p', {}, 'Nothing in it is different from here.'));
    const preview = async () => {
      if (!file.files[0]) return;
      const mine = ++asked;
      try {
        text = await file.files[0].text();
        const x = await send(true);
        if (mine === asked) show(x, false);
      } catch (ex) { fill(plan, h('p', { class: 'error' }, ex.message)); }
    };
    file.onchange = preview; mode.onchange = preview;
    body.append(h('label', { class: 'muted' }, 'Load one (you see the changes first)', file), h('label', { class: 'muted' }, 'What to do with it', mode), plan);
  }
  return h('details', { class: 'ch-files' }, h('summary', {}, can('channels.edit') ? 'Load or download the list' : 'Download the list'), h('section', { class: 'panel' }, body));
}

function changesCount(changes) {
  const n = (f, word) => { const k = changes.filter(f).length; return k ? `${fmtCount(k)} ${word}` : null; };
  return [n((c) => !c.before, 'added'), n((c) => c.before && c.after, 'changed'), n((c) => !c.after, 'removed')].filter(Boolean).join(', ') || 'nothing changed';
}

const entryTitle = (e) => (e.kind === 'lockout' ? `${e.start}${e.stop ? ` to ${e.stop}` : ''}, never recorded${e.reason ? ` (${e.reason})` : ''}`
  : `${e.output || e.freq} ${e.name || ''}`.trim());
const FIELD_NAMES = {
  kind: 'Type', name: 'Name', freq: 'Frequency', output: 'Output', offset: 'Offset', tone: 'Tone', dcs: 'DCS', sites: 'Repeaters sharing it',
  notes: 'Notes', call: 'Callsign', location: 'Location', monitor_input: 'Input watched', bandwidth: 'Bandwidth', deviation: 'Deviation',
  mode: 'Mode', locked_out: 'Locked out', priority: 'Priority', record: 'Recorded', transcribe: 'Transcribed', wide_audio: 'Wide audio', source: 'Source', repeaterbook: 'RepeaterBook listing', modes: 'Repeater’s modes', start: 'From', stop: 'To', reason: 'Reason',
};
/** What a change changed, in words. */
function changeText({ before, after }) {
  if (!before) return ['Added ', h('strong', {}, entryTitle(after))];
  if (!after) return ['Removed ', h('strong', {}, entryTitle(before))];
  const say = (v) => {
    if (v === undefined || v === null || v === '') return 'none';
    if (typeof v === 'boolean') return v ? 'yes' : 'no';
    if (Array.isArray(v)) return v.map((x) => (typeof x === 'object' ? [x.name || [x.call, x.location].filter(Boolean).join(' '), x.tone || x.dcs].filter(Boolean).join(' ') : x)).join(', ') || 'none';
    return String(v);
  };
  const keys = [...new Set([...Object.keys(before), ...Object.keys(after)])]
    .filter((k) => JSON.stringify(before[k]) !== JSON.stringify(after[k]));
  // What an entry leaves out goes by the usual: recorded, input watched.
  const usual = { record: true, monitor_input: true, priority: false, locked_out: false, transcribe: false, wide_audio: false };
  const val = (e, k) => (e[k] === undefined ? usual[k] : e[k]);
  return [h('strong', {}, entryTitle(after)), h('ul', { class: 'diff' }, keys.map((k) => h('li', {}, h('span', { class: 'muted' }, `${FIELD_NAMES[k] || k}: `),
    h('del', {}, say(val(before, k))), ' → ', h('ins', {}, say(val(after, k))))))];
}

// ----- one frequency -----
function channelPage(root, asked) {
  let stopped = false;
  const head = h('div'), about = h('div'), formBox = h('div', { hidden: true });
  const list = channelList(render);
  /** The address of an entry's listing on RepeaterBook, if it is from there or has one. */
  const listing = (e) => {
    if (!e) return null;
    const first = sharing(e.entry)[0] || e.entry;
    return fromRepeaterBook(e.entry) || first.repeaterbook ? repeaterBookUrl(first.repeaterbook, first.call) : null;
  };
  const comments = h('section', { class: 'panel' });
  const history = canLabel() ? h('section', { class: 'panel' }) : null;
  root.append(h('a', { href: '#/channels', class: 'nets-back' }, '← All channels'), head, about, formBox,
    h('div', { class: 'grid two-col ch-more' }, comments, history));

  /** What this page is about: a watched channel, a list entry, or neither. */
  function here() {
    const exact = state.channels.find((c) => Math.abs(c.freq_hz - asked) < 2);
    const e = list.at(exact ? exact.freq_hz : asked);
    const c = exact || (e ? unwatched(e, list.band) : channelAt(asked));
    const hz = c ? c.freq_hz : Math.round(asked);
    const entry = e || list.at(hz);
    // A repeater's two frequencies are talked about together.
    const freqs = entry ? [entry.freq_hz, entry.input_hz].filter(Boolean) : [Math.round(hz)];
    return { c: c || { freq_hz: hz, name: null, kind: 'none', mode: '', bandwidth_hz: 0 }, hz, e: entry, freqs };
  }

  function openForm() {
    const { e, hz } = here();
    formBox.hidden = false;
    const close = () => { formBox.hidden = true; formBox.replaceChildren(); renderHead(); };
    formBox.replaceChildren(entryForm(list, e || null, hz, close, (saved) => {
      close();
      const to = saved && (saved.output || saved.freq);
      if (!saved) location.hash = '#/channels';
      else if (to && Math.abs(toHz(to) - asked) >= 2 && !here().e) location.hash = channelHref(toHz(to));
    }));
    renderHead();
    formBox.querySelector('input').focus();
  }

  function renderHead() {
    if (stopped) return;
    const { c, hz, e } = here();
    const input = c.kind === 'repeater_input';
    const title = c.name || (e && shownName(e.entry)) || unnamed(c);
    fill(head, h('div', { class: 'page-title ch-title' }, h('h1', {}, h('span', { class: 'mono' }, MHZ(hz, 4)), ' ', title, input ? ' (input)' : ''),
      canLabel() && list.band && formBox.hidden ? h('button', { type: 'button', class: 'icon-btn ch-edit', title: 'Edit this channel', 'aria-label': 'Edit this channel', onclick: openForm }, pencilIcon()) : null,
      helpLink('channels'),
      h('span', {}, channelBadges(c, activeChannels().has(c.freq_hz))),
      h('span', { class: 'spacer' }),
      listing(e) ? h('a', { class: 'dl-btn', href: listing(e), target: '_blank', rel: 'noopener', title: 'This repeater’s listing on RepeaterBook' }, 'RepeaterBook ↗') : null,
      can('recordings.view') ? h('a', { class: 'dl-btn', href: `#/recordings?freq=${MHZ(hz, 4)}` }, 'Recordings') : null,
      can('channels.edit') && !c.unwatched && c.kind !== 'none' ? channelButtons(c, renderHead) : null));
  }

  function renderAbout() {
    const { c, hz, e } = here();
    const x = e ? e.entry : {};
    const shared = sharing(x);
    // The page is named after the first repeater, and starts with it.
    const first = shared[0] || x;
    const facts = [
      kindLabel[c.kind] || (c.kind === 'none' ? 'Between the frequencies the scanner watches' : null),
      c.mode ? (modeLabel[c.mode] || c.mode.toUpperCase()) : null, c.bandwidth_hz ? kHz(c.bandwidth_hz) : null,
      first.tone ? `tone ${Number(first.tone).toFixed(1)}` : null, first.dcs ? `DCS ${first.dcs}` : null,
      !shared.length && x.call && !(x.name || '').includes(x.call) ? x.call : null, !shared.length && x.location && !(x.name || '').includes(x.location) ? x.location : null,
      x.modes && x.modes.length ? `modes ${x.modes.join(', ')}` : null, x.source && !fromRepeaterBook(x) ? `from ${x.source}` : null,
    ].filter(Boolean).join(' · ');
    const book = fromRepeaterBook(x);
    fill(about,
      listing(e) ? h('p', { class: 'net-facts rb-credit' }, 'Data courtesy of ', outLink(listing(e), 'RepeaterBook.com ↗')) : null,
      h('p', { class: 'net-facts' }, facts, c.pair_hz ? [' · ', h('a', { href: channelHref(c.pair_hz) }, `${c.kind === 'repeater_output' ? 'input' : 'output'} ${MHZ(c.pair_hz, 4)}`)] : null),
      shared.length > 1 ? h('ul', { class: 'sites net-facts' }, shared.slice(1).map((s) => h('li', {}, h('span', { class: 'mono' }, s.tone ? Number(s.tone).toFixed(1) : s.dcs ? `D${s.dcs}` : 'no tone'), ' ', siteName(s),
        s.repeaterbook || (book && !s.local) ? [' · ', outLink(repeaterBookUrl(s.repeaterbook, s.call), 'RepeaterBook ↗')] : null))) : null,
      x.notes ? h('p', { class: 'ch-notes' }, x.notes) : null,
      e && e.updated_by && e.updated_by !== 'config file' && signedIn() ? h('p', { class: 'muted net-facts' }, `Last changed by ${e.updated_by}, ${dateTimeFmt.format(new Date(e.updated_ms))}`) : null,
      list.error ? h('p', { class: 'error' }, list.error.message) : null);
  }

  // ---- comments ----
  const box = h('textarea', { rows: 2, maxlength: 1000, 'aria-label': 'Comment', placeholder: 'Add a comment' });
  const problem = h('span', { class: 'error', role: 'alert' });
  const said = h('ul', { class: 'comments' });
  const write = can('channels.comment') ? h('form', { class: 'comment-form' }, box, h('div', { class: 'net-form-foot' }, h('button', { type: 'submit' }, 'Comment'), problem)) : null;
  comments.append(h('div', { class: 'panel-head' }, h('h2', {}, 'Comments')), h('div', { class: 'panel-body' }, ...[said, write].filter(Boolean)));
  if (write) {
    write.onsubmit = async (ev) => {
      ev.preventDefault();
      if (!box.value.trim()) return;
      const b = write.querySelector('button'); b.disabled = true; problem.textContent = '';
      try { await api('/channels/comments', { method: 'POST', body: { freq_hz: Math.round(here().hz), text: box.value } }); box.value = ''; await loadComments(); } catch (ex) { problem.textContent = ex.message; }
      b.disabled = false;
    };
  }
  async function loadComments() {
    const { freqs, hz } = here();
    let all;
    try { all = await api(`/channels/comments?freqs=${freqs.join(',')}`); } catch (e) { fill(said, h('li', { class: 'error' }, e.message)); return; }
    if (stopped) return;
    fill(said, all.length ? all.map((m) => h('li', {},
      h('div', { class: 'muted comment-by' }, [m.by, dateTimeFmt.format(new Date(m.at_ms)), Math.abs(m.freq_hz - hz) > 1 ? `on ${MHZ(m.freq_hz, 4)}` : null].filter(Boolean).join(' · '),
        m.may_delete ? confirmButton('Delete', 'Delete?', async () => { await api(`/channels/comments/${m.id}`, { method: 'DELETE' }); await loadComments(); }, 'mini') : null),
      h('div', { class: 'comment-text' }, m.text))) : h('li', { class: 'muted' }, 'None yet.'));
  }

  // ---- history ----
  let older = [];
  async function loadHistory(before) {
    if (!history) return;
    let v;
    try { v = await api(`/channels/history?freqs=${here().freqs.join(',')}${before ? `&before=${before}` : ''}`); } catch (e) { fill(history, h('div', { class: 'panel-body error' }, e.message)); return; }
    if (stopped) return;
    older = before ? [...older, ...v.items] : v.items;
    fill(history, h('div', { class: 'panel-head' }, h('h2', {}, 'Changes')), h('div', { class: 'panel-body' },
      h('ul', { class: 'comments' }, older.length ? older.map((l) => h('li', {},
        h('div', { class: 'muted comment-by' }, `${l.by} · ${dateTimeFmt.format(new Date(l.at_ms))}`,
          confirmButton('Undo', 'Undo it?', async () => {
            await api(`/channels/history/${l.id}/undo`, { method: 'POST' });
            await loadChannels(); await list.load();
          }, 'mini')),
        h('div', { class: 'comment-text' }, changeText(l)))) : h('li', { class: 'muted' }, 'No changes to this channel yet.')),
      v.next_before ? h('button', { type: 'button', class: 'mini', onclick: () => loadHistory(v.next_before) }, 'Older') : null));
  }

  function render() {
    renderHead(); renderAbout(); loadComments(); loadHistory();
  }
  const listener = (kind) => { if (kind === 'status') renderHead(); };
  live.listeners.add(listener);
  renderHead();
  list.load();
  return () => { stopped = true; live.listeners.delete(listener); list.stop(); };
}

// ----- the form -----
/**
 * Edit an entry, or write a new one (`old` null; `hz` its frequency, if
 * known). With only the permission to label, the fields that change what is
 * recorded aren't there. `done(entry)` once saved, `done(null)` once removed.
 */
function entryForm(list, old, hz, close, done) {
  const full = can('channels.edit');
  const book = !!old && fromRepeaterBook(old.entry);
  const e = old ? old.entry : {};
  let kind = e.kind || 'channel';
  const text = (v, attrs) => h('input', { type: 'text', value: v === undefined || v === null ? '' : v, ...attrs });
  const mhz = (v, attrs) => text(inUnit(v, 'mhz'), { inputmode: 'decimal', class: 'mono', ...attrs });
  const khz = (v, attrs) => text(inUnit(v, 'khz'), { inputmode: 'decimal', class: 'mono', ...attrs });
  const check = (on, label, title) => { const i = h('input', { type: 'checkbox', checked: on }); return { i, el: h('label', { class: 'check', title: title || null }, i, label) }; };
  const b = list.band;
  // Lock out and Priority can also have been set with their buttons, which
  // win: the form shows what holds, and changing it here takes over.
  const freqHz = e.output || e.freq ? toHz(e.output || e.freq) : hz;
  const now = state.channels.find((c) => freqHz && c.overridden && c.kind !== 'lockout' && Math.abs(c.freq_hz - freqHz) < 2);
  const was = { locked_out: now ? now.locked_out : !!e.locked_out, priority: now ? now.priority : !!e.priority };

  const f = {
    name: text(e.name, { maxlength: 80 }),
    freq: mhz(e.freq || e.output || (hz ? `${hz} Hz` : ''), { required: true, disabled: !full && !!hz, placeholder: '146.52' }),
    offset: mhz(e.offset === undefined ? '-600 kHz' : e.offset, { placeholder: '-0.6' }),
    call: text(e.call, { maxlength: 80 }),
    location: text(e.location, { maxlength: 80 }),
    tone: text(e.tone, { inputmode: 'decimal', class: 'mono', placeholder: 'none' }),
    dcs: text(e.dcs, { class: 'mono', placeholder: 'none', maxlength: 4 }),
    listing: text(e.repeaterbook ? repeaterBookUrl(e.repeaterbook) : '', { inputmode: 'url', placeholder: 'https://www.repeaterbook.com/repeaters/details.php?…' }),
    notes: h('textarea', { rows: 3, maxlength: 2000 }),
    mode: h('select', {}, h('option', { value: '' }, 'The band’s usual'), ENTRY_MODES.map(([v, t]) => h('option', { value: v, selected: e.mode === v }, t)),
      e.mode && !ENTRY_MODES.some(([v]) => v === e.mode) ? h('option', { value: e.mode, selected: true }, e.mode.toUpperCase()) : null),
    bandwidth: khz(e.bandwidth, { placeholder: inUnit(b.bandwidth, 'khz') }),
    deviation: khz(e.deviation, { placeholder: inUnit(b.deviation, 'khz') }),
    lock: check(was.locked_out, 'Lock out', 'Never opened, for everyone'),
    priority: check(was.priority, 'Priority', 'Opens even when the scanner is at its limit'),
    record: check(e.record !== false, 'Record', 'Without it, only plays live'),
    transcribe: check(!!e.transcribe, 'Transcribe', 'Speech to text of each recording. Costs money'),
    wide: check(!!e.wide_audio, 'Wide audio', 'Recorded up to 6.8 kHz instead of 3.4, for data modes that need it'),
    input: check(e.monitor_input !== false, 'Watch input'),
    start: mhz(e.start, { required: true }),
    stop: mhz(e.stop, { placeholder: 'only that frequency' }),
    reason: text(e.reason, { maxlength: 160 }),
  };
  f.notes.value = e.notes || '';
  // Each step only matters if the ones before let a signal through.
  const steps = () => {
    const out = f.lock.i.checked;
    f.priority.i.disabled = out;
    f.record.i.disabled = out;
    f.transcribe.i.disabled = out || !f.record.i.checked || (!canTranscribe() && !e.transcribe);
  };
  f.lock.i.onchange = steps; f.record.i.onchange = steps;
  steps();
  const field = (label, el, cls) => h('label', { class: cls || null }, label, el);

  // Repeaters that share the output, told apart by their tones.
  let sites = (e.sites || []).map((s) => ({ ...s }));
  const sitesBox = h('div', { class: 'wide site-rows' });
  const plainTone = h('div', { class: 'wide pair' });
  // With several, each has its name in its own row.
  const whose = [field('Name', f.name, 'wide'), field('Callsign', f.call), field('Location', f.location)];
  const offset = h('div', { class: 'offset' }, field('Offset (MHz)', f.offset), f.input.el);
  function drawSites() {
    plainTone.hidden = book || sites.length > 0;
    whose.forEach((el) => { el.hidden = kind === 'repeater' && sites.length > 0; });
    f.name.required = kind === 'repeater' && !sites.length;
    fill(sitesBox,
      sites.length ? h('div', { class: 'muted' }, 'Repeaters on this output') : null,
      book && sites.length && sites.every((s) => s.local) ? h('div', { class: 'site-row' }, h('span', {}, e.name), h('span', { class: 'mono' }, e.tone || (e.dcs ? `D${e.dcs}` : ''))) : null,
      sites.map((s, i) => {
        if (book && !s.local) return h('div', { class: 'site-row' }, h('span', {}, siteName(s)), h('span', { class: 'mono' }, s.tone || (s.dcs ? `D${s.dcs}` : '')));
        const name = text(siteName(s), { 'aria-label': 'Name', placeholder: 'Name', maxlength: 80 });
        const tone = text(s.tone || s.dcs && `D${s.dcs}`, { 'aria-label': 'Tone, or D and a DCS code', placeholder: 'Tone', class: 'mono' });
        name.oninput = () => { s.name = name.value; };
        tone.oninput = () => {
          const v = tone.value.trim();
          delete s.tone; delete s.dcs;
          if (/^d/i.test(v)) s.dcs = v.slice(1); else if (v) s.tone = Number(v);
        };
        return h('div', { class: 'site-row' }, name, tone, h('button', { type: 'button', class: 'mini', title: 'Take this one out', onclick: () => {
          sites.splice(i, 1);
          // One alone isn't sharing: back to the plain fields.
          if (!book && sites.length === 1) { f.tone.value = sites[0].tone || ''; f.dcs.value = sites[0].dcs || ''; f.name.value = siteName(sites[0]) || f.name.value; sites = []; }
          drawSites();
        } }, 'Remove'));
      }),
      h('div', {}, h('button', { type: 'button', class: 'mini', onclick: () => {
        if (book) { sites.push({ local: true }); drawSites(); return; }
        if (!sites.length) {
          const first = { name: f.name.value.trim() };
          if (f.tone.value.trim()) first.tone = Number(f.tone.value);
          if (f.dcs.value.trim()) first.dcs = f.dcs.value.trim();
          sites.push(first);
        }
        sites.push({});
        drawSites();
      } }, 'Another repeater shares this output')));
  }
  drawSites();

  const fields = h('div', { class: 'wide net-form' });
  const kinds = h('div', { class: 'wide chips' });
  const radio = () => [
    h('fieldset', { class: 'wide' }, h('legend', {}, 'Processing'),
      h('div', { class: 'ch-checks' }, f.lock.el, f.priority.el, f.record.el, f.transcribe.el)),
    field('Mode', f.mode, 'wide'), field('Bandwidth (kHz)', f.bandwidth), field('Deviation (kHz)', f.deviation), h('div', { class: 'wide' }, f.wide.el),
  ];
  function draw() {
    // A channel can turn out to be a repeater; a range is a thing of its own.
    const offer = !full || book ? [] : old ? (kind === 'lockout' ? [] : ['channel', 'repeater']) : hz ? ['channel', 'repeater'] : ['channel', 'repeater', 'lockout'];
    kinds.hidden = !offer.length;
    fill(kinds, offer.map((k) => h('button', { type: 'button', class: 'chip', 'aria-pressed': String(k === kind), onclick: () => { kind = k; draw(); } }, ENTRY_KINDS[k])));
    drawSites();
    if (book) {
      f.offset.disabled = true;
      fill(fields, full ? offset : null, sitesBox, sites.some((s) => !s.local) ? null : field('RepeaterBook listing', f.listing, 'wide'), field('Notes', f.notes, 'wide'), full ? radio() : null);
    } else if (kind === 'lockout') {
      fill(fields, field('From (MHz)', f.start), field('To (MHz)', f.stop), field('Reason', f.reason, 'wide'));
    } else if (kind === 'repeater') {
      fill(plainTone, field('CTCSS tone (Hz)', f.tone), field('DCS code', f.dcs));
      fill(fields, whose[0], full ? [field('Output (MHz)', f.freq), offset] : null,
        whose[1], whose[2], plainTone, sitesBox, field('Notes', f.notes, 'wide'), full ? radio() : null);
    } else {
      fill(fields, whose[0], field('Frequency (MHz)', f.freq), field('CTCSS tone (Hz)', f.tone), field('Notes', f.notes, 'wide'), full ? radio() : null);
    }
  }
  draw();

  const problem = h('span', { class: 'error', role: 'alert' });
  const save = h('button', { type: 'submit', class: 'primary' }, 'Save');
  const form = h('form', { class: 'net-form', novalidate: false }, kinds, fields,
    h('div', { class: 'wide net-form-foot' }, save, h('button', { type: 'button', onclick: close }, 'Cancel'), problem, h('span', { class: 'spacer' }),
      old && full ? confirmButton('Remove', 'Take it off the list?', async () => {
        await api(`/channels/entries/${old.id}`, { method: 'DELETE' });
        await loadChannels(); await list.load(); done(null);
      }, 'danger') : null));

  const flagsChanged = () => full && kind !== 'lockout' && (f.lock.i.checked !== was.locked_out || f.priority.i.checked !== was.priority);

  /** The entry as the form has it. Fields it doesn't show stay as they were. */
  function read() {
    const freq = (el, unit, what) => {
      const v = el.value.trim().replace(',', '.');
      if (!v) return undefined;
      if (!Number.isFinite(Number(v))) throw new Error(`${what} is a number, such as ${unit === 'MHz' ? '146.52' : '12.5'}.`);
      return `${v} ${unit}`;
    };
    // The same frequency written another way is no change.
    const kept = (was, now) => (was !== undefined && now !== undefined && toHz(was) === toHz(now) ? was : now);
    if (kind === 'lockout') return { kind, start: kept(e.start, freq(f.start, 'MHz', 'From')), stop: kept(e.stop, freq(f.stop, 'MHz', 'To')), reason: f.reason.value };
    const { kind: _k, freq: _f, output: _o, ...rest } = e;
    const out = { ...rest, kind, name: f.name.value, notes: f.notes.value };
    const main = kept(e.freq || e.output || (hz ? `${hz} Hz` : undefined), freq(f.freq, 'MHz', 'The frequency'));
    const tone = f.tone.value.trim().replace(',', '.');
    out.tone = tone ? Number(tone) : undefined;
    if (Number.isNaN(out.tone)) throw new Error('The tone is a number of Hz, such as 100.0.');
    if (full) {
      out.mode = f.mode.value || undefined;
      out.bandwidth = kept(e.bandwidth, freq(f.bandwidth, 'kHz', 'The bandwidth'));
      out.deviation = kept(e.deviation, freq(f.deviation, 'kHz', 'The deviation'));
      if (f.record.i.checked) { if (out.record === false) out.record = undefined; } else out.record = false;
      if (f.wide.i.checked || out.wide_audio) out.wide_audio = f.wide.i.checked || undefined;
      out.transcribe = f.transcribe.i.checked;
      if (flagsChanged()) { out.locked_out = f.lock.i.checked; out.priority = f.priority.i.checked; }
    }
    if (book) {
      if (sites.some((s) => Number.isNaN(s.tone))) throw new Error('A tone is a number of Hz, or D and a DCS code.');
      Object.assign(out, { name: e.name, output: e.output, tone: e.tone, repeaterbook: listingId(f.listing.value), sites: sites.filter((s) => siteName(s) || s.tone || s.dcs) });
      if (full) out.monitor_input = f.input.i.checked;
    } else if (kind === 'repeater') {
      Object.assign(out, { output: main, call: f.call.value, location: f.location.value, dcs: f.dcs.value });
      out.offset = kept(e.offset, freq(f.offset, 'MHz', 'The offset') || '0 Hz');
      if (full) out.monitor_input = f.input.i.checked;
      if (sites.some((s) => Number.isNaN(s.tone))) throw new Error('A tone is a number of Hz, or D and a DCS code.');
      out.sites = sites.filter((s) => siteName(s) || s.tone || s.dcs);
      if (out.sites.length) { out.name = siteName(out.sites[0]); out.tone = undefined; out.dcs = undefined; }
    } else {
      out.freq = main;
      for (const k of ['offset', 'call', 'location', 'dcs', 'sites', 'monitor_input', 'source', 'modes', 'repeaterbook']) delete out[k];
    }
    return out;
  }
  form.onsubmit = async (ev) => {
    ev.preventDefault();
    problem.textContent = '';
    save.disabled = true;
    try {
      const entry = read();
      const res = old
        ? await api(`/channels/entries/${old.id}`, { method: 'PUT', body: { entry, version: old.version } })
        : await api('/channels/entries', { method: 'POST', body: entry });
      if (now && flagsChanged()) await resetChannel(now.freq_hz);
      await loadChannels(); await list.load();
      done(res.changes.length ? res.changes[0].after : entry);
    } catch (ex) { problem.textContent = ex.message; save.disabled = false; }
  };
  return h('section', { class: 'panel nets-panel' }, h('div', { class: 'panel-body' }, form));
}
