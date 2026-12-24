// The Recordings page.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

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
  root.append(h('div', { class: 'page-title' }, h('h1', {}, 'Recordings'), helpLink('recordings'), h('span', { class: 'muted', id: 'rec-count' })));
  // A link can carry filters this user may not use.
  for (const [k, perm] of [['tone', 'tones.view'], ['dtmf', 'dtmf.view']]) if (!can(perm)) params.delete(k);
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
  const grouped = params.get('qso') === '1';
  const byQso = h('input', { type: 'checkbox', checked: grouped, onchange: () => apply() });
  const orphans = h('input', { type: 'checkbox', checked: params.get('orphans') !== '1', onchange: () => apply() });
  const copy = copyLinkControl('recordings', params, { autoplayOption: canPlay() });
  const form = h('form', { class: 'filters', onsubmit: (e) => { e.preventDefault(); apply(); } },
    h('label', {}, 'Channel', chan),
    h('label', {}, 'Frequency (MHz)', freq),
    h('label', {}, 'Within', tol),
    h('label', {}, 'Since', since),
    h('label', {}, 'Min length (s)', minSecs),
    can('tones.view') ? h('label', {}, 'Tone', tone) : null,
    can('dtmf.view') ? h('label', {}, 'DTMF', dtmf) : null,
    h('label', { title: 'Text keyed in Morse, such as a repeater ID' }, 'CW', cw),
    h('label', { title: 'DMR talkgroup, or the radio a private call went to' }, 'Talkgroup', tg),
    h('label', { title: 'DMR radio id that made the call' }, 'Radio ID', radio),
    h('label', { title: 'Callsign that made the call: System Fusion, D-STAR, or DMR by the radio ids registered to it' }, 'Callsign', callsign),
    h('label', { class: 'check', title: 'Starred recordings are kept when old ones are deleted for space' }, starredOnly, 'Starred only'),
    h('label', { class: 'check', title: 'Conversations: overs on a frequency (or linked ones) each within a minute of the last, played as one' }, byQso, 'Group by QSO'),
    grouped ? h('label', { class: 'check', title: 'Leave out lone transmissions: kerchunks, IDs, tests and calls nobody answered' }, orphans, 'Hide orphans') : null,
    h('button', { type: 'submit', class: 'primary' }, 'Search'),
    h('button', { type: 'button', onclick: () => clearQuery('recordings') }, 'Clear'),
    copy.el,
    downloadLink('/api/v1/dmr/users.csv', 'DMR users.csv', 'Download the callsigns of every DMR radio id heard here (.csv, laid out like radioid.net’s)'));
  const tbody = h('tbody');
  const table = h('table', { class: 'recs-table' },
    h('thead', {}, h('tr', {}, h('th', {}, ''), h('th', { title: 'Starred recordings are kept when old ones are deleted for space' }, '★'), h('th', {}, 'Time'), h('th', {}, 'Frequency'), h('th', {}, 'Channel'), h('th', {}, can('tones.view') ? 'Tone' : ''), h('th', {}, can('dtmf.view') ? 'DTMF' : ''), h('th', { class: 'num' }, 'Length'), h('th', { class: 'num' }, 'Peak SNR'), h('th', {}, ''), h('th', { class: 'c-more' }, ''))),
    tbody);
  const more = h('button', { type: 'button' }, 'Load older');
  // Shown when the table was loaded around a call and doesn't reach now.
  const newer = h('button', { type: 'button' }, 'Load newer');
  const newerRow = h('div', { class: 'more', hidden: true }, newer);
  const status = h('div', { class: 'empty', hidden: true });
  const timeline = timelinePanel({
    params, page: 'recordings', path: '/recordings/timeline', query: recordingQuery,
    noun: ['call', 'calls'], label: 'Timeline of recordings, time across and frequency up',
    hint: canPlay() ? 'Hover a call for details, click to play' : 'Hover a call for details',
    onPick: (id) => (qsos ? qsos.pick(id) : pick(id)),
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
    timeline.el);
  // Grouped by QSO: the QSO list in place of the table.
  const qsos = grouped ? qsoList(params, {
    onSelect: (id) => {
      selId = id;
      params.set('id', String(id));
      params.delete('at'); params.delete('play');
      setQuery('recordings', params);
      copy.update();
      timeline.draw();
    },
  }) : null;
  if (qsos) {
    root.append(qsos.el);
    const tl = timeline.load();
    if (selId) Promise.all([qsos.ready, tl.catch(() => {})]).then(() => qsos.pick(selId, { autoplay: linkPlay }));
    const stopTl = params.get('until') ? null : whenStored('recordings', () => timeline.load());
    return () => { qsos.dispose(); if (stopTl) stopTl(); timeline.dispose(); };
  }
  root.append(h('section', { class: 'panel' }, newerRow, h('div', { class: 'table-wrap' }, table), status, h('div', { class: 'more' }, more)));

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
    if (byQso.checked) p.set('qso', '1');
    if (byQso.checked && grouped && !orphans.checked) p.set('orphans', '1');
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
  // Whether the table runs up to the newest call. Not when it was loaded
  // around an older call: then new calls wait for "Load newer".
  let atPresent = true;
  const recDay = (r) => dayLabel(nsDate(r.start_ns));
  const dayRow = (day) => h('tr', { class: 'day' }, h('td', { colspan: 11 }, day));
  // Rows opened on a phone to show their details.
  const unfolded = new Set();
  function rowEl(r) {
    const when = nsDate(r.start_ns);
    // Rows can be deleted or added, so look the index up when clicked.
    const play = () => player.play(items, items.indexOf(r), source);
    const blank = (v) => (v ? '' : ' blank');
    const more = h('button', { type: 'button', class: 'mini more-btn', 'aria-expanded': String(unfolded.has(r.id)), title: 'Tone, DTMF, signal and downloads' }, unfolded.has(r.id) ? 'Less' : 'More');
    more.onclick = (e) => {
      e.stopPropagation();
      if (unfolded.has(r.id)) unfolded.delete(r.id); else unfolded.add(r.id);
      const on = unfolded.has(r.id);
      tr.classList.toggle('unfolded', on);
      more.setAttribute('aria-expanded', String(on));
      more.textContent = on ? 'Less' : 'More';
    };
    const tr = h('tr', { dataset: { rec: r.id }, class: `${canPlay() ? 'clickable' : ''}${r.id === selId ? ' selected' : ''}${unfolded.has(r.id) ? ' unfolded' : ''}`, onclick: canPlay() ? play : () => select(r.id) },
      h('td', { class: 'c-play' }, canPlay() ? h('button', { type: 'button', class: 'icon-btn', title: 'Play', 'aria-label': 'Play', onclick: (e) => { e.stopPropagation(); play(); } }, '▶') : null),
      h('td', { class: 'star-cell c-star' }, starControl(r)),
      h('td', { class: 'mono c-time' }, timeFmt.format(when)),
      h('td', { class: 'mono c-freq' }, MHZ(r.freq_hz, 4)),
      h('td', { class: 'grow c-chan' }, h('span', { class: 'ch-name' }, r.channel || channelName(r.freq_hz) || h('span', { class: 'muted' }, kindLabel[r.origin] || r.origin)),
        r.mode === 'usb' || r.mode === 'lsb' ? h('div', { class: 'muted call', title: 'Single sideband: the frequency is the suppressed carrier' }, r.mode.toUpperCase()) : null,
        r.cw ? h('div', { class: 'muted call cw', title: cwTitle(r.cw) }, `CW ${r.cw.text}`) : null,
        callLabel(r) ? h('div', { class: 'muted call', title: callTitle(r) }, callLabel(r)) : null,
        transcripts.said(r)),
      h('td', { class: `mono c-tone${blank(r.tone)}`, dataset: { label: 'Tone' }, title: r.tone ? (r.tone.startsWith('D') ? 'DCS code' : 'CTCSS tone (Hz)') : '' }, r.tone || ''),
      h('td', { class: `mono dtmf c-dtmf${blank(r.dtmf)}`, dataset: { label: 'DTMF' }, title: r.dtmf ? 'DTMF digits heard' : '' }, r.dtmf || ''),
      h('td', { class: 'num mono c-len' }, fmtSecs(r.audio_secs)),
      h('td', { class: `num mono c-snr${blank(r.peak_snr_db !== null)}`, dataset: { label: 'Peak SNR' } }, r.peak_snr_db === null ? '' : fmtDb(r.peak_snr_db)),
      h('td', { class: 'actions c-act' },
        canPlay() ? downloadLink(r.wav_url, 'WAV', 'Download the audio (.wav)') : null,
        canPlay() && r.amb_bytes ? downloadLink(`/api/v1/recordings/${r.id}/audio?format=amb`, 'AMB', 'Download the raw AMBE voice frames (.amb, as dsd writes them)') : null,
        r.transcript === 'done' ? downloadLink(`/api/v1/recordings/${r.id}/srt`, 'SRT', 'Download the transcript as subtitles (.srt)') : null,
        canTranscribe() && (!r.transcript || r.transcript === 'failed') ? h('button', { type: 'button', class: 'mini', title: 'Speech to text for this recording', onclick: (e) => { e.stopPropagation(); transcribe(r); } }, 'Transcribe') : null,
        can('recordings.delete') ? confirmButton('Delete', 'Delete?', () => removeRecording(r, tr), 'mini danger') : null),
      h('td', { class: 'c-more' }, more));
    return tr;
  }
  /** Redraw a row in place (its transcript came in). */
  function redraw(r) {
    const old = trOf(r);
    if (!old) return;
    const tr = rowEl(r);
    old.replaceWith(tr);
    markPlaying();
  }
  /** The text of these rows' transcripts, shown once fetched. */
  async function showText(rows) {
    const want = rows.filter((r) => r.transcript === 'done' && !transcripts.got.has(r.id));
    if (!want.length) return;
    try { await transcripts.load(want); } catch (_) { return; }
    want.forEach(redraw);
  }
  /** Ask for one recording's transcript and wait for it. */
  async function transcribe(r) {
    try { await transcripts.request([r.id]); } catch (e) { status.hidden = false; status.textContent = e.message; return; }
    r.transcript = 'pending';
    redraw(r);
    for (let i = 0; i < 60 && r.transcript === 'pending'; i++) {
      await new Promise((ok) => setTimeout(ok, 3000));
      try { const fresh = await api(`/recordings/${r.id}`); r.transcript = fresh.transcript; } catch (_) { return; }
    }
    if (r.transcript === 'done') await transcripts.load([r]);
    redraw(r);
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
    const seq = aroundSeq;
    try {
      const res = await api(`/recordings?${q}`);
      // The table was loaded around a call meanwhile: this page is stale.
      if (seq !== aroundSeq) return;
      if (cursor === null) cursor = res.cursor;
      const start = items.length;
      items.push(...res.items);
      for (let i = start; i < items.length; i++) {
        const r = items[i];
        const day = recDay(r);
        if (day !== lastDay) { lastDay = day; tbody.append(dayRow(day)); }
        tbody.append(rowEl(r));
      }
      showText(res.items);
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
  function insertRow(r, fresh = true) {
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
    if (fresh) tr.classList.add('fresh');
  }

  /** What has come in since the table was loaded (or last updated). */
  async function loadNew() {
    if (cursor === null || !atPresent) return;
    const q = recordingQuery(params);
    const since = q.has('since') ? Number(q.get('since')) * 1000 : -Infinity;
    q.set('since', String(Math.max(cursor, since) / 1000));
    q.set('limit', '1000');
    try {
      const res = await api(`/recordings?${q}`);
      if (!atPresent) return;
      cursor = Math.max(cursor, res.cursor);
      const have = new Set(items.map((r) => r.id));
      for (const r of res.items.reverse()) if (!have.has(r.id)) insertRow(r);
      showCount();
      markPlaying();
    } catch (_) { /* try again with the next one */ }
  }
  /** The table as `items` has it, from scratch. */
  function renderAll() {
    lastDay = null;
    const rows = [];
    for (const r of items) {
      const day = recDay(r);
      if (day !== lastDay) { lastDay = day; rows.push(dayRow(day)); }
      rows.push(rowEl(r));
    }
    tbody.replaceChildren(...rows);
  }

  /** Load the table around call `id` (when it isn't loaded): about
   * AROUND calls older and AROUND newer, with it in the middle. False when
   * the filters don't take it in (or it's gone). */
  let aroundSeq = 0;
  async function loadAround(id) {
    const seq = ++aroundSeq;
    const older = recordingQuery(params), later = recordingQuery(params);
    older.set('limit', String(AROUND)); older.set('before_id', String(id + 1));
    later.set('limit', String(AROUND)); later.set('after_id', String(id));
    $('#rec-count').textContent = 'Loading around the call…';
    let a, b;
    try {
      [a, b] = await Promise.all([api(`/recordings?${older}`), api(`/recordings?${later}`)]);
    } catch (_) { showCount(); return false; }
    if (seq !== aroundSeq) return false;
    if (!a.items.some((r) => r.id === id)) { showCount(); return false; }
    const seen = new Set();
    const rows = [...b.items, ...a.items].filter((r) => !seen.has(r.id) && seen.add(r.id))
      .sort((x, y) => y.start_ns - x.start_ns || y.id - x.id);
    // What the player has from this list keeps its place, or keeps the
    // old list when the call isn't in the new one.
    const playing = player.list === items && player.open ? items[player.index] : null;
    const old = items.slice();
    items.splice(0, items.length, ...rows);
    if (playing) {
      const j = items.findIndex((r) => r.id === playing.id);
      if (j >= 0) player.index = j; else player.list = old;
    }
    next = a.items.length === AROUND ? a.next_before_id : null;
    more.hidden = next === null;
    atPresent = b.items.length < AROUND;
    newerRow.hidden = atPresent;
    if (atPresent) cursor = b.cursor;
    renderAll();
    showCount();
    markPlaying();
    return true;
  }

  /** "Load newer": the next calls up toward now, until it gets there. */
  async function loadNewer() {
    if (atPresent || newer.disabled) return;
    const q = recordingQuery(params);
    q.set('limit', '200');
    q.set('after_id', String(Math.max(0, ...items.map((r) => r.id))));
    newer.disabled = true;
    try {
      const res = await api(`/recordings?${q}`);
      const have = new Set(items.map((r) => r.id));
      // The newer calls go in above, leaving the list where it was so it
      // reads on upward.
      keepInPlace(tbody.querySelector('tr[data-rec]'), () => {
        for (const r of res.items.reverse()) if (!have.has(r.id)) insertRow(r, false);
      });
      if (res.items.length < 200) {
        atPresent = true;
        cursor = res.cursor;
        newerRow.hidden = true;
      }
      showCount();
      markPlaying();
    } catch (e) {
      newer.title = e.message;
    } finally { newer.disabled = false; }
  }

  /** Star toggle for those who may; a plain mark for everyone else. */
  function starControl(r) {
    if (!can('recordings.star')) return r.starred ? h('span', { class: 'star on', title: 'Starred: kept when old recordings are deleted' }, '★') : null;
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
      if (scroll) revealRow(row, true);
    }
    params.set('id', String(id));
    params.delete('at'); params.delete('play');
    setQuery('recordings', params);
    copy.update();
    timeline.draw();
  }

  /** A link's id= (and play=1): select that call, and load it into the
   * player, playing only when the link asks. A call older than the
   * first page loads the table around it; one the filters leave out is
   * fetched on its own. */
  let linked = !selId;
  // The timeline's first load, which shows its panel above the table.
  let tlReady = Promise.resolve();
  async function openLinked() {
    const id = selId;
    let i = items.findIndex((r) => r.id === id);
    if (i < 0 && await loadAround(id)) i = items.findIndex((r) => r.id === id);
    if (selId !== id) return;   // something else was picked meanwhile
    select(id);
    if (canPlay()) {
      if (i >= 0) player.play(items, i, source, { autoplay: linkPlay });
      else {
        try {
          player.play([await api(`/recordings/${id}`)], 0, { label: 'Single call', title: 'Opened from a link; it isn’t in the table, so there is no previous or next' }, { autoplay: linkPlay });
        } catch (_) { /* gone since */ }
      }
    }
    // Once the timeline is up above the table, or the row moves after.
    try { await tlReady; } catch (_) { /* scroll anyway */ }
    requestAnimationFrame(() => revealRow(tbody.querySelector(`[data-rec="${id}"]`), true));
  }

  // Whatever plays from this list (next, previous, autoplay) becomes the
  // selection.
  const onPlay = (r, list) => { if (list === items && r.id !== selId) select(r.id); };
  player.listeners.add(onPlay);

  more.onclick = load;
  newer.onclick = loadNewer;
  load();
  tlReady = timeline.load();
  // New recordings show up as they're stored, unless the page ends at an
  // Until.
  const stopLive = params.get('until') ? null : whenStored('recordings', () => { loadNew(); timeline.load(); });

  // A call picked on the timeline: play it from the table (so next and
  // previous follow the table), loading the table around it when it
  // isn't there; on its own if the table can't have it.
  async function pick(id) {
    let i = items.findIndex((r) => r.id === id);
    select(id);
    const loaded = i < 0 && await loadAround(id);
    if (selId !== id) return;   // another pick overtook this one
    if (loaded) i = items.findIndex((r) => r.id === id);
    if (canPlay()) {
      if (i >= 0) player.play(items, i, source);
      else {
        try { player.play([await api(`/recordings/${id}`)], 0, { label: 'Single call', title: 'Played from the timeline; it isn’t in the table, so there is no previous or next' }); } catch (_) { /* gone since */ }
      }
    }
    // After the player bar is up, so the row isn't left under it.
    requestAnimationFrame(() => revealRow(tbody.querySelector(`[data-rec="${id}"]`), loaded));
  }
  return () => { player.listeners.delete(onPlay); if (stopLive) stopLive(); timeline.dispose(); };
}

