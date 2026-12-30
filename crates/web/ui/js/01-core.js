// Small helpers (h, api, formatting) and the shared state.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ---------- small helpers ----------
const $ = (sel, el = document) => el.querySelector(sel);

/** Build an element: h('td', {class: 'x', onclick: fn}, 'text', child). */
function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'class') el.className = v;
    // CSSOM, not the style attribute: the CSP blocks inline style attributes.
    else if (k === 'style') el.style.cssText = v;
    else if (k === 'dataset') Object.assign(el.dataset, v);
    else if (v === true) el.setAttribute(k, '');
    else el.setAttribute(k, v);
  }
  for (const kid of kids.flat()) {
    if (kid === null || kid === undefined || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
  return el;
}

/** A 16 px line icon from an SVG path. */
function lineIcon(d) {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', '0 0 16 16');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('class', 'dl-icon');
  const path = document.createElementNS(ns, 'path');
  path.setAttribute('d', d);
  svg.append(path);
  return svg;
}
/** An arrow down to a line. */
const downloadIcon = () => lineIcon('M8 2v8M4.5 6.5 8 10l3.5-3.5M3 13.5h10');
const pencilIcon = () => lineIcon('M3 13l.7-3L11 2.7l2.3 2.3L6 12.3zM9.5 4.2l2.3 2.3');
/** A link that downloads a file, drawn as a button with the icon. */
function downloadLink(href, label, title, onclick) {
  return h('a', { href, download: '', class: 'dl-btn', title, onclick: (e) => { e.stopPropagation(); if (onclick) onclick(e); } }, downloadIcon(), label);
}

// replaceChildren() turns null into the text "null"; skip empty children
// the way h() does.
const fill = (el, ...kids) => el.replaceChildren(...kids.flat().filter((k) => k !== null && k !== undefined && k !== false));

const MHZ = (hz, digits = 4) => (hz / 1e6).toFixed(digits);
const fmtSecs = (s) => {
  if (s === null || s === undefined) return '';
  if (s < 60) return `${s.toFixed(s < 10 ? 1 : 0)} s`;
  const m = Math.floor(s / 60);
  return `${m}:${String(Math.floor(s % 60)).padStart(2, '0')}`;
};
const fmtUptime = (s) => {
  const d = Math.floor(s / 86400), hh = Math.floor((s % 86400) / 3600), mm = Math.floor((s % 3600) / 60);
  if (d) return `${d}d ${hh}h`;
  if (hh) return `${hh}h ${mm}m`;
  return `${mm}m ${Math.floor(s % 60)}s`;
};
const fmtCount = (n) => new Intl.NumberFormat().format(n);
const fmtBytes = (n) => {
  if (n === null || n === undefined) return '–';
  const units = ['B', 'kB', 'MB', 'GB', 'TB'];
  let i = 0;
  while (n >= 1000 && i < units.length - 1) { n /= 1000; i++; }
  return `${n >= 100 || i === 0 ? Math.round(n) : n.toFixed(1)} ${units[i]}`;
};
const fmtDb = (v) => (v === null ? '–' : `${Math.round(v) || 0} dB`);
const timeFmt = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit', second: '2-digit' });
const hmFmt = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit' });
const dayFmt = new Intl.DateTimeFormat(undefined, { weekday: 'short', year: 'numeric', month: 'short', day: 'numeric' });
const dateTimeFmt = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });
const nsDate = (ns) => new Date(ns / 1e6);
function dayLabel(d) {
  const today = new Date();
  const y = new Date(today); y.setDate(today.getDate() - 1);
  if (d.toDateString() === today.toDateString()) return 'Today';
  if (d.toDateString() === y.toDateString()) return 'Yesterday';
  return dayFmt.format(d);
}

class ApiError extends Error {
  constructor(status, message) { super(message); this.status = status; }
}

// ---------- state ----------
const state = {
  session: null,       // /api/v1/auth/session
  channels: [],        // /api/v1/channels
  status: null,        // latest status from the live socket
  view: null,
};

