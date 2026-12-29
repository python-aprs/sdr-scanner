// The Data page's lists: packets (all, or APRS), Winlink mail and FT8.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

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
/** The same for the packet list in its view: APRS alone, or all. */
function packetViewQuery(params) {
  const q = packetQuery(params);
  if (params.get('view') === 'aprs') q.set('ui', 'true');
  else if (MODEMS[params.get('with')]) q.set('modem', MODEMS[params.get('with')][1]);
  return q;
}
/** What packets, mail and links are sent with: the address's word for it,
 * then its name and the server's. */
const MODEMS = { packet: ['Packet radio', 'packet'], modem73: ['Modem73', 'Modem73'], vara: ['VARA FM', 'VARA FM'] };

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

/** A packet's text; one without any says what it is for. */
const packetText = (p, needle) => [...marked(p.text, needle), p.frame ? h('span', { class: 'frame-kind' }, p.frame) : null];

/** The filter form of the Data page's views. `hint` says what Contains
 * looks through; `extra` goes at its end. */
function packetFilters(params, hint, ...extra) {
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
  const text = h('input', { type: 'search', placeholder: 'callsign or any text', value: params.get('q') || '', style: 'width:200px' });
  const copy = copyLinkControl('data', params);
  const modem = ['raw', 'winlink'].includes(params.get('view'))
    ? h('select', { onchange: apply }, h('option', { value: '' }, 'Anything'), Object.entries(MODEMS)
      .filter(([k]) => k !== 'vara' || params.get('view') === 'winlink' || can('data.view'))
      .map(([k, [name]]) => h('option', { value: k, selected: params.get('with') === k }, name)))
    : null;
  const form = h('form', { class: 'filters', onsubmit: (e) => { e.preventDefault(); apply(); } },
    packetChans.length ? h('label', {}, 'Channel', chan) : null,
    modem ? h('label', {}, 'Sent with', modem) : null,
    h('label', {}, 'Frequency (MHz)', freq),
    h('label', {}, 'Within', tol),
    h('label', {}, 'Since', since),
    h('label', {}, 'Until', until),
    h('label', { title: hint }, 'Contains', text),
    h('button', { type: 'submit', class: 'primary' }, 'Search'),
    h('button', { type: 'button', onclick: clear }, 'Clear'),
    copy.el, extra);
  function clear() {
    if (!params.get('view')) { clearQuery('data'); return; }
    // Nothing to clear is no change of address: load the page anyway.
    const bare = `#/data?view=${params.get('view')}`;
    if (location.hash === bare) route(); else location.hash = bare;
  }
  function apply() {
    const p = new URLSearchParams();
    for (const k of ['view', 'empty']) if (params.get(k)) p.set(k, params.get(k));
    if (freq.value) { p.set('freq', freq.value); p.set('tol', tol.value); }
    if (since.value) p.set('since', since.value);
    if (until.value) p.set('until', until.value);
    if (text.value.trim()) p.set('q', text.value.trim());
    if (modem && modem.value) p.set('with', modem.value);
    location.hash = `#/data?${p}`;
  }
  return { form, copy };
}

