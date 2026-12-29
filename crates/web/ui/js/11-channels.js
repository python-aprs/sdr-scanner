// The Channels page.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ----- Channels -----
function viewChannels(root, params) {
  root.append(h('div', { class: 'page-title' }, h('h1', {}, 'Channels'), helpLink('channels'), h('span', { class: 'muted', id: 'ch-count' })));
  const filters = [['named', 'Named'], ['repeaters', 'Repeaters'], ['all', 'All'], ['grid', 'Grid'], ['priority', 'Priority'], ['locked', 'Locked out']];
  let filter = 'named';
  // #/channels?freq=146.5200 (from a Live row): show and mark that channel.
  const linked = channelAt(parseFloat(params.get('freq')) * 1e6);
  let selectedHz = linked ? linked.freq_hz : null;
  const search = h('input', { type: 'search', placeholder: 'Search name, tone or MHz', 'aria-label': 'Search channels' });
  const chips = h('div', { class: 'chips' }, filters.map(([k, t]) =>
    h('button', { type: 'button', class: 'chip', 'aria-pressed': String(k === filter), onclick: () => { filter = k; chips.querySelectorAll('.chip').forEach((c, i) => c.setAttribute('aria-pressed', String(filters[i][0] === k))); render(); } }, t)));
  const tbody = h('tbody');
  root.append(
    h('section', { class: 'panel' },
      h('div', { class: 'panel-head' }, chips, h('span', { class: 'spacer' }), search),
      h('div', { class: 'table-wrap' }, h('table', { class: 'stack channels-table' },
        h('thead', {}, h('tr', {}, ['Frequency', 'Name', 'Type', 'Mode', 'Bandwidth', '', 'Pair', can('channels.edit') ? 'Change' : ''].map((t) => h('th', {}, t)))),
        tbody))));
  search.oninput = render;

  function matches(c) {
    switch (filter) {
      case 'named': if (!c.name) return false; break;
      case 'repeaters': if (!c.kind.startsWith('repeater')) return false; break;
      case 'grid': if (c.kind !== 'grid') return false; break;
      case 'priority': if (!c.priority) return false; break;
      case 'locked': if (!c.locked_out) return false; break;
      default: break;
    }
    const q = search.value.trim().toLowerCase();
    const sites = (c.sites || []).map((st) => `${st.name} ${st.tone || ''}`).join(' ');
    return !q || `${c.name || ''} ${sites}`.toLowerCase().includes(q) || MHZ(c.freq_hz, 4).includes(q);
  }

  function render() {
    const active = new Set(((state.status && state.status.active) || []).map((a) => {
      const c = channelAt(a.freq_hz); return c ? c.freq_hz : null;
    }));
    const rows = state.channels.filter(matches).sort((a, b) => a.freq_hz - b.freq_hz);
    $('#ch-count').textContent = `${fmtCount(rows.length)} of ${fmtCount(state.channels.length)} watched`;
    tbody.replaceChildren(...(rows.length ? rows.map((c) => h('tr', {
      id: `ch-${Math.round(c.freq_hz)}`,
      class: `${can('recordings.view') ? 'clickable' : ''}${active.has(c.freq_hz) ? ' is-active' : ''}${c.freq_hz === selectedHz ? ' selected' : ''}`,
      title: can('recordings.view') ? 'Show recordings' : null,
      onclick: can('recordings.view') ? () => { location.hash = `#/recordings?freq=${MHZ(c.freq_hz, 4)}`; } : null,
    },
    h('td', { class: 'mono' }, MHZ(c.freq_hz, 4)),
    h('td', { class: 'grow' }, c.name || h('span', { class: 'muted' }, '–'),
      // Repeaters sharing this frequency, told apart by tone.
      c.sites ? h('ul', { class: 'sites' }, c.sites.map((st) =>
        h('li', {}, h('span', { class: 'mono' }, st.tone || 'no tone'), ' ', st.name))) : null),
    h('td', {}, kindLabel[c.kind] || c.kind),
    h('td', {}, c.mode.toUpperCase()),
    h('td', { class: 'mono' }, `${(c.bandwidth_hz / 1e3).toFixed(c.bandwidth_hz % 1e3 ? 1 : 0)} kHz`),
    h('td', {}, active.has(c.freq_hz) ? h('span', { class: 'badge live' }, 'On air') : null,
      c.priority ? h('span', { class: 'badge prio' }, 'Priority') : null,
      c.wide_audio ? h('span', { class: 'badge', title: 'Recorded up to 6.8 kHz instead of 3.4, for data modes that need it' }, 'Wide audio') : null,
      c.no_decode ? h('span', { class: 'badge', title: 'Its recordings aren’t looked through for pictures and other data' }, 'No decoding') : null,
      c.locked_out ? h('span', { class: 'badge lock' }, 'Locked out') : null,
      c.spur ? h('span', { class: 'badge', title: 'Locked out automatically: a carrier that stayed on with a steady level, like a birdie or a beacon. Reset or Remove to unlock.' }, 'Spur') : null,
      c.overridden && !c.spur ? h('span', { class: 'badge', title: 'Changed in the web UI; Reset goes back to the config file' }, 'Edited') : null),
    h('td', { class: 'mono' }, c.pair_hz ? h('a', { href: `#/channels`, onclick: (e) => { e.preventDefault(); e.stopPropagation(); jump(c.pair_hz); } }, `${c.kind === 'repeater_output' ? 'in' : 'out'} ${MHZ(c.pair_hz, 4)}`) : null),
    h('td', { class: 'actions' }, can('channels.edit') ? actions(c) : null))) :
      [h('tr', {}, h('td', { colspan: 8, class: 'empty' }, 'No channels match.'))]));
  }

  function actions(c) {
    const run = (fn) => async (e) => {
      e.stopPropagation();
      const b = e.currentTarget; b.disabled = true;
      try { await fn(); render(); } catch (ex) { b.disabled = false; b.textContent = ex.message; }
    };
    return [
      // Locking out stops decoding and recording for everyone, so it asks
      // first. (To silence a channel just for yourself, use its Mute on
      // the Live page.)
      c.kind === 'lockout' ? null : c.locked_out
        ? h('button', { type: 'button', class: 'mini', onclick: run(() => editChannel(c.freq_hz, { locked_out: false })) }, 'Unlock')
        : lockOutButton(c),
      c.kind === 'lockout' ? null : h('button', { type: 'button', class: 'mini', onclick: run(() => editChannel(c.freq_hz, { priority: !c.priority })) }, c.priority ? 'No priority' : 'Priority'),
      c.overridden ? h('button', { type: 'button', class: 'mini', title: 'Back to the config file', onclick: run(() => resetChannel(c.freq_hz)) }, c.kind === 'lockout' ? 'Remove' : 'Reset') : null,
    ];
  }

  // The first click asks, the second (within 4 s) locks out. The table is
  // rebuilt on every status update, so the question is kept here rather
  // than on the button.
  let asking = null, askTimer = null;
  function lockOutButton(c) {
    const b = h('button', {
      type: 'button', class: 'mini danger',
      title: 'Stop decoding and recording this channel for everyone. To silence it just for you, use Mute on the Live page',
      onclick: async (e) => {
        e.stopPropagation();
        clearTimeout(askTimer);
        if (asking !== c.freq_hz) {
          asking = c.freq_hz;
          askTimer = setTimeout(() => { asking = null; render(); }, 4000);
          render();
          return;
        }
        asking = null;
        b.disabled = true;
        try { await editChannel(c.freq_hz, { locked_out: true }); render(); } catch (ex) { b.disabled = false; b.textContent = ex.message; }
      },
    }, asking === c.freq_hz ? 'Lock out for everyone?' : 'Lock out');
    return b;
  }

  function jump(hz) {
    const row = document.getElementById(`ch-${Math.round(hz)}`);
    if (!row) { filter = 'all'; chips.querySelectorAll('.chip').forEach((c, i) => c.setAttribute('aria-pressed', String(filters[i][0] === 'all'))); render(); }
    const r = document.getElementById(`ch-${Math.round(hz)}`);
    if (r) { r.scrollIntoView({ block: 'center', behavior: 'smooth' }); r.classList.add('playing'); setTimeout(() => r.classList.remove('playing'), 1600); }
  }

  const listener = (kind) => { if (kind === 'status') render(); };
  live.listeners.add(listener);
  render();
  if (selectedHz !== null) {
    // A channel the current filter hides: show them all.
    if (!document.getElementById(`ch-${Math.round(selectedHz)}`)) {
      filter = 'all'; chips.querySelectorAll('.chip').forEach((c, i) => c.setAttribute('aria-pressed', String(filters[i][0] === 'all'))); render();
    }
    const r = document.getElementById(`ch-${Math.round(selectedHz)}`);
    if (r) r.scrollIntoView({ block: 'center' });
  }
  return () => { live.listeners.delete(listener); clearTimeout(askTimer); };
}

