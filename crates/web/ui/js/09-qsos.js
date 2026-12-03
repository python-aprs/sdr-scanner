// The Recordings page grouped by QSO.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ----- QSOs -----
// The recordings, grouped into conversations by the server (/api/v1/qsos):
// overs on one frequency, or on frequencies that carry the same audio, each
// within a minute of the last. A QSO plays as one timeline, its overs back
// to back with the quiet between them left out. An over heard on several
// frequencies plays its strongest copy unless another is picked.

/** The QSO list for the Recordings page: `{ el, pick(id, play), dispose }`.
 * `onSelect(id)` is told the call picked or playing. */
function qsoList(params, { onSelect }) {
  const showOrphans = params.get('orphans') === '1';
  const qsos = new Map();      // id -> QSO, as the server sends them, plus `list`
  const chosen = new Map();    // best id of an over -> the copy picked instead
  const recs = new Map();      // fetched copies, by id
  const open = new Set();      // QSOs shown with their overs
  let nextBefore = undefined;  // where the next older window ends (null: none)
  let cursor = null;
  let selId = Number(params.get('id')) || null;

  const tbody = h('tbody');
  const table = h('table', { class: 'qso-table' },
    h('thead', {}, h('tr', {}, h('th', {}, ''), h('th', {}, 'Time'), h('th', {}, 'Frequency'), h('th', {}, 'Channel'),
      h('th', { class: 'num', title: 'Overs: transmissions, counting one heard on several frequencies once' }, 'Overs'),
      h('th', { class: 'num', title: 'Time on the air, quiet left out' }, 'Talk'), h('th', { class: 'num' }, 'Span'))),
    tbody);
  const more = h('button', { type: 'button' }, 'Load older');
  const status = h('div', { class: 'empty', hidden: true });
  const el = h('section', { class: 'panel' }, h('div', { class: 'table-wrap' }, table), status, h('div', { class: 'more' }, more));

  /** The overs a QSO plays, newest first like every playlist (next is
   * newer). Kept as one array per QSO so a playing QSO grows in place. */
  function takeRec(t) {
    const best = t.rec;
    const pick = best && chosen.get(best.id);
    return (pick && recs.get(pick)) || best;
  }
  function playlist(g) {
    const fresh = g.takes.map(takeRec).filter(Boolean).reverse();
    if (!g.list) g.list = fresh;
    else g.list.splice(0, g.list.length, ...fresh);
    return g.list;
  }
  const label = (g) => {
    const f = g.freqs[0];
    return [channelName(f) || `${MHZ(f, 4)} MHz`, g.freqs.length > 1 ? `+${g.freqs.length - 1} linked` : null].filter(Boolean).join(' ');
  };
  const sourceOf = (g) => ({
    label: `QSO · ${label(g)}`,
    title: `A QSO of ${g.takes.length} overs from ${timeFmt.format(new Date(g.start_ms))}: it plays straight through, quiet left out`,
    continuous: true,
  });

  /** Play QSO `g` from over `k` (oldest first), or carry on with it when
   * it's already playing. */
  function playQso(g, k = 0, opts) {
    const list = playlist(g);
    const r = takeRec(g.takes[k]);
    const i = list.indexOf(r);
    if (i >= 0) player.play(list, i, sourceOf(g), opts);
  }

  const qsoOf = (id) => {
    for (const g of qsos.values()) {
      const k = g.takes.findIndex((t) => (t.rec && t.rec.id === id) || t.alts.some((a) => a[0] === id) || (t.rec && chosen.get(t.rec.id) === id));
      if (k >= 0) return [g, k];
    }
    return [null, -1];
  };

  function dayOf(g) { return dayLabel(new Date(g.start_ms)); }
  function rowsOf(g) {
    const start = new Date(g.start_ms);
    const span = (g.end_ms - g.start_ms) / 1000;
    const isOpen = open.has(g.id);
    const toggle = h('button', { type: 'button', class: 'calls-toggle disclose', 'aria-expanded': String(isOpen), title: isOpen ? 'Hide the calls' : 'Show each call' },
      h('span', { class: 'chev', 'aria-hidden': 'true' }), `Calls (${fmtCount(g.takes.length)})`);
    toggle.onclick = (e) => { e.stopPropagation(); if (open.has(g.id)) open.delete(g.id); else open.add(g.id); render(); };
    const head = h('tr', { class: `qso-row${canAudio() ? ' clickable' : ''}`, dataset: { qso: g.id }, onclick: () => (canAudio() ? playQso(g) : toggle.click()) },
      h('td', { class: 'c-play' }, canAudio() ? h('button', { type: 'button', class: 'icon-btn', title: 'Play the QSO', 'aria-label': 'Play the QSO', onclick: (e) => { e.stopPropagation(); playQso(g); } }, '▶') : null),
      h('td', { class: 'mono c-time' }, `${hmFmt.format(start)}–${hmFmt.format(new Date(g.end_ms))}`),
      h('td', { class: 'mono c-freq' }, g.freqs.map((f) => h('div', {}, MHZ(f, 4)))),
      h('td', { class: 'grow c-chan' }, h('div', { class: 'ch-names' }, g.freqs.map((f) => h('div', { class: channelName(f) ? '' : 'no-name' }, channelName(f) || h('span', { class: 'muted' }, '—')))),
        g.orphan ? h('div', { class: 'muted call' }, 'Lone over') : null,
        g.summary && !isOpen ? h('div', { class: 'summary-line', title: 'Expand the QSO for the whole summary' }, firstLine(g.summary.text)) : null,
        transcriptControls(g),
        h('div', { class: 'qso-foot' }, toggle, srtButton(g))),
      h('td', { class: 'num mono c-overs', dataset: { unit: g.takes.length === 1 ? ' over' : ' overs' } }, fmtCount(g.takes.length)),
      h('td', { class: 'num mono c-talk', dataset: { unit: ' talk' } }, fmtSecs(g.talk_secs)),
      h('td', { class: 'num mono c-span' }, fmtSecs(span)));
    const sum = g.summary && isOpen ? h('tr', { class: 'qso-summary' }, h('td', {}), h('td', { colspan: 6 },
      h('div', { class: 'summary-text' }, g.summary.text),
      h('div', { class: 'muted call' }, `Summary of ${fmtCount(g.summary.overs)} transcribed over${g.summary.overs === 1 ? '' : 's'}${g.summary.model ? ` · ${g.summary.model}` : ''}`))) : null;
    if (!isOpen) return [head];
    return [head, ...(sum ? [sum] : []), ...g.takes.map((t, k) => takeRow(g, t, k))];
  }
  /** A summary's opening line: what the QSO was, at a glance. */
  function firstLine(text) {
    return (text.split('\n').find((l) => l.trim()) || '').trim();
  }
  function takeRow(g, t, k) {
    const r = takeRec(t);
    if (!r) return h('tr', { class: 'take-row' }, h('td', { colspan: 7, class: 'muted' }, 'Gone'));
    const copies = [[t.rec.id, t.rec.freq_hz, t.rec.mean_snr_db], ...t.alts];
    const tr = h('tr', { class: `take-row${canAudio() ? ' clickable' : ''}${r.id === selId ? ' selected' : ''}`, dataset: { rec: r.id }, onclick: () => (canAudio() ? playQso(g, k) : select(r.id)) },
      h('td', { class: 'c-play' }, canAudio() ? h('button', { type: 'button', class: 'icon-btn', title: 'Play the QSO from here', 'aria-label': 'Play from here', onclick: (e) => { e.stopPropagation(); playQso(g, k); } }, '▶') : null),
      h('td', { class: 'mono c-time' }, timeFmt.format(nsDate(r.start_ns))),
      h('td', { class: 'mono c-freq' }, MHZ(r.freq_hz, 4)),
      h('td', { class: 'grow c-chan' }, h('span', { class: 'ch-name' }, r.channel || channelName(r.freq_hz) || h('span', { class: 'muted' }, kindLabel[r.origin] || r.origin)),
        callLabel(r) ? h('div', { class: 'muted call', title: callTitle(r) }, callLabel(r)) : null,
        r.tone ? h('div', { class: 'muted call' }, `Tone ${r.tone}`) : null,
        transcripts.said(r),
        copies.length > 1 ? h('div', { class: 'copies' }, copies.map(([id, f, snr]) => copyChip(g, t, id, f, snr, r.id === id))) : null),
      h('td', { class: 'c-gap' }, ''),
      h('td', { class: 'num mono c-len' }, fmtSecs(r.audio_secs)),
      h('td', { class: 'num mono c-snr' }, r.peak_snr_db === null ? '' : fmtDb(r.peak_snr_db)));
    return tr;
  }
  /** One frequency the over was heard on; clicking makes it the one
   * played at this point of the QSO. */
  function copyChip(g, t, id, f, snr, on) {
    return h('button', {
      type: 'button', class: `mini copy${on ? ' on' : ''}`, 'aria-pressed': String(on),
      title: on ? 'Plays at this point of the QSO' : 'Play this frequency’s copy here instead',
      onclick: async (e) => {
        e.stopPropagation();
        if (on) return;
        if (id !== t.rec.id && !recs.has(id)) {
          try { recs.set(id, await api(`/recordings/${id}`)); } catch (_) { return; }
        }
        if (id === t.rec.id) chosen.delete(t.rec.id); else chosen.set(t.rec.id, id);
        const playing = player.list === g.list && player.open ? player.list[player.index] : null;
        playlist(g);
        render();
        if (playing && playing !== g.list[player.index]) playQso(g, g.takes.indexOf(t));
      },
    }, `${MHZ(f, 3)}${snr !== null && snr !== undefined ? ` · ${fmtDb(snr)}` : ''}`);
  }

  /** Where a QSO's transcript stands, and the buttons for it: Transcribe
   * (admins, when the scanner has it set up) asks for every over and keeps
   * going as the QSO does; SRT saves the whole QSO's text on its timeline. */
  function transcriptControls(g) {
    const recs = g.takes.map(takeRec).filter(Boolean);
    const done = recs.filter((r) => r.transcript === 'done').length;
    const pending = recs.filter((r) => r.transcript === 'pending').length;
    const parts = [];
    const btns = [];
    const failed = recs.filter((r) => r.transcript === 'failed').length;
    if (done || pending) parts.push(h('span', { class: 'muted call' }, `${pending ? 'Transcribing' : 'Transcribed'} ${done}/${recs.length}${failed ? `, ${failed} failed` : ''}`));
    if (canTranscribe() && done + pending < recs.length) {
      const b = h('button', { type: 'button', class: 'mini', title: 'Speech to text for every over, and for new ones while the QSO goes on' }, done ? 'Transcribe the rest' : 'Transcribe');
      b.onclick = async (e) => {
        e.stopPropagation();
        b.disabled = true;
        try {
          await transcripts.request(recs.filter((r) => r.transcript !== 'done' && r.transcript !== 'pending').map((r) => r.id), true);
          for (const r of recs) if (!r.transcript || r.transcript === 'failed') r.transcript = 'pending';
          render();
        } catch (ex) { b.disabled = false; b.title = ex.message; }
      };
      btns.push(b);
    }
    if (done && canTranscribe() && !(g.summary && g.summary.overs >= done)) {
      const b = h('button', { type: 'button', class: 'mini', title: 'A short overview of the conversation from its transcript: who was on, what about' }, g.summary ? 'Update summary' : 'Summarize');
      b.onclick = async (e) => {
        e.stopPropagation();
        b.disabled = true; b.textContent = 'Summarizing…';
        try {
          g.summary = await api(`/qsos/${g.id}/summary`, { method: 'POST', body: { ids: recs.filter((r) => r.transcript === 'done').map((r) => r.id) } });
          render();
        } catch (ex) { b.disabled = false; b.textContent = 'Summarize'; b.title = ex.message; }
      };
      btns.push(b);
    }
    if (btns.length) parts.push(h('span', { class: 'qso-btns' }, btns));
    return parts.length ? h('div', { class: 'qso-text' }, parts) : null;
  }
  /** Save the QSO's transcript as one SRT, once any of it is done. */
  function srtButton(g) {
    if (!g.takes.map(takeRec).some((r) => r && r.transcript === 'done')) return null;
    return h('button', { type: 'button', class: 'dl-btn', title: 'Save the transcript as subtitles (.srt) timed to the QSO played straight through', onclick: async (e) => { e.stopPropagation(); await saveSrt(g); } }, downloadIcon(), 'SRT');
  }
  async function saveSrt(g) {
    const recs = g.takes.map(takeRec).filter(Boolean);
    await transcripts.load(recs);
    const ts = (t) => {
      const ms = Math.round(Math.max(0, t) * 1000);
      const p = (n, w = 2) => String(n).padStart(w, '0');
      return `${p(Math.floor(ms / 3600000))}:${p(Math.floor(ms / 60000) % 60)}:${p(Math.floor(ms / 1000) % 60)},${p(ms % 1000, 3)}`;
    };
    let off = 0, n = 1, out = '';
    for (const r of recs) {
      const t = transcripts.got.get(r.id);
      for (const s of (t && t.segments) || []) out += `${n++}\n${ts(s.start + off)} --> ${ts(s.end + off)}\n${s.text}\n\n`;
      off += r.audio_secs || 0;
    }
    const a = h('a', { href: URL.createObjectURL(new Blob([out], { type: 'application/x-subrip' })), download: `qso-${MHZ(g.freqs[0], 4)}-${new Date(g.start_ms).toISOString().replace(/[:.]/g, '')}.srt` });
    document.body.append(a); a.click(); a.remove();
    setTimeout(() => URL.revokeObjectURL(a.href), 5000);
  }
  // The text of the overs of open QSOs, fetched as they're opened.
  async function loadText() {
    const recs = [...qsos.values()].filter((g) => open.has(g.id)).flatMap((g) => g.takes.map(takeRec));
    const had = transcripts.got.size;
    try { await transcripts.load(recs); } catch (_) { return; }
    if (transcripts.got.size !== had) render();
  }

  function render() {
    const list = [...qsos.values()].sort((a, b) => b.start_ms - a.start_ms || b.id - a.id);
    const rows = [];
    let day = null;
    for (const g of list) {
      const d = dayOf(g);
      if (d !== day) { day = d; rows.push(h('tr', { class: 'day' }, h('td', { colspan: 7 }, d))); }
      rows.push(...rowsOf(g));
    }
    tbody.replaceChildren(...rows);
    loadText();
    const n = list.length;
    $('#rec-count').textContent = `${fmtCount(n)}${nextBefore ? '+' : ''} QSO${n === 1 ? '' : 's'}${showOrphans ? '' : ', lone overs hidden'}`;
    status.hidden = n > 0 || nextBefore === undefined;
    status.textContent = nextBefore ? 'No QSOs in this stretch.' : 'No QSOs match.';
    more.hidden = !nextBefore;
    if (player.list.length && player.open) {
      const cur = player.list[player.index];
      if (cur) document.querySelectorAll(`[data-rec="${cur.id}"]`).forEach((x) => x.classList.add('playing'));
      if (player.source && player.source.continuous) player.renderNav();
    }
  }

  /** Fold a window of QSOs in: each replaces what was there under its id,
   * and one playing keeps its playlist array (so it grows while heard). */
  function merge(res, newest) {
    if (newest) {
      // The newest window is the truth for its stretch of time.
      for (const [id, g] of qsos) if (g.start_ms >= res.since * 1000 && !res.items.some((x) => x.id === id) && g.list !== player.list) qsos.delete(id);
    }
    for (const g of res.items) {
      const old = qsos.get(g.id);
      if (old && old.list) {
        g.list = old.list;
        const playing = player.list === g.list && player.open ? g.list[player.index] : null;
        playlist(g);
        if (playing) {
          const j = g.list.findIndex((r) => r.id === playing.id);
          if (j >= 0) player.index = j;
        }
      }
      qsos.set(g.id, g);
    }
  }

  async function fetchWindow(before, hours) {
    const q = recordingQuery(params);
    if (before) q.set('before', String(before));
    if (hours) q.set('hours', String(hours));
    if (showOrphans) q.set('orphans', 'true');
    return api(`/qsos?${q}`);
  }

  /** Older windows until a few QSOs show or there's nothing older. */
  async function loadOlder() {
    if (more.disabled || nextBefore === null) return;
    more.disabled = true;
    try {
      for (let n = 0; n < 14; n++) {
        const had = qsos.size;
        const res = await fetchWindow(nextBefore, null);
        if (cursor === null) cursor = res.cursor;
        merge(res, nextBefore === undefined);
        nextBefore = res.next_before;
        if (qsos.size - had >= 5 || nextBefore === null) break;
      }
    } catch (e) {
      status.hidden = false; status.textContent = e.message;
    } finally { more.disabled = false; }
    render();
  }
  more.onclick = loadOlder;

  /** The newest window again, as recordings come in. */
  async function refresh() {
    try {
      const res = await fetchWindow(null, null);
      merge(res, true);
      render();
    } catch (_) { /* the next one */ }
  }

  function select(id, scroll) {
    selId = id;
    onSelect(id);
    tbody.querySelectorAll('tr.selected').forEach((x) => x.classList.remove('selected'));
    const row = tbody.querySelector(`tr.take-row[data-rec="${id}"]`);
    if (row) { row.classList.add('selected'); if (scroll) revealRow(row, true); }
  }

  /** A call picked on the timeline or linked: open its QSO and play it
   * from there, loading back as far as it when it's older than what's
   * shown. On its own when no QSO holds it (a lone over, say). */
  async function pick(id, { autoplay = true } = {}) {
    let [g, k] = qsoOf(id);
    if (!g) {
      let r;
      try { r = await api(`/recordings/${id}`); } catch (_) { return; }
      const oldest = Math.min(...[...qsos.values()].map((x) => x.start_ms), Date.now()) / 1000;
      const at = r.start_ns / 1e9;
      if (at < oldest && nextBefore) {
        // One window from the oldest shown back past the call keeps the
        // list without gaps.
        const hours = Math.min(168, Math.ceil((nextBefore - at) / 3600) + 1);
        try {
          const res = await fetchWindow(nextBefore, hours);
          merge(res, false);
          nextBefore = res.next_before;
        } catch (_) { /* play it alone */ }
        [g, k] = qsoOf(id);
      }
      if (!g) {
        select(id);
        render();
        if (canAudio()) player.play([r], 0, { label: 'Single call', title: 'Not part of a QSO shown here, so there is no previous or next' }, { autoplay });
        return;
      }
    }
    open.add(g.id);
    render();
    const t = g.takes[k];
    // A copy picked on the timeline plays at this point of the QSO.
    if (t.rec && id !== t.rec.id && takeRec(t).id !== id) {
      try { recs.set(id, recs.get(id) || await api(`/recordings/${id}`)); chosen.set(t.rec.id, id); render(); } catch (_) { /* the best one */ }
    }
    select(id);
    if (canAudio()) playQso(g, k, { autoplay });
    requestAnimationFrame(() => revealRow(tbody.querySelector(`tr.take-row[data-rec="${id}"]`), true));
  }

  // What plays from a QSO becomes the selection.
  const onPlay = (r) => { if (player.source && player.source.continuous && r.id !== selId && tbody.querySelector(`tr.take-row[data-rec="${r.id}"]`)) select(r.id); };
  player.listeners.add(onPlay);
  const ready = loadOlder();
  const stopLive = params.get('until') ? null : whenStored('recordings', refresh);
  return {
    el, pick, ready,
    dispose() { player.listeners.delete(onPlay); if (stopLive) stopLive(); },
  };
}
