// Start-up.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ---------- start ----------
window.addEventListener('hashchange', route);
view().before(budgetBanner);
renderHelpDot();
(async () => {
  await loadSession();
  await loadChannels();
  await loadNodeTab();
  await loadSites();
  live.connect();
  // Pick up this tab's listening from before a reload.
  if (listen.wants() && canListen() && listen.supported) listen.apply();
  route();
})();

