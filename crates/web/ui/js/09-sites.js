// Several scanners as one: the site picker and the All sites page.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ---------- sites ----------
// Every page works for one site: this scanner at /, another one used through
// it at /site/<name>/ (see SITE in 01-core.js). Changing sites is following
// a link, so an address always says which site it is about.
const siteHref = (name, hash) => `${name ? `/site/${encodeURIComponent(name)}/` : '/'}${hash}`;
const siteLabel = (name) => {
  const s = (state.sites || []).find((x) => (x.name || '') === (name || ''));
  return s ? s.label : name || '';
};

/** Fill the picker in the top bar; without other sites there is none. */
async function loadSites() {
  try { state.sites = await api('/sites', { hub: true }); } catch (_) { state.sites = []; }
  const pick = $('#site-pick');
  const many = state.sites.length > 1;
  pick.hidden = !many;
  $('#brand-sub').hidden = many;
  if (!many) return;
  fill(pick,
    h('option', { value: '*', selected: state.view === 'sites' }, 'All sites'),
    state.sites.map((s) => h('option', { value: s.name || '', selected: state.view !== 'sites' && (s.name || '') === SITE }, s.connected ? s.label : `${s.label} (away)`)));
  pick.onchange = () => {
    if (pick.value === '*') { location.href = siteHref('', '#/sites'); return; }
    // The same page there, without what was picked here: a channel or a
    // recording is one site's own.
    const page = state.view === 'sites' ? 'live' : state.view;
    const to = siteHref(pick.value, `#/${page}`);
    if (to.split('#')[0] === location.pathname) location.hash = `#/${page}`;
    else location.href = to;
  };
}

