// The AllStarLink node page: on the air now, links, and history.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ---------- node ----------
/** Show the Node tab when the scanner watches a node, to those who may. */
async function loadNodeTab() {
  state.hasNode = false;
  if (can('node.view')) {
    try {
      await api('/node?history=false');
      state.hasNode = true;
    } catch (_) { /* no node */ }
  }
  renderTabs();
}

const NODE_MODES = { T: 'Transceive', R: 'Monitor', C: 'Connecting', L: 'Local monitor' };

/** "3 min ago" style, from Unix ms. */
function agoMs(ms, now) {
  const s = Math.max(0, (now - ms) / 1000);
  if (s < 60) return `${Math.round(s)} s ago`;
  if (s < 3600) return `${Math.round(s / 60)} min ago`;
  if (s < 86400) return `${(s / 3600).toFixed(s < 36000 ? 1 : 0)} h ago`;
  return `${Math.round(s / 86400)} d ago`;
}
/** A duration in seconds as 1:05:03, 4:12 or 7 s. */
function fmtLong(s) {
  s = Math.max(0, Math.round(s));
  if (s < 60) return `${s} s`;
  const hh = Math.floor(s / 3600), mm = Math.floor((s % 3600) / 60), ss = s % 60;
  return hh ? `${hh}:${String(mm).padStart(2, '0')}:${String(ss).padStart(2, '0')}` : `${mm}:${String(ss).padStart(2, '0')}`;
}
/** Talk time for a stat tile: 0 s, 42 s, 12 min, 3.4 h. */
function fmtTalk(s) {
  if (s < 60) return `${Math.round(s)} s`;
  if (s < 3600) return `${Math.round(s / 60)} min`;
  return `${(s / 3600).toFixed(1)} h`;
}

/** Today, Yesterday or Dec 13. */
function shortDay(d) {
  const t = new Date(); t.setHours(0, 0, 0, 0);
  const days = Math.round((t - new Date(d).setHours(0, 0, 0, 0)) / 86400000);
  if (days === 0) return 'Today';
  if (days === 1) return 'Yesterday';
  return new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' }).format(d);
}

/** Buttons for the commands this person may give `node` (null: the first);
 * hidden when there are none. */
function commandsPanel(node) {
  const body = h('div', { class: 'node-commands' });
  const said = h('p', { role: 'status', class: 'node-said' });
  const el = h('section', { class: 'panel', hidden: true },
    h('div', { class: 'panel-head' }, h('h2', {}, 'Commands'), helpLink('codes')), body, said);
  const which = node ? `?node=${node}` : '';
  const say = (cls, text) => { said.className = `node-said ${cls}`; said.textContent = text; };
  const give = async (c, arg) => {
    const what = arg ? `${c.label}: ${arg}` : c.label;
    say('muted', `${what}…`);
    for (const b of body.querySelectorAll('button')) b.disabled = true;
    try {
      const r = await api(`/node/commands/${c.id}${which}`, { method: 'POST', body: { arg } });
      say('ok', r.done ? `${what}: sent.` : `${what}: started, still going.`);
    } catch (ex) { say('error', `${what}: ${ex.message}`); } finally {
      for (const b of body.querySelectorAll('button')) b.disabled = false;
    }
  };
  api(`/node/commands${which}`).then((all) => {
    if (!all.length) return;
    const row = (list) => {
      const withNumber = list.filter((c) => c.arg), plain = list.filter((c) => !c.arg);
      // Commands that take the same kind of number share its box.
      const rows = [...new Set(withNumber.map((c) => c.arg))].map((name) => {
        const arg = h('input', { type: 'text', inputmode: 'numeric', pattern: '[0-9]+', maxlength: 10, 'aria-label': name, placeholder: name });
        const press = (c) => {
          const v = arg.value.trim();
          if (/^[0-9]+$/.test(v)) give(c, v); else { say('error', `${name}: digits only.`); arg.focus(); }
        };
        return h('div', { class: 'row' }, arg, withNumber.filter((c) => c.arg === name).map((c) => commandButton(c, () => press(c))));
      });
      if (plain.length) rows.push(h('div', { class: 'row' }, plain.map((c) => commandButton(c, () => give(c, '')))));
      return rows;
    };
    for (const [name, list] of commandGroups(all.filter((c) => c.web))) {
      body.append(h('div', { class: 'group', role: 'group', 'aria-label': name || 'Other' }, h('h3', {}, name || 'Other'), h('div', { class: 'rows' }, row(list))));
    }
    const mayCode = can('node.codes');
    const keyed = all.filter((c) => c.dtmf && (c.open || mayCode));
    if (keyed.length) {
      const start = (c) => c.open ? '*' : '*88 + code + ';
      const keys = (c) => start(c) + c.dtmf.replace(/[NX]$/, ` + ${(c.arg || '').toLowerCase()}`);
      const pair = (key, what) => [h('dt', { class: 'mono' }, key), h('dd', {}, what)];
      const pairs = (c) => [...pair(keys(c), c.label),
        ...(c.choices || []).flatMap(([n, what]) => pair(start(c) + c.dtmf.replace(/[NX]$/, n), what))];
      body.append(h('details', {}, h('summary', {}, 'From a radio'),
        keyed.some((c) => !c.open) ? h('p', { class: 'muted' }, 'The code is a one-time code from ', h('a', { href: '#/account' }, 'your account'), '.') : null,
        commandGroups(keyed).flatMap(([name, list]) => [h('h3', {}, name || 'Other'),
          h('dl', { class: 'kv' }, list.flatMap(pairs)),
          list.filter((c) => c.choices && !c.choices.length).map((c) => h('p', { class: 'muted' }, `${c.label}: no ${c.arg.toLowerCase()} is set up.`))])));
    }
    el.hidden = false;
  }).catch(() => { /* none on this scanner */ });
  return el;
}