// The site these pages are about: '' for this scanner, else the name of one
// used through it, whose pages are at /site/<name>/.
const SITE = (() => { const m = location.pathname.match(/^\/site\/([a-z0-9-]+)\//); return m ? m[1] : ''; })();
const API = SITE ? `/api/v1/sites/${SITE}` : '/api/v1';
// Accounts are the same everywhere, and kept here.
const apiBase = (path, hub) => (hub || /^\/(auth|admin)\//.test(path) ? '/api/v1' : API);
/** A storage key for things that are one site's own. */
const siteKey = (key) => (SITE ? `${key}@${SITE}` : key);

/** Ask the API. `hub`: this scanner's, whichever site the page is about. */
async function api(path, opts = {}) {
  const headers = { Accept: 'application/json' };
  const init = { method: opts.method || 'GET', headers, credentials: 'same-origin' };
  if (opts.body !== undefined) {
    headers['Content-Type'] = 'application/json';
    init.body = JSON.stringify(opts.body);
  }
  if (opts.text !== undefined) {
    headers['Content-Type'] = 'text/plain; charset=utf-8';
    init.body = opts.text;
  }
  if (init.method !== 'GET' && state.session && state.session.csrf_token) {
    headers['X-CSRF-Token'] = state.session.csrf_token;
  }
  const r = await fetch(`${apiBase(path, opts.hub)}${path}`, init);
  if (r.status === 204) return null;
  let data = null;
  try { data = await r.json(); } catch (_) { /* empty body */ }
  if (!r.ok) throw new ApiError(r.status, (data && data.error) || `${r.status} ${r.statusText}`);
  return data;
}

const signedIn = () => !!(state.session && state.session.username);
/** Whether this user has a permission (crates/web/src/perm.rs lists them).
 * The server checks each request too; this only decides what to show. */
const can = (perm) => !!state.session && state.session.permissions.includes(perm);
// Where this user stands against the scanner's monthly data budget (the
// server says "ok" to those it doesn't hold for).
const budgetSpent = () => state.budget === 'spent';
const canPlay = () => can('recordings.play') && !budgetSpent();
const canListen = () => can('live.listen') && !budgetSpent();

// The tabs, and the permissions of which any one shows each.
const ADMIN_PERMS = ['admin.users', 'admin.storage', 'admin.traffic', 'admin.audit', 'admin.tokens', 'admin.sites'];
const TABS = {
  live: ['live.view'],
  recordings: ['recordings.view'],
  nets: ['nets.view'],
  data: ['data.view', 'packets.view', 'winlink.view', 'ft8.view'],
  node: ['node.view'],
  channels: ['channels.view'],
  admin: ADMIN_PERMS,
};
const canOpen = (name) => !TABS[name] || TABS[name].some(can);
/** The page to start on: the first tab this user has. */
const homeView = () => Object.keys(TABS).find((n) => canOpen(n) && (n !== 'node' || state.hasNode)) || 'account';
function renderTabs() {
  document.querySelectorAll('.tabs [data-view]').forEach((a) => {
    const name = a.dataset.view;
    a.hidden = !canOpen(name) || (name === 'node' && !state.hasNode);
  });
}
const budgetBanner = h('div', { class: 'budget-banner', role: 'status', hidden: true });
function setBudget(level) {
  const was = state.budget;
  state.budget = level || 'ok';
  const resets = state.session && state.session.budget_resets_ns;
  const back = resets ? ` on ${dateTimeFmt.format(nsDate(resets))}` : ' next month';
  budgetBanner.hidden = state.budget === 'ok';
  budgetBanner.textContent = state.budget === 'spent'
    ? `This scanner has used its shared data allowance for this month. Live audio, recordings and the spectrum are back${back}.`
    : 'This scanner is close to its shared monthly data allowance, so the spectrum updates once a second.';
  if (was !== undefined && was !== state.budget && state.view) route();
}

async function loadSession() {
  try { state.session = await api('/auth/session'); } catch (_) { state.session = null; }
  setBudget(state.session && state.session.budget);
  renderWho();
  renderTabs();
}

async function loadChannels() {
  try { state.channels = await api('/channels'); } catch (_) { state.channels = []; }
}

/** Lock out / prioritise a frequency, then refresh the channel list. */
async function editChannel(freqHz, body) {
  await api(`/channels/${Math.round(freqHz)}`, { method: 'PATCH', body });
  await loadChannels();
}
async function resetChannel(freqHz) {
  await api(`/channels/${Math.round(freqHz)}/override`, { method: 'DELETE' });
  await loadChannels();
}

/** A button that asks once more before doing something. */
function confirmButton(label, really, action, cls = '') {
  const b = h('button', { type: 'button', class: cls });
  b.textContent = label;
  b.addEventListener('click', async (e) => {
    e.stopPropagation();
    if (b.dataset.confirm !== '1') {
      b.dataset.confirm = '1'; b.textContent = really;
      setTimeout(() => { if (b.isConnected) { b.dataset.confirm = ''; b.textContent = label; } }, 4000);
      return;
    }
    b.disabled = true;
    try { await action(); } catch (ex) { b.disabled = false; b.textContent = ex.message; }
  });
  return b;
}

/** The named channel a frequency belongs to, if any (within half a bandwidth). */
function channelAt(hz) {
  let best = null, bestD = Infinity;
  for (const c of state.channels) {
    const d = Math.abs(c.freq_hz - hz);
    if (d <= Math.max(c.bandwidth_hz / 2, 3000) && d < bestD) { best = c; bestD = d; }
  }
  return best;
}
const kindLabel = {
  channel: 'Channel', repeater_output: 'Repeater output', repeater_input: 'Repeater input', grid: 'Grid', lockout: 'Lockout',
};
/** What to call a channel without a name. */
const unnamed = (c) => (c && c.kind.startsWith('repeater') ? 'Repeater' : 'Not identified');
function channelName(hz) {
  const c = channelAt(hz);
  if (!c) return '';
  if (c.name) return c.kind === 'repeater_input' ? `${c.name} (input)` : c.name;
  return '';
}

/** What goes by a tone that no repeater listed on its frequency has. */
const UNRECOGNIZED = 'Unrecognized repeater';
const atRepeater = (hz) => {
  const c = channelAt(hz);
  return !!c && !!c.name && c.kind.startsWith('repeater') && Math.abs(c.freq_hz - hz) < 1;
};
/** Whose transmission a recording is. The scanner names it by its tone. */
const recordingName = (r) => r.channel || (r.tone && atRepeater(r.freq_hz) ? UNRECOGNIZED : channelName(r.freq_hz));
/** Who is on the air: null on a listed repeater's frequency is a tone it doesn't have. The node (no SNR) has no name. */
const activeName = (a) => a.name || (a.snr_db !== null && atRepeater(a.freq_hz) ? UNRECOGNIZED : null);

/** Whose channel a recording is on, linking to the page about it. */
function channelLink(r) {
  const name = recordingName(r);
  if (!can('channels.view')) return h('span', { class: name ? 'ch-name' : 'ch-name muted' }, name || kindLabel[r.origin] || r.origin);
  return h('a', { class: `ch-name ch-link${name ? '' : ' muted'}`, href: channelHref(r.freq_hz), title: name ? 'About this channel' : 'What is this? Comments, and naming it', onclick: (e) => e.stopPropagation() }, name || unnamed(channelAt(r.freq_hz)));
}

function renderWho() {
  renderHelpDot();   // logged in, What's new seen is the account's
  const who = $('#who');
  if (signedIn()) {
    who.textContent = state.session.username;
    who.title = 'Your account';
  } else {
    who.textContent = 'Log in';
    who.title = '';
  }
}