function viewPackets(root, params) {
  if (params.get('view') === 'raw' && params.get('with') === 'vara') return viewLinks(root, params);
  const { form, copy } = packetFilters(params, 'Matches anywhere in SRC>DEST,PATH:info, any case');

  const needle = params.get('q') || '';
  const known = new Map();     // id -> packet, for the timeline's details
  // The selected packet (clicked in the table or on the timeline, or
  // linked with id=), kept in the URL.
  let picked = Number(params.get('id')) || null;
  let linkDone = !picked;
  const timeline = timelinePanel({
    params, page: 'data', path: '/packets/timeline', query: packetViewQuery, dots: true,
    noun: ['packet', 'packets'], label: 'Timeline of decoded packets, time across and frequency up',
    hint: 'Hover a packet for details, click to show it',
    onPick: pickPacket,
    selectedId: () => picked,
    describe: (sp) => {
      const p = known.get(sp[0]);
      return p ? [h('span', { class: 'mono packet' }, packetText(p, needle))] : [];
    },
  });
  const tbody = h('tbody');
  const status = h('div', { class: 'empty', hidden: true });
  const more = h('button', { type: 'button' }, 'Load older');
  // Shown when the table was loaded around a packet and doesn't reach now.
  const newer = h('button', { type: 'button' }, 'Load newer');
  const newerRow = h('div', { class: 'more', hidden: true }, newer);
  root.append(
    h('section', { class: 'panel' }, h('div', { class: 'panel-body' }, form)),
    h('div', { style: 'height:16px' }),
    timeline.el,
    h('section', { class: 'panel' },
      newerRow,
      h('div', { class: 'table-wrap' }, h('table', { class: 'stack packets-table' },
        h('thead', {}, h('tr', {}, h('th', {}, 'Time'), h('th', {}, 'Frequency'), h('th', {}, 'Packet'))),
        tbody)),
      status, h('div', { class: 'more' }, more)));
  let newest = 0, oldest = null;
  // Whether the table runs up to the newest packet. Not when it was loaded
  // around an older one: then new packets wait for "Load newer".
  let atPresent = true;
  let aroundSeq = 0;
  // The timeline's first load, which shows its panel above the table.
  let tlReady = Promise.resolve();
  const row = (p) => {
    known.set(p.id, p);
    const when = nsDate(p.time_ns);
    return h('tr', { dataset: { pk: p.id }, class: `clickable${p.id === picked ? ' selected' : ''}`, onclick: () => pickPacket(p.id) },
      h('td', { class: 'mono' }, `${dayLabel(when)} ${timeFmt.format(when)}`),
      h('td', { class: 'mono' }, MHZ(p.freq_hz, 4)),
      h('td', { class: 'grow mono packet' }, packetText(p, needle), p.modem ? [' ', h('span', { class: 'badge' }, p.modem)] : null));
  };
  const filtered = [...packetQuery(params).keys()].length > 0 || params.get('with');
  async function load(older) {
    const q = packetViewQuery(params);
    q.set('limit', '100');
    if (older && oldest !== null) q.set('before_id', String(oldest));
    if (!older && newest !== 0 && !atPresent) return 0;
    const seq = aroundSeq;
    try {
      const res = await api(`/packets?${q}`);
      // The table was loaded around a packet meanwhile: this is stale, or
      // (newest ones) not next to what's shown.
      if (seq !== aroundSeq || (!older && newest !== 0 && !atPresent)) return 0;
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
      showCount();
      if (!linkDone) { linkDone = true; pickPacket(picked, true); }
      return fresh;
    } catch (e) {
      status.hidden = false; status.textContent = e.message;
      return 0;
    }
  }
  function showCount() {
    const n = tbody.children.length;
    $('#pk-count').textContent = n ? `${fmtCount(n)}${more.hidden ? '' : '+'} shown` : '';
    status.hidden = n > 0;
    status.textContent = filtered
      ? 'No packets match.'
      : 'No packets decoded yet. Channels with mode afsk1200 (144.390 APRS, 144.920) decode them.';
  }

  /** Load the table around packet `id` (when it isn't loaded): about
   * AROUND packets older and AROUND newer, with it in the middle. False
   * when the filters don't take it in (or it's gone). */
  async function loadAround(id) {
    const seq = ++aroundSeq;
    const older = packetViewQuery(params), later = packetViewQuery(params);
    older.set('limit', String(AROUND)); older.set('before_id', String(id + 1));
    later.set('limit', String(AROUND)); later.set('after_id', String(id));
    $('#pk-count').textContent = 'Loading around the packet…';
    let a, b;
    try {
      [a, b] = await Promise.all([api(`/packets?${older}`), api(`/packets?${later}`)]);
    } catch (_) { showCount(); return false; }
    if (seq !== aroundSeq) return false;
    if (!a.items.some((p) => p.id === id)) { showCount(); return false; }
    const items = [...b.items, ...a.items];
    tbody.replaceChildren(...items.map(row));
    oldest = a.items[a.items.length - 1].id;
    newest = items[0].id;
    more.hidden = a.next_before_id === null;
    atPresent = b.items.length < AROUND;
    newerRow.hidden = atPresent;
    showCount();
    return true;
  }

  /** "Load newer": the next packets up toward now, until it gets there. */
  async function loadNewer() {
    if (atPresent || newer.disabled) return;
    const q = packetViewQuery(params);
    q.set('limit', '200');
    q.set('after_id', String(newest));
    newer.disabled = true;
    try {
      const res = await api(`/packets?${q}`);
      const items = res.items.filter((p) => p.id > newest);
      // Above, leaving the list where it was so it reads on upward.
      keepInPlace(tbody.firstElementChild, () => tbody.prepend(...items.map(row)));
      if (items.length) newest = items[0].id;
      if (res.items.length < 200) { atPresent = true; newerRow.hidden = true; }
      showCount();
    } catch (e) {
      newer.title = e.message;
    } finally { newer.disabled = false; }
  }

  /** A packet clicked on the timeline (or linked): highlight its row,
   * loading the table around it when it isn't there, and show its text
   * in the timeline's header either way. */
  async function pickPacket(id, center) {
    picked = id;
    tbody.querySelectorAll('tr.selected').forEach((r) => r.classList.remove('selected'));
    params.set('id', String(id));
    setQuery('data', params);
    copy.update();
    let tr = tbody.querySelector(`[data-pk="${id}"]`);
    let loaded = false;
    if (!tr) {
      timeline.refresh();
      loaded = await loadAround(id);
      if (picked !== id) return;   // another pick overtook this one
      tr = tbody.querySelector(`[data-pk="${id}"]`);
    }
    if (tr) {
      tr.classList.add('selected');
      // A link's packet: once the timeline is up above the table, or the
      // row moves after.
      if (center) {
        try { await tlReady; } catch (_) { /* scroll anyway */ }
        if (picked !== id) return;
      }
      revealRow(tr, center || loaded);
    }
    if (!known.has(id)) {
      try {
        const res = await api(`/packets?before_id=${id + 1}&limit=1`);
        if (res.items[0] && res.items[0].id === id) known.set(id, res.items[0]);
      } catch (_) { /* gone since */ }
    }
    timeline.refresh();
  }

  more.onclick = () => load(true);
  newer.onclick = loadNewer;
  load(false);
  tlReady = timeline.load();
  // New packets show up on top, and on the chart, as they're stored,
  // unless the page ends at an Until.
  // Those of data modems come with what else a recording held.
  const stopLive = params.get('until') ? [] : ['packets', 'data'].map((k) => whenStored(k, async () => {
    if (!atPresent || await load(false)) timeline.load();
  }));
  return () => { stopLive.forEach((f) => f()); timeline.dispose(); };
}

