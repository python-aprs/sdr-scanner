// The Admin page.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ----- Admin -----
function viewAdmin(root) {
  root.append(h('div', { class: 'page-title' }, h('h1', {}, isAdmin() ? 'Admin' : 'Log in')));
  if (!isAdmin()) {
    if (state.session && !state.session.accounts_configured) {
      root.append(notice('No accounts on this scanner', 'Logins aren’t set up here.'));
      return null;
    }
    const user = h('input', { type: 'text', autocomplete: 'username', required: true, autofocus: true });
    const pw = h('input', { type: 'password', autocomplete: 'current-password', required: true });
    const err = h('div', { class: 'error', role: 'alert' });
    const btn = h('button', { type: 'submit', class: 'primary' }, 'Log in');
    const form = h('form', { class: 'form', onsubmit: async (e) => {
      e.preventDefault(); err.textContent = ''; btn.disabled = true;
      try {
        state.session = await api('/auth/login', { method: 'POST', body: { username: user.value.trim(), password: pw.value } });
        await afterLoginChange();
        location.hash = '#/live';
      } catch (ex) {
        err.textContent = ex.status === 401 ? 'Wrong username or password.' : ex.message;
        pw.value = ''; pw.focus();
      } finally { btn.disabled = false; }
    } },
    h('label', {}, 'Username', user), h('label', {}, 'Password', pw), err, h('div', { class: 'row' }, btn),
    h('p', { class: 'muted' }, 'Accounts are created on the scanner with ', h('code', {}, 'scanner admin create <name>'), '.'));
    root.append(h('section', { class: 'panel', style: 'max-width:440px' }, h('div', { class: 'panel-body' }, form)));
    return null;
  }

  const s = state.session;
  const logout = h('button', { type: 'button', onclick: async () => {
    try { await api('/auth/logout', { method: 'POST' }); } catch (_) { /* already gone */ }
    state.session = null; await afterLoginChange(); location.hash = '#/live';
  } }, 'Log out');
  const p = pub();
  const yes = (b) => (b ? h('span', { class: 'ok' }, 'Yes') : h('span', { class: 'muted' }, 'No'));
  const account = h('section', { class: 'panel' },
    h('div', { class: 'panel-head' }, h('h2', {}, 'Account'), h('span', { class: 'spacer' }), logout),
    h('div', { class: 'panel-body' },
      h('dl', { class: 'kv' },
        h('dt', {}, 'Signed in as'), h('dd', {}, s.username),
        h('dt', {}, 'Session ends'), h('dd', {}, s.expires_ns ? dateTimeFmt.format(nsDate(s.expires_ns)) : '–'))));

  const visitors = h('section', { class: 'panel' },
    h('div', { class: 'panel-head' }, h('h2', {}, 'What visitors can see')),
    h('div', { class: 'panel-body' },
      h('dl', { class: 'kv' },
        h('dt', {}, 'Live spectrum and status'), h('dd', {}, yes(p.live)),
        h('dt', {}, 'Recordings list'), h('dd', {}, yes(p.recordings)),
        h('dt', {}, 'Recording audio'), h('dd', {}, yes(p.audio))),
      h('p', { class: 'muted' }, 'Set when starting the scanner with ', h('code', {}, '--public-recordings'), ', ', h('code', {}, '--public-audio'), ' and ', h('code', {}, '--private-live'), '.')));

  // Storage: what the recordings use and what retention has deleted.
  const storageBody = h('div', { class: 'panel-body' }, h('p', { class: 'muted' }, 'Loading…'));
  const storage = h('section', { class: 'panel' },
    h('div', { class: 'panel-head' }, h('h2', {}, 'Storage')), storageBody);
  api('/storage').then((st) => {
    const r = st.retention;
    const rows = [];
    if (r && r.budget_bytes) {
      rows.push(h('dt', {}, 'Recordings'), h('dd', {},
        `${fmtBytes(r.used_bytes)} of ${fmtBytes(r.budget_bytes)}`,
        h('meter', { class: 'disk', min: 0, max: r.budget_bytes, high: 0.95 * r.budget_bytes, low: 0.85 * r.budget_bytes, optimum: 0, value: r.used_bytes })));
    } else {
      rows.push(h('dt', {}, 'Recordings'), h('dd', {}, `${fmtBytes(st.used_bytes)}${r ? ', no budget' : ''}`));
    }
    if (r && r.free_bytes !== null) {
      rows.push(h('dt', {}, 'Free on disk'), h('dd', {}, fmtBytes(r.free_bytes),
        r.min_free_bytes ? h('span', { class: 'muted' }, ` (keeps ${fmtBytes(r.min_free_bytes)})`) : null));
    }
    if (st.oldest_ns) {
      const t = nsDate(st.oldest_ns);
      rows.push(h('dt', {}, 'Oldest recording'), h('dd', {}, `${dayLabel(t)} ${timeFmt.format(t)}`));
    }
    if (r) rows.push(h('dt', {}, 'Deleted to make room'), h('dd', {}, r.expired ? `${fmtCount(r.expired)} (${fmtBytes(r.expired_bytes)}) since the scanner started` : 'None since the scanner started'));
    storageBody.replaceChildren(h('dl', { class: 'kv' }, rows),
      h('p', { class: 'muted' }, r
        ? ['Past 95 % of the budget the oldest recordings are deleted until under 85 %. Set with ', h('code', {}, '--disk-budget-gb'), ' and ', h('code', {}, '--min-free-gb'), '.']
        : 'Retention is off: nothing is deleted.'));
  }).catch((ex) => storageBody.replaceChildren(h('p', { class: 'error' }, ex.message)));

  // Data sent: what the uplink has carried this month, by role.
  const dataBody = h('div', { class: 'panel-body' }, h('p', { class: 'muted' }, 'Loading…'));
  const data = h('section', { class: 'panel' },
    h('div', { class: 'panel-head' }, h('h2', {}, 'Data sent')), dataBody);
  api('/egress').then((eg) => {
    const c = eg.current;
    if (!c) { dataBody.replaceChildren(h('p', { class: 'muted' }, 'Not counted on this scanner.')); return; }
    const levels = { ok: null, low: h('span', { class: 'badge' }, 'Slowed'), spent: h('span', { class: 'badge warn' }, 'Used up') };
    const rows = [
      h('dt', {}, 'Visitors'), h('dd', {},
        c.budget_bytes ? `${fmtBytes(c.anonymous_bytes)} of ${fmtBytes(c.budget_bytes)} ` : `${fmtBytes(c.anonymous_bytes)}, no limit`,
        levels[c.level],
        c.budget_bytes ? h('meter', { class: 'disk', min: 0, max: c.budget_bytes, low: 0.8 * c.budget_bytes, high: 0.999 * c.budget_bytes, optimum: 0, value: Math.min(c.anonymous_bytes, c.budget_bytes) }) : null),
      h('dt', {}, 'Admins'), h('dd', {}, fmtBytes(c.admin_bytes)),
    ];
    if (c.budget_bytes) rows.push(h('dt', {}, 'Allowance resets'), h('dd', {}, dateTimeFmt.format(nsDate(c.resets_ns))));
    const months = new Map();
    for (const e of eg.history) {
      if (e.month === c.month) continue;
      const m = months.get(e.month) || { anonymous: 0, admin: 0 };
      m[e.role] = e.bytes; months.set(e.month, m);
    }
    const past = months.size ? h('table', { class: 'table compact' },
      h('thead', {}, h('tr', {}, h('th', {}, 'Month'), h('th', { class: 'num' }, 'Visitors'), h('th', { class: 'num' }, 'Admins'))),
      h('tbody', {}, [...months].map(([m, v]) => h('tr', {}, h('td', { class: 'mono' }, m), h('td', { class: 'num mono' }, fmtBytes(v.anonymous)), h('td', { class: 'num mono' }, fmtBytes(v.admin)))))) : null;
    dataBody.replaceChildren(...[h('dl', { class: 'kv' }, rows), past].filter(Boolean),
      h('p', { class: 'muted' }, 'This month is ', h('span', { class: 'mono' }, c.month), ' (UTC). Past 80 % of the visitor allowance their spectrum slows; once it is used up their audio and spectrum stop. Set with ', h('code', {}, '--anon-egress-gb'), '.'));
  }).catch((ex) => dataBody.replaceChildren(h('p', { class: 'error' }, ex.message)));

  // Password.
  const cur = h('input', { type: 'password', autocomplete: 'current-password', required: true });
  const nw = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 10 });
  const nw2 = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 10 });
  const pwMsg = h('div', { role: 'status' });
  const pwForm = h('form', { class: 'form', onsubmit: async (e) => {
    e.preventDefault(); pwMsg.className = ''; pwMsg.textContent = '';
    if (nw.value !== nw2.value) { pwMsg.className = 'error'; pwMsg.textContent = 'The new passwords don’t match.'; return; }
    try {
      const r = await api('/auth/password', { method: 'POST', body: { current: cur.value, new: nw.value } });
      state.session.csrf_token = r.csrf_token;
      cur.value = nw.value = nw2.value = '';
      pwMsg.className = 'ok'; pwMsg.textContent = 'Password changed. Other browsers have been logged out.';
    } catch (ex) {
      pwMsg.className = 'error'; pwMsg.textContent = ex.status === 401 ? 'The current password is wrong.' : ex.message;
    }
  } },
  h('label', {}, 'Current password', cur), h('label', {}, 'New password (10+ characters)', nw), h('label', {}, 'New password again', nw2),
  pwMsg, h('div', { class: 'row' }, h('button', { type: 'submit' }, 'Change password')));
  const password = h('section', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Password')), h('div', { class: 'panel-body' }, pwForm));

  // Tokens.
  const tokBody = h('tbody');
  const tokName = h('input', { type: 'text', placeholder: 'e.g. backup script', required: true, maxlength: 64 });
  const tokDays = h('input', { type: 'number', min: '1', max: '3650', placeholder: 'never', style: 'width:96px' });
  const tokMsg = h('div');
  const tokForm = h('form', { class: 'filters', onsubmit: async (e) => {
    e.preventDefault(); tokMsg.replaceChildren();
    try {
      const body = { name: tokName.value.trim() };
      if (tokDays.value) body.expires_days = Number(tokDays.value);
      const r = await api('/auth/tokens', { method: 'POST', body });
      const code = h('code', {}, r.token);
      const copy = h('button', { type: 'button', onclick: async () => {
        try { await navigator.clipboard.writeText(r.token); copy.textContent = 'Copied'; } catch (_) { copy.textContent = 'Select and copy'; }
      } }, 'Copy');
      tokMsg.replaceChildren(h('div', { class: 'secret' }, code, copy),
        h('p', { class: 'muted' }, `Token “${r.name}” created. It won’t be shown again; use it as `, h('code', {}, 'Authorization: Bearer scn_…'), '.'));
      tokName.value = ''; tokDays.value = '';
      loadTokens();
    } catch (ex) { tokMsg.replaceChildren(h('div', { class: 'error' }, ex.message)); }
  } },
  h('label', {}, 'Name', tokName), h('label', {}, 'Expires after (days)', tokDays), h('button', { type: 'submit', class: 'primary' }, 'Create token'));
  const tokens = h('section', { class: 'panel', style: 'grid-column: 1 / -1' },
    h('div', { class: 'panel-head' }, h('h2', {}, 'API tokens')),
    h('div', { class: 'panel-body' }, tokForm, tokMsg),
    h('div', { class: 'table-wrap' }, h('table', { class: 'stack' },
      h('thead', {}, h('tr', {}, ['Name', 'Created', 'Last used', 'Expires', '', ''].map((t) => h('th', {}, t)))), tokBody)));

  async function loadTokens() {
    try {
      const list = await api('/auth/tokens');
      const now = Date.now() * 1e6;
      tokBody.replaceChildren(...(list.length ? list.map((t) => {
        const expired = t.expires_ns && t.expires_ns <= now;
        const st = t.revoked ? h('span', { class: 'badge lock' }, 'Revoked') : expired ? h('span', { class: 'badge' }, 'Expired') : h('span', { class: 'badge live' }, 'Active');
        return h('tr', {},
          h('td', { class: 'grow' }, t.name),
          h('td', { 'data-label': 'Created' }, dateTimeFmt.format(nsDate(t.created_ns))),
          h('td', { 'data-label': 'Last used' }, t.last_used_ns ? dateTimeFmt.format(nsDate(t.last_used_ns)) : h('span', { class: 'muted' }, 'Never')),
          h('td', { 'data-label': 'Expires' }, t.expires_ns ? dateTimeFmt.format(nsDate(t.expires_ns)) : h('span', { class: 'muted' }, 'Never')),
          h('td', {}, st),
          h('td', {}, t.revoked ? null : h('button', { type: 'button', class: 'danger', onclick: async (e) => {
            const b = e.currentTarget;
            if (b.dataset.confirm !== '1') { b.dataset.confirm = '1'; b.textContent = 'Really revoke?'; return; }
            try { await api(`/auth/tokens/${t.id}`, { method: 'DELETE' }); loadTokens(); } catch (ex) { b.textContent = ex.message; }
          } }, 'Revoke')));
      }) : [h('tr', {}, h('td', { colspan: 6, class: 'empty' }, 'No tokens yet.'))]));
    } catch (ex) { tokBody.replaceChildren(h('tr', {}, h('td', { colspan: 6, class: 'error' }, ex.message))); }
  }
  loadTokens();

  root.append(h('div', { class: 'grid two-col' }, account, visitors, storage, data, password, tokens));
  return null;
}

async function afterLoginChange() {
  if (!state.session) await loadSession(); else renderWho();
  await loadChannels();
  // Reopen the socket so it runs as the new role.
  live.reconnect();
}