/** What every site is hearing, and all their recordings in one list. */
function viewSites(root, params) {
  const cards = h('div', { class: 'site-cards' });
  const list = h('ul', { class: 'rec-list' });
  const more = h('button', { type: 'button' }, 'Older');
  const moreRow = h('div', { class: 'row site-more', hidden: true }, more);
  const empty = h('div', { class: 'empty' }, 'Loading…');
  const timeline = can('recordings.view') ? timelinePanel({
    params, page: 'sites', path: '/recordings/timeline', query: recordingQuery,
    sites: () => (state.sites || []).map((s) => s.name || ''),
    noun: ['call', 'calls'], label: 'Timeline of the recordings of all sites, time across and frequency up, by band',
    hint: canPlay() ? 'Hover a call for details, click to play' : 'Hover a call for details',
    describe: (sp) => [h('span', { class: 'muted' }, siteLabel(splitKey(sp[0]).site))],
    onPick: pick,
    selectedId: () => (player.open && player.list[player.index] ? recKey(player.list[player.index]) : null),
  }) : null;
  const ranged = params.get('since') || params.get('until');
  root.append(h('div', { class: 'page-title' }, h('h1', {}, 'All sites'), helpLink('sites')), cards);
  if (timeline) {
    root.append(timeline.el, h('section', { class: 'panel' },
      h('div', { class: 'panel-head' }, h('h2', {}, ranged ? 'Recordings of that time, everywhere' : 'Latest recordings, everywhere')), empty, list, moreRow));
  }

  // --- a card for each site ---
  const bodies = new Map();
  function drawCards() {
    fill(cards, (state.sites || []).map((s) => {
      const body = h('div', { class: 'panel-body' });
      bodies.set(s.name || '', body);
      return h('section', { class: 'panel' },
        h('div', { class: 'panel-head' }, h('h2', {}, h('a', { href: siteHref(s.name, '#/live') }, s.label)), h('span', { class: 'spacer' }),
          h('span', { class: `link-state ${s.connected ? 'up' : 'down'}` }, h('i'), h('span', {}, s.connected ? 'Connected' : 'Away'))), body);
    }));
  }
  async function look() {
    if (document.visibilityState !== 'visible') return;
    try {
      const was = JSON.stringify(state.sites);
      state.sites = await api('/sites', { hub: true });
      if (was !== JSON.stringify(state.sites) || !bodies.size) drawCards();
    } catch (_) { /* as it was */ }
    await Promise.all((state.sites || []).map(async (s) => {
      const body = bodies.get(s.name || '');
      if (!body) return;
      if (!s.connected) {
        const seen = s.last_seen_ns ? ` since ${dateTimeFmt.format(nsDate(s.last_seen_ns))}` : '';
        fill(body, h('p', { class: 'muted' }, s.last_seen_ns ? `Not connected${seen}. What it heard until then is still here.` : 'Has not connected yet.'));
        return;
      }
      if (!can('live.view')) { fill(body, h('p', { class: 'muted' }, 'Live status is private.')); return; }
      try {
        const st = await api(s.name ? `/sites/${s.name}/status` : '/status', { hub: true });
        const air = st.active.length
          ? h('ul', { class: 'site-air' }, st.active.map((a) => h('li', {}, h('span', { class: 'mono' }, MHZ(a.freq_hz)), h('span', { class: 'muted' }, fmtSecs(a.secs)))))
          : h('p', { class: 'muted' }, 'Nothing on the air right now.');
        fill(body, air, h('p', { class: 'muted site-foot' }, `${st.source} · up ${fmtUptime(st.uptime_s)}${st.version ? ` · version ${st.version}` : ''}`));
      } catch (ex) { fill(body, h('p', { class: 'muted' }, ex.message)); }
    }));
  }

  // --- the recordings, newest first ---
  // The player follows this same array, so it is changed in place.
  const items = [];
  let next = null;
  function page(after) {
    const q = recordingQuery(params);
    q.set('limit', '50');
    if (after) q.set('after', after);
    return api(`/sites/recordings?${q}`, { hub: true })
      // Their transcripts are on each site's own pages.
      .then((r) => ({ ...r, items: r.items.map((x) => ({ ...x, transcript: null })) }));
  }
  const source = { label: 'All sites', title: 'Previous and next follow the recordings of all sites', more: older, hasMore: () => !!next };
  function drawList() {
    empty.hidden = items.length > 0;
    empty.textContent = 'No recordings yet.';
    moreRow.hidden = !next;
    const now = player.open ? player.list[player.index] : null;
    fill(list, items.map((r, i) => h('li', { dataset: { rec: recKey(r) }, class: now && recKey(now) === recKey(r) ? 'playing' : '' },
      canPlay() ? playButton(items, i, source) : null,
      h('span', { class: 'f' }, MHZ(r.freq_hz)),
      h('a', { class: 'site-tag', href: siteHref(r.site, `#/recordings?id=${r.id}`) }, siteLabel(r.site)),
      h('span', { class: 'meta' }, [`${dayLabel(nsDate(r.start_ns))} ${timeFmt.format(nsDate(r.start_ns))}`, r.channel, callLabel(r), fmtSecs(r.audio_secs)].filter(Boolean).join(' · ')))));
  }
  /** Make `rows` the list, newest first; the player keeps its place. */
  function setItems(rows) {
    const playing = player.list === items && player.open ? items[player.index] : null;
    const same = (x) => recKey(x) === recKey(playing);
    if (playing && !rows.some(same)) rows = [...rows, playing];
    rows.sort((a, b) => b.start_ns - a.start_ns);
    items.splice(0, items.length, ...rows);
    if (playing) { player.index = items.findIndex(same); player.renderNav(); }
  }
  async function older() {
    more.disabled = true;
    try {
      const from = next;
      const r = await page(from);
      // The list started over, or someone else asked for this page too.
      if (next !== from) return;
      const have = new Set(items.map(recKey));
      next = r.next;
      setItems([...items, ...r.items.filter((x) => !have.has(recKey(x)))]);
      drawList();
    } finally { more.disabled = false; }
  }
  more.onclick = () => older().catch((ex) => { more.textContent = ex.message; });
  async function newest() {
    if (!can('recordings.view') || document.visibilityState !== 'visible') return;
    try {
      const r = await page();
      const have = new Set(items.map(recKey));
      const fresh = r.items.filter((x) => !have.has(recKey(x)));
      // A site that was away brings older ones along.
      if (items.length && fresh.length < r.items.length) setItems([...fresh, ...items]);
      else { next = r.next; setItems([...r.items]); }
      if (fresh.length || !items.length) drawList();
      if (fresh.length) timeline.load();
    } catch (ex) { if (!items.length) { empty.hidden = false; empty.textContent = ex.message; } }
  }

  /** A call picked on the timeline: played from the list, or by itself. */
  async function pick(key) {
    if (!canPlay()) return;
    const i = items.findIndex((r) => recKey(r) === key);
    if (i >= 0) { player.play(items, i, source); return; }
    const { site, id } = splitKey(key);
    try {
      const r = await api(`${site ? `/sites/${site}` : ''}/recordings/${id}`, { hub: true });
      player.play([{ ...r, site: site || null, transcript: null }], 0, { label: 'Single call', title: 'Played from the timeline; it isn’t in the list, so there is no previous or next' });
    } catch (_) { /* gone since */ }
  }

  look(); newest();
  if (timeline) timeline.load();
  const timers = [setInterval(look, 5000)];
  // Nothing new comes into a time range with an end.
  if (!params.get('until')) timers.push(setInterval(newest, 10000));
  return () => { timers.forEach(clearInterval); if (timeline) timeline.dispose(); };
}