// ----- Winlink -----
/** What draws a session (`sessionEl`) and its mail, with `needle` marked.
 * `whole` keeps the messages opened in full, by id. */
function winlinkEls(needle, whole) {
  const names = (list) => (list.length > 4
    ? [...marked(list.slice(0, 3).join(', '), needle), h('span', { class: 'muted', title: list.join(', ') }, ` and ${fmtCount(list.length - 3)} more`)]
    : marked(list.join(', '), needle));

  /** How much of a message there is, as a badge and (if not all) a note. */
  function received(t, m) {
    if (m.complete) return { badge: h('span', { class: 'badge live', title: 'All of it was received and its checksum is right' }, 'Complete') };
    if (t.declined && !m.have) return { badge: h('span', { class: 'badge' }, 'Not sent'), note: 'The other station didn’t want it, most likely because it has it already.' };
    if (!m.unpacked) return { badge: h('span', { class: 'badge prio' }, 'Not readable'), note: 'The scanner missed the start of it, and the rest can’t be unpacked without that.' };
    const pct = Math.min(99, Math.floor((100 * m.unpacked) / m.size));
    return {
      badge: h('span', { class: 'badge prio' }, `First ${pct}%`),
      note: `The scanner missed a packet after ${fmtBytes(m.unpacked)} of ${fmtBytes(m.size)}. Nothing past it can be read.`,
    };
  }

  function messageEl(t) {
    const m = whole.get(t.mid) || t.message;
    const got = received(t, m);
    const el = h('article', { class: 'wl-msg' },
      h('div', { class: 'wl-subject' }, h('strong', {}, m.subject || m.title ? marked(m.subject || m.title, needle) : h('span', { class: 'muted' }, 'No subject received')), got.badge),
      h('dl', { class: 'wl-head' },
        m.from ? [h('dt', {}, 'From'), h('dd', {}, marked(m.from, needle))] : null,
        m.to.length ? [h('dt', {}, 'To'), h('dd', {}, names(m.to))] : null,
        m.cc.length ? [h('dt', {}, 'Cc'), h('dd', {}, names(m.cc))] : null,
        m.date ? [h('dt', {}, 'Written'), h('dd', {}, `${m.date} UTC`)] : null,
        h('dt', {}, 'Passed'), h('dd', {}, `${timeFmt.format(nsDate(t.time_ns))}, ${t.sender} to ${t.receiver}${t.offset ? `, carrying on from an earlier session at ${fmtBytes(t.offset)}` : ''}`),
        h('dt', {}, 'Message id'), h('dd', { class: 'mono' }, marked(m.mid, needle))),
      m.body ? h('pre', { class: 'wl-body' }, marked(m.body, needle), m.more ? '…' : null) : null,
      m.attachments.map((a) => attachmentEl(m, a)),
      got.note ? h('p', { class: 'muted wl-note' }, got.note) : null);
    if (m.more) {
      const b = h('button', { type: 'button', class: 'mini' }, 'Show all of it');
      b.onclick = async () => {
        b.disabled = true;
        try {
          whole.set(t.mid, await api(`/winlink/messages/${encodeURIComponent(t.mid)}`));
          el.replaceWith(messageEl(t));
        } catch (e) { b.disabled = false; b.textContent = `${e.message}. Try again`; }
      };
      el.append(b);
    }
    return el;
  }
  function attachmentEl(m, a) {
    const size = a.have >= a.size ? fmtBytes(a.size) : `${a.have ? `${fmtBytes(a.have)} of ${fmtBytes(a.size)}` : `${fmtBytes(a.size)}, not`} received`;
    const label = ['Attachment: ', ...marked(a.name, needle), ` (${size})`];
    return a.text
      ? h('details', { class: 'wl-file' }, h('summary', {}, label), h('pre', { class: 'wl-body' }, marked(a.text, needle)))
      : h('div', { class: 'wl-file' }, label);
  }

  function sessionEl(s) {
    const start = nsDate(s.start_ns), end = nsDate(s.end_ns);
    const name = channelName(s.freq_hz);
    const stream = s.id < 0;   // a VARA link, which has no packets
    const facts = [
      `${fmtCount(s.packets)} ${stream ? 'transmission' : 'data packet'}${s.packets === 1 ? '' : 's'}`,
      s.missed ? `${fmtCount(s.missed)} missed` : null,
      fmtSecs((s.end_ns - s.start_ns) / 1e9),
    ].filter(Boolean).join(' · ');
    const q = new URLSearchParams(stream ? { view: 'raw', with: 'vara', id: String(-s.id) } : { freq: MHZ(s.freq_hz, 4), tol: '0.005', view: 'raw', id: String(s.id) });
    return h('section', { class: 'panel wl-session', dataset: { wl: s.id } },
      h('div', { class: 'panel-head' },
        h('h2', {}, marked(s.caller, needle), ' → ', marked(s.called, needle)),
        s.modem ? h('span', { class: 'badge', title: 'What it was sent with' }, s.modem) : null,
        h('span', { class: 'mono' }, `${dayLabel(start)} ${hmFmt.format(start)}${hmFmt.format(end) === hmFmt.format(start) ? '' : `–${hmFmt.format(end)}`}`),
        h('span', { class: 'muted' }, `${MHZ(s.freq_hz, 4)}${name ? ` ${name}` : ''}`),
        h('span', { class: 'spacer' }),
        h('span', { class: 'muted' }, facts),
        can(stream ? 'data.view' : 'packets.view') ? h('a', { href: `#/data?${q}`, title: stream ? 'All that was sent' : 'Where this session starts in the packet list' }, stream ? 'Raw' : 'Packets') : null),
      s.transfers.length
        ? s.transfers.map(messageEl)
        : h('p', { class: 'muted wl-none' }, s.refused ? 'The gateway turned the call away.' : 'No mail passed.'));
  }
  return { sessionEl, received };
}

