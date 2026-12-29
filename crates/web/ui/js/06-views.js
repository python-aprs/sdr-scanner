// Views: routing, per-tab page state, notices.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ---------- views ----------
let cleanup = null;
const view = () => $('#view');

// Each list page's filters and selection (its URL query), kept for this
// tab so going back to the page from another one finds it as it was left.
const TAB_KEY = siteKey('scanner.tabs');
const KEPT = ['recordings', 'data'];
const tabState = (() => { try { return JSON.parse(sessionStorage.getItem(TAB_KEY) || '{}') || {}; } catch (_) { return {}; } })();
function keepQuery(name, query) {
  const q = new URLSearchParams(query);
  q.delete('play');   // a link's autoplay happens once
  tabState[name] = q.toString();
  try { sessionStorage.setItem(TAB_KEY, JSON.stringify(tabState)); } catch (_) { /* storage blocked */ }
}
/** Change a page's URL query without reloading the page, and keep it. */
function setQuery(name, params) {
  const qs = params.toString();
  history.replaceState(null, '', `#/${name}${qs ? '?' + qs : ''}`);
  keepQuery(name, qs);
}
/** Clear a page's filters: forget what was kept and load it bare. */
function clearQuery(name) {
  keepQuery(name, '');
  location.hash = `#/${name}`;
}

/** Scroll a list row fully into view: below the sticky header and above
 * the player bar (which can cover the bottom of the window), only as far
 * as it takes, or to the middle with `center`. */
function revealRow(el, center = false) {
  if (!el || !el.isConnected) return;
  const head = $('.top'), bar = $('#player');
  const top = (head ? head.getBoundingClientRect().bottom : 0) + 8;
  const bottom = (bar && !bar.hidden ? bar.getBoundingClientRect().top : window.innerHeight) - 8;
  const r = el.getBoundingClientRect();
  let dy = 0;
  if (center || r.height > bottom - top) dy = (r.top + r.bottom) / 2 - (top + bottom) / 2;
  else if (r.top < top) dy = r.top - top;
  else if (r.bottom > bottom) dy = r.bottom - bottom;
  if (Math.abs(dy) > 1) window.scrollBy({ top: dy, behavior: 'smooth' });
}
/** Run `change` (rows added above `el`) without moving what's on the
 * screen: `el` stays where it was. */
function keepInPlace(el, change) {
  const before = el ? el.getBoundingClientRect().top : 0;
  change();
  if (el && el.isConnected) {
    const dy = el.getBoundingClientRect().top - before;
    if (dy) window.scrollBy({ top: dy, behavior: 'instant' });
  }
}
/** How many rows a list loads around a call or packet it doesn't have,
 * on each side. */
const AROUND = 1000;

function route() {
  const hash = location.hash.replace(/^#\/?/, '') || homeView();
  const [name, query] = hash.split('?');
  // The pages the Data tab took in, in old links.
  if (name === 'packets' || name === 'ft8') {
    const p = new URLSearchParams(query || '');
    if (name === 'ft8') p.set('view', 'ft8');
    else if (p.get('view') !== 'winlink') p.set('view', 'raw');
    location.replace(`#/data?${p}`);
    return;
  }
  // A bare page link (a tab) comes back to that page's last filters.
  if (KEPT.includes(name) && query === undefined && tabState[name]) {
    location.replace(`#/${name}?${tabState[name]}`);
    return;
  }
  if (KEPT.includes(name)) keepQuery(name, query || '');
  const params = new URLSearchParams(query || '');
  const views = { live: viewLive, sites: viewSites, recordings: viewRecordings, nets: viewNets, data: viewData, node: viewNode, channels: viewChannels, admin: viewAdmin, account: viewAccount, help: viewHelp, news: viewNews };
  state.view = views[name] ? name : homeView();
  // Someone without a session who opens Admin wants to log in.
  if (state.view === 'admin' && !canOpen('admin') && !signedIn()) state.view = 'account';
  const fn = canOpen(state.view) ? views[state.view] : viewPrivate;
  document.querySelectorAll('.top [data-view]').forEach((a) => {
    if (a.dataset.view === state.view) a.setAttribute('aria-current', 'page');
    else a.removeAttribute('aria-current');
  });
  if (cleanup) { cleanup(); cleanup = null; }
  view().replaceChildren();
  cleanup = fn(view(), params) || null;
  live.sendConfig();
  if (state.sites) $('#site-pick').value = state.view === 'sites' ? '*' : SITE;
}

/** In place of a page this user may not see. */
function viewPrivate(root) {
  const tab = document.querySelector(`.tabs [data-view="${state.view}"]`);
  root.append(h('div', { class: 'page-title' }, h('h1', {}, tab ? tab.textContent : 'Private')), privateNotice());
  return null;
}
function privateNotice() {
  return signedIn()
    ? notice('Not open to your account', 'Ask whoever runs this scanner if you need it.')
    : notice('Not open to visitors', 'The operator has kept this private.', h('a', { href: '#/account' }, state.session && state.session.sign_ups !== 'closed' ? 'Log in or sign up' : 'Log in'));
}

function notice(title, text, action) {
  return h('div', { class: 'notice' }, h('strong', {}, title), h('p', {}, text), action || null);
}