/** Admin: the sites used through this scanner. */
function adminSites(el) {
  const tbody = h('tbody');
  const name = h('input', { type: 'text', required: true, maxlength: 32, pattern: '[a-z0-9][a-z0-9\\-]*', placeholder: 'scanner2', title: 'Lowercase letters, digits and dashes' });
  const label = h('input', { type: 'text', maxlength: 60, placeholder: 'What people see' });
  const msg = h('div');
  const add = h('form', { class: 'filters', onsubmit: async (e) => {
    e.preventDefault();
    try {
      const r = await api('/admin/sites', { method: 'POST', body: { name: name.value.trim(), label: label.value } });
      fill(msg, h('div', { class: 'secret' }, h('code', {}, r.key)),
        h('p', { class: 'muted' }, 'It won’t be shown again. At the site, put it in ', h('code', {}, 'SCANNER_HUB_KEY'), ' in the ', h('code', {}, '.env'), ' file in its recordings folder, and start it with ', h('code', {}, `--hub ${location.origin}`), '.'));
      name.value = ''; label.value = '';
      load();
    } catch (ex) { fill(msg, h('div', { class: 'error' }, ex.message)); }
  } }, h('label', {}, 'Name', name), h('label', {}, 'Label', label), h('button', { type: 'submit' }, 'Add, or make a new key'));
  el.append(h('section', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Sites'), helpLink('sites')),
    h('div', { class: 'table-wrap' }, h('table', { class: 'stack' }, h('thead', {}, h('tr', {}, ['Site', 'Name', 'Connection', ''].map((t) => h('th', {}, t)))), tbody)),
    h('div', { class: 'panel-body' },
      h('p', { class: 'muted' }, 'Other scanners used through this one. A site gets all the accounts here, with their passwords (hashed) and one-time codes, and its own accounts are replaced by them. Add only machines you run.'),
      state.session.role === 'admin' ? add : null, msg)));
  async function load() {
    try { state.sites = await api('/sites', { hub: true }); } catch (ex) { fill(tbody, h('tr', {}, h('td', { colspan: 4, class: 'error' }, ex.message))); return; }
    const others = state.sites.filter((s) => s.name);
    fill(tbody, others.length ? others.map((s) => h('tr', {},
      h('td', {}, h('a', { href: siteHref(s.name, '#/live') }, s.label)), h('td', { class: 'mono' }, s.name),
      h('td', {}, s.connected ? 'Connected' : s.last_seen_ns ? `Away since ${dateTimeFmt.format(nsDate(s.last_seen_ns))}` : 'Never connected'),
      h('td', {}, confirmButton('Remove', 'Delete its copy here too?', async () => { await api(`/admin/sites/${s.name}`, { method: 'DELETE' }); await load(); loadSites(); }, 'danger'))))
      : h('tr', {}, h('td', { colspan: 4, class: 'empty' }, 'None yet.')));
  }
  load();
}

