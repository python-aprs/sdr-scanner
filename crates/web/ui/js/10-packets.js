// The Packets and FT8 pages.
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
  root.append(h('div', { class: 'page-title' }, h('h1', {}, 'Packets'), helpLink('packets'), h('span', { class: 'muted', id: 'pk-count' })));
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
  // Shown when the table was loaded around a packet and doesn't reach now.
  const newer = h('button', { type: 'button' }, 'Load newer');
  const newerRow = h('div', { class: 'more', hidden: true }, newer);
  root.append(
    h('section', { class: 'panel' }, h('div', { class: 'panel-body' }, form)),
    h('div', { style: 'height:16px' }),
    timeline.el,
    h('section', { class: 'panel' },
      newerRow,
      h('div', { class: 'table-wrap' }, h('table', {},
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
      h('td', { class: 'grow mono packet' }, marked(p.text, needle)));
  };
  const filtered = [...packetQuery(params).keys()].length > 0;
  async function load(older) {
    const q = packetQuery(params);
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
    const older = packetQuery(params), later = packetQuery(params);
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
    const q = packetQuery(params);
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
    setQuery('packets', params);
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
  const stopLive = params.get('until') ? null : whenStored('packets', async () => {
    if (!atPresent || await load(false)) timeline.load();
  });
  return () => { if (stopLive) stopLive(); timeline.dispose(); };
}

// ----- FT8 -----
function viewFt8(root, params) {
  root.append(h('div', { class: 'page-title' }, h('h1', {}, 'FT8'), helpLink('ft8'), h('span', { class: 'muted', id: 'ft8-count' })));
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