/** [heading, commands] in the order the headings first come up. */
function commandGroups(list) {
  const groups = new Map();
  for (const c of list) {
    const name = c.group || '';
    if (!groups.has(name)) groups.set(name, []);
    groups.get(name).push(c);
  }
  return [...groups];
}

function commandButton(c, act) {
  const sure = async () => { await act(); b.dataset.confirm = ''; b.textContent = c.label; };
  const b = c.confirm ? confirmButton(c.label, 'Really?', sure) : h('button', { type: 'button', onclick: act }, c.label);
  if (c.detail) b.title = c.detail;
  return b;
}

/** The node of #/node?node=2000, else the scanner's first. */
function viewNode(root, params) {
  const picked = params.get('node');
  const others = h('nav', { class: 'node-others', 'aria-label': 'Nodes', hidden: true });
  const title = h('h1', {}, 'Node');
  const sub = h('span', { class: 'muted' });
  root.append(h('div', { class: 'page-title' }, title, helpLink('node'), sub), others);
  const onAir = h('div', { class: 'node-state', role: 'status', 'aria-live': 'polite' });
  const stats = h('div', { class: 'stats' });
  const linksBody = h('tbody');
  const network = h('div', { class: 'node-network muted' });
  const chartHours = h('div', { class: 'node-chart' });
  const chartDays = h('div', { class: 'node-chart' });
  const oversBody = h('tbody');
  let oversShown = 20;
  const moreOvers = h('button', { type: 'button', hidden: true }, 'Show more');
  moreOvers.onclick = () => { oversShown += 40; renderHistory(); };
  const logBody = h('tbody');
  const topBody = h('tbody');
  const panel = (name, ...kids) => h('section', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, name)), ...kids);
  const table = (cls, heads, body) => h('div', { class: 'table-wrap' }, h('table', { class: `node-table node-${cls} stack` },
    h('thead', {}, h('tr', {}, heads.map((t) => h('th', { class: /^(Length|Overs|Talk|Linked)/.test(t) ? 'num' : null }, t)))), body));
  root.append(onAir, commandsPanel(picked), stats,
    h('div', { class: 'grid node-grid' },
      panel('Linked nodes', table('links', ['Node', 'Name', 'Mode', 'Way', 'Linked for', 'Talking'], linksBody), network),
      panel('Activity', h('div', { class: 'node-legend' },
        h('span', { class: 'sw tx' }), 'Transmitting', h('span', { class: 'sw rx' }), 'Receiving'),
      h('h3', { class: 'node-sub' }, 'Last 24 hours'), chartHours,
      h('h3', { class: 'node-sub' }, 'Last 14 days'), chartDays)),
    h('div', { class: 'grid node-grid' },
      panel('Recent overs', table('overs', ['Time', 'What', 'Length', 'From'], oversBody), h('div', { class: 'more' }, moreOvers)),
      h('div', { class: 'grid' },
        panel('Nodes this week', table('top', ['Node', 'Name', 'Overs', 'Talk time', 'Linked'], topBody)),
        panel('Link history', table('log', ['Node', 'Name', 'Linked', 'Until', 'For'], logBody)))));

  let data = null;       // last full answer
  let skew = 0;          // server clock minus ours, ms
  let timer = null;
  let lastFull = 0;
  let stopped = false;
  const nowMs = () => Date.now() + skew;

  const nameOf = (node) => (data && data.names[node]) || null;
  const local = (node) => data && (node === data.now.node || data.now.local_nodes.includes(node));
  function nodeCell(node) {
    if (node === 'local') return 'This node’s receiver';
    return h('span', { class: 'mono' }, node);
  }
  function nameCell(node, short = false) {
    const n = nameOf(node);
    if (n && short) return h('span', { title: [n.description, n.location].filter(Boolean).join(' · ') }, h('strong', {}, n.callsign || n.description || ''));
    if (n) {
      return h('span', { title: [n.description, n.location].filter(Boolean).join(' · ') },
        h('strong', {}, n.callsign || ''), n.description ? ` ${n.description}` : '', n.location ? h('span', { class: 'muted' }, ` · ${n.location}`) : '');
    }
    if (local(node)) return h('span', { class: 'muted' }, node === data.now.node ? 'This node' : short ? 'Private' : 'Private node on this system');
    return h('span', { class: 'muted' }, '–');
  }
  /** Who an over came from, as short text. */
  function fromText(o) {
    if (o.kind === 'rx') return 'Local radio';
    if (!o.nodes.length) return 'ID / telemetry';
    return o.nodes.map((n) => {
      if (n === 'local') return 'Local radio';
      const nm = nameOf(n);
      return nm && nm.callsign ? `${n} ${nm.callsign}` : n;
    }).join(', ');
  }

  function renderNow() {
    const n = data.now, now = nowMs();
    const me = nameOf(n.node);
    title.textContent = `Node ${n.node}`;
    sub.textContent = me ? [me.callsign, me.description].filter(Boolean).join(' · ') : '';
    others.hidden = data.nodes.length < 2;
    fill(others, data.nodes.map((x) => h('a', { href: `#/node?node=${x.number}`, 'aria-current': x.number === n.node ? 'page' : null },
      h('span', { class: 'mono' }, x.number), ` ${x.name}`)));
    let cls, head, detail;
    if (!n.ami) {
      cls = 'off'; head = 'Not connected to the node';
      detail = n.error ? `${n.error}${n.since_ms ? ` (since ${agoMs(n.since_ms, now)})` : ''}` : '';
    } else if (n.tx) {
      const from = n.links.filter((l) => l.keyed).map((l) => {
        const nm = nameOf(l.node);
        return nm && nm.callsign ? `${l.node} ${nm.callsign}` : l.node;
      });
      cls = 'tx'; head = `Transmitting ${fmtLong((now - n.tx_since_ms) / 1000)}`;
      detail = from.length ? `Audio from ${from.join(', ')}` : (n.rx ? 'Local radio' : 'ID or telemetry');
    } else if (n.rx) {
      cls = 'rx'; head = `Receiving ${fmtLong((now - n.rx_since_ms) / 1000)}`;
      detail = 'A local station is on the air; its audio goes out to the links';
    } else {
      cls = 'idle'; head = 'Idle';
      const last = data.history && data.history.overs.find((o) => o.kind === 'tx' && o.end_ms);
      detail = last ? `Last transmitted ${agoMs(last.end_ms, now)}` : 'No transmissions recorded yet';
    }
    fill(onAir, h('div', { class: `node-pill ${cls}` }, h('i'), head), h('span', { class: 'muted' }, detail));

    fill(linksBody, n.links.length ? n.links.map((l) => h('tr', { class: l.keyed ? 'keyed' : null },
      h('td', {}, nodeCell(l.node)),
      h('td', { class: 'grow' }, nameCell(l.node)),
      h('td', {}, NODE_MODES[l.mode] || (l.established ? 'Linked' : 'Connecting')),
      h('td', {}, l.dir === 'OUT' ? 'Outgoing' : l.dir === 'IN' ? 'Incoming' : l.dir),
      h('td', { class: 'mono', 'data-label': 'for' }, fmtLong((now - l.up_ms) / 1000)),
      h('td', {}, l.keyed ? h('span', { class: 'badge live' }, 'Talking')
        : l.keyed_ms ? h('span', { class: 'muted' }, agoMs(l.keyed_ms, now)) : h('span', { class: 'muted' }, 'Not yet')),
    )) : [h('tr', {}, h('td', { colspan: 6, class: 'empty' }, n.ami ? 'Not linked to any node.' : 'Unknown while the node can’t be reached.'))]);
    const direct = new Set(n.links.map((l) => l.node));
    const beyond = n.network.filter((e) => !direct.has(e.replace(/^[A-Z]+/, '')));
    fill(network, beyond.length ? `Through them, ${beyond.length} more node${beyond.length === 1 ? '' : 's'}: ${beyond.map((e) => e.replace(/^[A-Z]+/, '')).join(', ')}` : '');
  }

  function renderStats() {
    const n = data.now, hist = data.history, now = nowMs();
    const c = Object.fromEntries(n.counters || []);
    const tiles = [
      ['Last hour', hist ? `${fmtCount(hist.hour.tx)} TX · ${fmtTalk(hist.hour.tx_secs)}` : '–'],
      ['Last 24 h', hist ? `${fmtCount(hist.day.tx)} TX · ${fmtTalk(hist.day.tx_secs)}` : '–'],
      ['Last 7 days', hist ? `${fmtCount(hist.week.tx)} TX · ${fmtTalk(hist.week.tx_secs)}` : '–'],
      ['Received, 24 h', hist ? `${fmtCount(hist.day.rx)} · ${fmtTalk(hist.day.rx_secs)}` : '–'],
      ['Links now', String(n.links.length)],
      ['Asterisk up', n.uptime_s !== null && n.uptime_s !== undefined && n.ami ? fmtUptime(n.uptime_s + (now - n.uptime_at_ms) / 1000) : '–'],
      ['Keyups today', c.KeyupsToday !== undefined ? c.KeyupsToday : '–'],
      can('dtmf.view') ? ['Last DTMF', c.LastDtmfCommandExecuted || '–'] : null,
    ].filter(Boolean);
    fill(stats, tiles.map(([k, v]) => h('div', { class: 'stat' }, h('div', { class: 'k' }, k), h('div', { class: 'v', title: v }, v))));
  }

  /** Bars of seconds transmitting and receiving per bucket. */
  function chart(el, buckets, label, width) {
    const max = Math.max(60, ...buckets.map((b) => b.tx_secs + b.rx_secs));
    fill(el, h('div', { class: 'node-bars' }, buckets.map((b) => {
      const tip = `${label(b.start_ms)}: transmitted ${b.tx}× (${fmtTalk(b.tx_secs)}), received ${b.rx}× (${fmtTalk(b.rx_secs)})`;
      return h('div', { class: 'node-bar', title: tip, 'aria-label': tip },
        h('span', { class: 'rx', style: `height:${(b.rx_secs / max) * 100}%` }),
        h('span', { class: 'tx', style: `height:${(b.tx_secs / max) * 100}%` }));
    })), h('div', { class: 'node-axis muted' },
      h('span', {}, label(buckets[0].start_ms)), h('span', {}, `max ${fmtTalk(max)} per ${width}`), h('span', {}, label(buckets[buckets.length - 1].start_ms))));
  }

  function renderHistory() {
    const hist = data.history, now = nowMs();
    if (!hist) return;
    chart(chartHours, hist.hours, (ms) => hmFmt.format(new Date(ms)), 'hour');
    const dFmt = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });
    chart(chartDays, hist.days, (ms) => dFmt.format(new Date(ms)), 'day');
    moreOvers.hidden = hist.overs.length <= oversShown;
    fill(oversBody, hist.overs.length ? hist.overs.slice(0, oversShown).map((o) => {
      const d = new Date(o.start_ms);
      return h('tr', { class: o.end_ms ? null : 'keyed' },
        h('td', { class: 'mono', title: dateTimeFmt.format(d) }, h('span', { class: 'day' }, `${dayLabel(d)} `), timeFmt.format(d)),
        h('td', {}, o.kind === 'tx' ? h('span', { class: 'badge tx' }, 'TX') : h('span', { class: 'badge rx' }, 'RX')),
        h('td', { class: 'mono num' }, o.end_ms ? fmtLong((o.end_ms - o.start_ms) / 1000) : 'now'),
        h('td', { class: 'grow' }, fromText(o)));
    }) : [h('tr', {}, h('td', { colspan: 4, class: 'empty' }, 'Nothing yet.'))]);
    fill(topBody, hist.nodes.length ? hist.nodes.map((t) => h('tr', {},
      h('td', {}, nodeCell(t.node)), h('td', { class: 'grow' }, nameCell(t.node)),
      h('td', { class: 'mono num', 'data-label': 'Overs' }, fmtCount(t.tx)), h('td', { class: 'mono num', 'data-label': 'Talk' }, fmtTalk(t.tx_secs)),
      h('td', { class: 'mono num', 'data-label': 'Linked' }, fmtTalk(t.linked_secs)))) : [h('tr', {}, h('td', { colspan: 5, class: 'empty' }, 'No links this week.'))]);
    fill(logBody, hist.link_log.length ? hist.link_log.map((l) => {
      const d = new Date(l.up_ms);
      return h('tr', { class: l.down_ms ? null : 'keyed' },
        h('td', {}, nodeCell(l.node)), h('td', { class: 'grow' }, nameCell(l.node, true)),
        h('td', { class: 'mono', title: dateTimeFmt.format(d), 'data-label': 'Linked' }, h('span', { class: 'day' }, `${shortDay(d)} `), hmFmt.format(d)),
        h('td', { class: 'mono', 'data-label': 'until' }, l.down_ms ? hmFmt.format(new Date(l.down_ms)) : 'now'),
        h('td', { class: 'mono num' }, fmtLong(((l.down_ms || now) - l.up_ms) / 1000)));
    }) : [h('tr', {}, h('td', { colspan: 5, class: 'empty' }, 'No links yet.'))]);
  }

  // The node now every 2 s; its history every 30 s, or as soon as an
  // over ends or a link changes.
  const shape = (n) => `${n.ami}|${n.tx}|${n.rx}|${n.links.map((l) => l.node).join(',')}`;
  async function poll() {
    timer = null;
    if (stopped) return;
    const t = Date.now();
    const wantFull = !data || t - lastFull > 30000;
    const midnight = new Date(); midnight.setHours(0, 0, 0, 0);
    try {
      const r = await api(`/node?${wantFull ? `day0=${midnight.getTime()}` : 'history=false'}${picked ? `&node=${picked}` : ''}`);
      if (stopped) return;
      skew = r.server_ms - Date.now();
      const changed = data && shape(data.now) !== shape(r.now);
      if (wantFull) { data = r; lastFull = t; } else { data.now = r.now; Object.assign(data.names, r.names); }
      if (changed && !wantFull) { lastFull = 0; timer = setTimeout(poll, 300); renderAll(); return; }
      renderAll();
    } catch (e) {
      if (!data) {
        root.replaceChildren(h('div', { class: 'page-title' }, h('h1', {}, 'Node'), helpLink('node')),
          e.status === 404 ? notice('No node', 'This scanner isn’t watching an AllStarLink node.')
            : notice('Couldn’t load the node', e.message));
        return;
      }
    }
    timer = setTimeout(poll, document.visibilityState === 'visible' ? 2000 : 15000);
  }
  function renderAll() { renderNow(); renderStats(); renderHistory(); }
  // The clocks in the page tick between polls.
  const tick = setInterval(() => { if (data) { renderNow(); } }, 1000);
  const onVis = () => { if (document.visibilityState === 'visible' && timer) { clearTimeout(timer); poll(); } };
  document.addEventListener('visibilitychange', onVis);
  poll();
  return () => {
    stopped = true;
    if (timer) clearTimeout(timer);
    clearInterval(tick);
    document.removeEventListener('visibilitychange', onVis);
  };
}