/** Winlink sessions and the mail they passed. */
function viewWinlink(root, params) {
  const { form } = packetFilters(params, 'Matches callsigns, subjects and the text of the mail, any case');
  const empty = h('input', { type: 'checkbox', checked: params.get('empty') === '1' });
  empty.onchange = () => {
    if (empty.checked) params.set('empty', '1'); else params.delete('empty');
    location.hash = `#/data?${params}`;
  };
  const list = h('div', { class: 'wl-list' });
  const status = h('div', { class: 'empty', hidden: true });
  const more = h('button', { type: 'button', hidden: true }, 'Load older');
  root.append(
    h('section', { class: 'panel' }, h('div', { class: 'panel-body' }, form,
      h('label', { class: 'check wl-empty', title: 'Most are a station checking for mail and finding none' }, empty, 'Show sessions without mail'))),
    list, status, h('div', { class: 'more' }, more));

  const needle = params.get('q') || '';
  const shown = new Map();   // session id -> { json, el }
  const whole = new Map();   // message id -> the whole message, once asked for
  let next = null, loaded = false;

  const { sessionEl } = winlinkEls(needle, whole);

  /** Show sessions as they are now, leaving the unchanged ones alone (an
   * opened attachment stays open). */
  function show(items) {
    for (const s of items) {
      const json = JSON.stringify(s);
      const old = shown.get(s.id);
      if (old && old.json === json) continue;
      // More of a message may have come in since it was opened.
      if (old) s.transfers.forEach((t) => whole.delete(t.mid));
      const el = sessionEl(s);
      shown.set(s.id, { json, el, t: s.start_ns });
      if (old) { old.el.replaceWith(el); continue; }
      const after = [...shown.values()].filter((x) => x.t < s.start_ns && x.el.isConnected).sort((a, b) => b.t - a.t)[0];
      list.insertBefore(el, after ? after.el : null);
    }
    $('#pk-count').textContent = shown.size ? `${fmtCount(shown.size)}${next === null ? '' : '+'} session${shown.size === 1 ? '' : 's'}` : '';
    status.hidden = shown.size > 0;
    status.textContent = [...packetQuery(params).keys()].length || params.get('with')
      ? 'No Winlink sessions match.'
      : 'No Winlink mail heard yet. Sessions show up here when stations pass mail on a packet channel.';
    more.hidden = next === null;
  }
  async function load(older) {
    const q = packetQuery(params);
    q.set('limit', '30');
    if (params.get('empty') === '1') q.set('empty', 'true');
    if (MODEMS[params.get('with')]) q.set('modem', MODEMS[params.get('with')][1]);
    if (older && next !== null) q.set('before_id', String(next));
    try {
      const res = await api(`/winlink?${q}`);
      if (older || !loaded) next = res.next_before_id;
      loaded = true;
      show(res.items);
    } catch (e) {
      status.hidden = false; status.textContent = e.message;
    }
  }
  more.onclick = async () => { more.disabled = true; await load(true); more.disabled = false; };
  load(false);
  if (params.get('until')) return null;
  const stops = ['packets', 'data'].map((k) => whenStored(k, () => load(false)));
  return () => stops.forEach((f) => f());
}

