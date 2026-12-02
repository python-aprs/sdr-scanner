// Views: routing, per-tab page state, notices.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ---------- views ----------
let cleanup = null;
const view = () => $('#view');

// Each list page's filters and selection (its URL query), kept for this
// tab so going back to the page from another one finds it as it was left.
const TAB_KEY = 'scanner.tabs';
const KEPT = ['recordings', 'packets'];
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

function route() {
  const hash = location.hash.replace(/^#\/?/, '') || 'live';
  const [name, query] = hash.split('?');
  // A bare page link (a tab) comes back to that page's last filters.
  if (KEPT.includes(name) && query === undefined && tabState[name]) {
    location.replace(`#/${name}?${tabState[name]}`);
    return;
  }
  if (KEPT.includes(name)) keepQuery(name, query || '');
  const params = new URLSearchParams(query || '');
  const views = { live: viewLive, recordings: viewRecordings, packets: viewPackets, ft8: viewFt8, channels: viewChannels, admin: viewAdmin };
  const fn = views[name] || viewLive;
  state.view = views[name] ? name : 'live';
  document.querySelectorAll('.tabs a').forEach((a) => {
    if (a.dataset.view === state.view) a.setAttribute('aria-current', 'page');
    else a.removeAttribute('aria-current');
  });
  if (cleanup) { cleanup(); cleanup = null; }
  view().replaceChildren();
  cleanup = fn(view(), params) || null;
  live.sendConfig();
}

function notice(title, text, action) {
  return h('div', { class: 'notice' }, h('strong', {}, title), h('p', {}, text), action || null);
}