// ----- FT8 -----
function viewFt8(root, params) {
  // FT8 decoding runs all the time, so it can be switched off: that locks
  // the FT8 channel out (an override, like any lockout), which stops its
  // demodulation and decoding until it is switched back on.
  const decodeCtl = h('div', { class: 'ft8-switch' });
  function renderDecode() {
    const chans = state.channels.filter((c) => c.mode === 'ft8');
    fill(decodeCtl, chans.map((c) => {
      const label = chans.length > 1 ? `Decode ${MHZ(c.freq_hz, 3)}` : 'Decode FT8';
      if (!can('channels.edit')) {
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
  let call = params.get('call') || '';
  const search = h('input', { type: 'search', placeholder: 'Callsign', 'aria-label': 'Only messages from or to this callsign', value: call });
  const tbody = h('tbody');
  const status = h('div', { class: 'empty', hidden: true });
  const more = h('button', { type: 'button' }, 'Load older');
  // Above messages from when this site still listened for FT8.
  const past = h('p', { class: 'muted ft8-past', hidden: true });
  root.append(h('section', { class: 'panel' },
    h('div', { class: 'panel-head' }, h('h2', {}, 'Decoded messages'), h('span', { class: 'spacer' }), search),
    past,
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
        ? h('a', { href: `#/data?view=ft8&call=${encodeURIComponent(bare)}`, onclick: (e) => { e.preventDefault(); pick(bare); } }, w)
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
      $('#pk-count').textContent = n ? `${fmtCount(n)} shown` : '';
      status.hidden = n > 0;
      const ft8 = state.channels.filter((c) => c.mode === 'ft8');
      past.hidden = !n || ft8.length > 0;
      if (topSlot) past.textContent = `This scanner isn’t listening for FT8 now. ${call ? `The last message from or to ${call}` : 'The last message'} was decoded on ${dateTimeFmt.format(nsDate(topSlot))}.`;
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
    if (call) params.set('call', call); else params.delete('call');
    setQuery('data', params);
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

