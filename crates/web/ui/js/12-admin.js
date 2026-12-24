// The Admin page: storage and data use, users, groups, sign-ups, the log.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ----- Admin -----
function viewAdmin(root, params) {
  const pages = [
    ['overview', 'Overview', ['admin.storage', 'admin.traffic'], adminOverview],
    ['users', 'Users', ['admin.users'], adminUsers],
    ['groups', 'Groups', ['admin.users'], adminGroups],
    ['signups', 'Sign-ups and file', ['admin.users'], adminSignUps],
    ['sites', 'Sites', ['admin.sites'], adminSites],
    ['tokens', 'API tokens', ['admin.tokens'], (el) => el.append(tokensPanel(true))],
    ['log', 'Activity', ['admin.audit'], adminLog],
  ].filter(([, , perms]) => perms.some(can));
  const page = pages.find(([k]) => k === params.get('view')) || pages[0];
  const chips = (list) => h('div', { class: 'chips' }, list.map((p) =>
    h('a', { class: 'chip', href: `#/admin?view=${p[0]}`, 'aria-pressed': String(p === page) }, p[1])));
  // Only the overview is about the site picked at the top. The rest is kept
  // at the hub, for all of them.
  const oneSite = (p) => p[0] === 'overview';
  const nav = h('div', { class: 'admin-nav' });
  if (state.sites.length < 2) {
    nav.append(chips(pages));
  } else {
    const group = (name, list) => (list.length
      ? h('div', { class: 'admin-group', role: 'group', 'aria-label': name }, h('span', { class: 'admin-scope' }, name), chips(list)) : null);
    fill(nav, group(siteLabel(SITE), pages.filter(oneSite)), group('All sites', pages.filter((p) => !oneSite(p))));
  }
  const el = h('div', { class: 'admin' });
  root.append(h('div', { class: 'page-title' }, h('h1', {}, 'Admin'), helpLink('admin')), nav, el);
  page[3](el);
  return null;
}

function adminOverview(el) {
  el.append(h('div', { class: 'grid two-col' }, [can('admin.storage') ? storagePanel() : null, can('admin.traffic') ? dataPanel() : null]));
}

/** What the recordings use and what retention has deleted. */
function storagePanel() {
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
  return storage;
}

/** What the uplink has carried this month, and before. */
function dataPanel() {
  const dataBody = h('div', { class: 'panel-body' }, h('p', { class: 'muted' }, 'Loading…'));
  const data = h('section', { class: 'panel' },
    h('div', { class: 'panel-head' }, h('h2', {}, 'Data sent')), dataBody);
  api('/egress').then((eg) => {
    const c = eg.current;
    if (!c) { dataBody.replaceChildren(h('p', { class: 'muted' }, 'Not counted on this scanner.')); return; }
    const levels = { ok: null, low: h('span', { class: 'badge' }, 'Slowed'), spent: h('span', { class: 'badge warn' }, 'Used up') };
    const rows = [
      h('dt', {}, 'Shared allowance'), h('dd', {},
        c.budget_bytes ? `${fmtBytes(c.anonymous_bytes)} of ${fmtBytes(c.budget_bytes)} ` : `${fmtBytes(c.anonymous_bytes)}, no limit`,
        levels[c.level],
        c.budget_bytes ? h('meter', { class: 'disk', min: 0, max: c.budget_bytes, low: 0.8 * c.budget_bytes, high: 0.999 * c.budget_bytes, optimum: 0, value: Math.min(c.anonymous_bytes, c.budget_bytes) }) : null),
      h('dt', {}, 'Others'), h('dd', {}, fmtBytes(c.admin_bytes)),
    ];
    if (c.budget_bytes) rows.push(h('dt', {}, 'Allowance resets'), h('dd', {}, dateTimeFmt.format(nsDate(c.resets_ns))));
    const months = new Map();
    for (const e of eg.history) {
      if (e.month === c.month) continue;
      const m = months.get(e.month) || { anonymous: 0, admin: 0 };
      m[e.role] = e.bytes; months.set(e.month, m);
    }
    const past = months.size ? h('table', { class: 'table compact' },
      h('thead', {}, h('tr', {}, h('th', {}, 'Month'), h('th', { class: 'num' }, 'Shared allowance'), h('th', { class: 'num' }, 'Others'))),
      h('tbody', {}, [...months].map(([m, v]) => h('tr', {}, h('td', { class: 'mono' }, m), h('td', { class: 'num mono' }, fmtBytes(v.anonymous)), h('td', { class: 'num mono' }, fmtBytes(v.admin)))))) : null;
    dataBody.replaceChildren(...[h('dl', { class: 'kv' }, rows), past].filter(Boolean),
      h('p', { class: 'muted' }, 'This month is ', h('span', { class: 'mono' }, c.month), ' (UTC). Visitors share the allowance with accounts that don’t have “No data limit”. Past 80 % of it their spectrum slows; once it is used up their audio and spectrum stop. Set with ', h('code', {}, '--anon-egress-gb'), '.'));
  }).catch((ex) => dataBody.replaceChildren(h('p', { class: 'error' }, ex.message)));
  return data;
}

// ----- users, groups and what they may do -----
const VISITORS = 'anonymous';
const ASSISTANT = 'assistant';
/** Nobody is put in these: one is everyone, the other the node's voice. */
const PEOPLE = (g) => g.name !== VISITORS && g.name !== ASSISTANT;
const groupLabel = (name) => ({ [VISITORS]: 'Visitors', [ASSISTANT]: 'Voice assistant' }[name] || name);

/** Checkboxes for permissions, by section. `on` are ticked; `fixed` maps
 * ones that come from elsewhere to where from: ticked and not changeable.
 * Keys this scanner doesn't know (another one's, from a shared access file)
 * are kept, under Other. `value()` is what is ticked here. */
function permPicker(catalog, on, fixed = new Map(), locked = false) {
  const known = new Set(catalog.map((p) => p.key));
  const extra = on.filter((k) => !known.has(k)).map((key) => ({ key, section: 'Other', label: key, detail: 'Not known to this scanner' }));
  const sections = new Map();
  const boxes = new Map();
  for (const p of [...catalog, ...extra]) {
    const from = fixed.get(p.key);
    // Nobody can hand out, or take away, what they don't have themselves.
    const beyond = !can(p.key) && known.has(p.key);
    const box = h('input', { type: 'checkbox', checked: on.includes(p.key) || !!from, disabled: locked || !!from || beyond });
    if (!from) boxes.set(p.key, box);
    if (!sections.has(p.section)) sections.set(p.section, []);
    sections.get(p.section).push(h('label', { class: 'perm', title: from ? `From ${from}` : beyond ? 'You don’t have this yourself' : p.key },
      box, h('span', {}, h('span', { class: 'perm-name' }, p.label),
        from ? h('span', { class: 'badge' }, from) : null,
        p.detail ? h('span', { class: 'muted' }, p.detail) : null)));
  }
  return {
    el: h('div', { class: 'perms' }, [...sections].map(([name, rows]) => h('fieldset', {}, name ? h('legend', {}, name) : null, rows))),
    value: () => [...boxes].filter(([, b]) => b.checked).map(([k]) => k),
  };
}

/** Load users, groups and the permission list, then draw; `again()` in the
 * page redraws after a change. */
function withAccess(el, draw) {
  const again = async () => {
    try {
      const data = await api('/admin/access');
      if (el.isConnected) { el.replaceChildren(); draw(data, again); }
    } catch (ex) { el.replaceChildren(h('p', { class: 'error' }, ex.message)); }
  };
  again();
}

/** Tick boxes for the groups people can be in. */
function groupPicker(groups, on) {
  const boxes = groups.filter(PEOPLE).map((g) => [g.name, h('input', {
    type: 'checkbox', checked: on.includes(g.name),
    // As the server has it: only groups with no more than you have.
    disabled: !(g.permissions[0] === '*' ? state.session.role === 'admin' : g.permissions.every((p) => can(p) || state.session.role === 'admin')),
  }), g.description]);
  return {
    el: h('div', { class: 'group-picks' }, boxes.map(([name, b, title]) => h('label', { class: 'check', title }, b, name))),
    value: () => boxes.filter(([, b]) => b.checked).map(([name]) => name),
  };
}

function adminUsers(el) {
  let editing = null;   // id
  withAccess(el, (data, again) => {
    const waiting = data.users.filter((u) => u.status === 'pending');
    const rest = data.users.filter((u) => u.status !== 'pending');
    const when = (ns) => (ns ? dateTimeFmt.format(nsDate(ns)) : h('span', { class: 'muted' }, 'Never'));
    const patch = (u, body) => api(`/admin/users/${u.id}`, { method: 'PATCH', body });

    if (waiting.length) {
      el.append(h('section', { class: 'panel' },
        h('div', { class: 'panel-head' }, h('h2', {}, `Waiting for approval (${waiting.length})`)),
        h('div', { class: 'table-wrap' }, h('table', { class: 'stack' },
          h('thead', {}, h('tr', {}, ['Username', 'Callsign', 'Note', 'Asked', 'Would be in', ''].map((t) => h('th', {}, t)))),
          h('tbody', {}, waiting.map((u) => {
            const err = h('span', { class: 'error' });
            const approve = h('button', { type: 'button', class: 'mini primary', onclick: async () => {
              approve.disabled = true;
              try { await patch(u, { status: 'active' }); again(); } catch (ex) { approve.disabled = false; err.textContent = ex.message; }
            } }, 'Approve');
            return h('tr', {},
              h('td', {}, h('strong', {}, u.username)),
              h('td', {}, u.callsign ? h('a', { href: `https://www.qrz.com/db/${encodeURIComponent(u.callsign)}`, target: '_blank', rel: 'noopener noreferrer', title: 'Look up on QRZ' }, u.callsign) : ''),
              h('td', { class: 'grow' }, u.note),
              h('td', { 'data-label': 'Asked' }, when(u.created_ns)),
              h('td', { 'data-label': 'Would be in' }, u.groups.join(', ') || 'No group'),
              h('td', { class: 'actions' }, approve, ' ',
                confirmButton('Turn down', 'Delete the request?', async () => { await api(`/admin/users/${u.id}`, { method: 'DELETE' }); again(); }, 'mini danger'), err));
          }))))));
    }

    const search = h('input', { type: 'search', placeholder: 'Search name, callsign or group', 'aria-label': 'Search users' });
    const tbody = h('tbody');
    const render = () => {
      const q = search.value.trim().toLowerCase();
      const rows = rest.filter((u) => !q || [u.username, u.callsign, ...u.groups].some((t) => t.toLowerCase().includes(q)));
      fill(tbody, rows.length ? rows.flatMap((u) => {
        const open = editing === u.id;
        return [h('tr', { class: open ? 'selected' : null },
          h('td', { class: 'grow' }, h('strong', {}, u.username), u.callsign ? h('span', { class: 'muted' }, ` ${u.callsign}`) : null,
            u.username === state.session.username ? h('span', { class: 'muted' }, ' (you)') : null),
          h('td', { 'data-label': 'Groups' }, u.groups.join(', ') || h('span', { class: 'muted' }, 'None'),
            u.permissions.length ? h('span', { class: 'badge', title: u.permissions.join('\n') }, `+${u.permissions.length} own`) : null,
            u.codes ? h('span', { class: 'badge', title: 'Has one-time codes for node commands' }, 'Codes') : null),
          h('td', {}, u.status === 'active' ? h('span', { class: 'badge live' }, 'Active') : h('span', { class: 'badge lock' }, 'Disabled')),
          h('td', { 'data-label': 'Last login' }, when(u.last_login_ns)),
          h('td', { class: 'actions' }, h('button', { type: 'button', class: 'mini', 'aria-expanded': String(open), onclick: () => { editing = open ? null : u.id; render(); } }, open ? 'Close' : 'Edit'))),
        open ? h('tr', { class: 'edit-row' }, h('td', { colspan: 5, class: 'grow' }, userEditor(u, data, patch, () => { editing = null; again(); }))) : null].filter(Boolean);
      }) : [h('tr', {}, h('td', { colspan: 5, class: 'empty' }, 'Nobody matches.'))]);
    };
    search.oninput = render;
    render();
    el.append(h('section', { class: 'panel' },
      h('div', { class: 'panel-head' }, h('h2', {}, `Users (${rest.length})`), h('span', { class: 'spacer' }), search),
      h('div', { class: 'table-wrap' }, h('table', { class: 'stack users-table' },
        h('thead', {}, h('tr', {}, ['User', 'Groups', 'Status', 'Last login', ''].map((t) => h('th', {}, t)))), tbody))));

    const name = h('input', { type: 'text', required: true, maxlength: 64, autocomplete: 'off', autocapitalize: 'none' });
    const call = h('input', { type: 'text', maxlength: 16 });
    const pw = h('input', { type: 'password', required: true, minlength: 10, autocomplete: 'new-password' });
    const picks = groupPicker(data.groups, data.registration.groups);
    el.append(h('section', { class: 'panel' },
      h('div', { class: 'panel-head' }, h('h2', {}, 'Add someone')),
      h('div', { class: 'panel-body' }, accountForm('Add user', [
        h('label', {}, 'Username', name), h('label', {}, 'Callsign', call),
        h('label', {}, 'Password (10+ characters; they can change it)', pw), h('div', { class: 'muted' }, 'Groups', picks.el),
      ], async () => {
        await api('/admin/users', { method: 'POST', body: { username: name.value.trim(), password: pw.value, callsign: call.value, groups: picks.value() } });
        again();
      }))));
  });
}

function userEditor(u, data, patch, done) {
  const call = h('input', { type: 'text', maxlength: 16, value: u.callsign });
  const note = h('input', { type: 'text', maxlength: 300, value: u.note });
  const picks = groupPicker(data.groups, u.groups);
  const permBox = h('div');
  let own = u.permissions, picker = null;
  // What the ticked groups give is shown, and follows as they change.
  const drawPerms = () => {
    if (picker) own = picker.value();
    const fixed = new Map();
    for (const g of data.groups) {
      if (g.name !== VISITORS && !picks.value().includes(g.name)) continue;
      const keys = g.permissions[0] === '*' ? data.permissions.map((p) => p.key) : g.permissions;
      for (const k of keys) if (!fixed.has(k)) fixed.set(k, groupLabel(g.name));
    }
    const hidden = own.filter((k) => fixed.has(k));
    const p = permPicker(data.permissions, own, fixed);
    picker = { value: () => [...p.value(), ...hidden] };
    fill(permBox, p.el);
  };
  picks.el.addEventListener('change', drawPerms);
  drawPerms();
  const pw = h('input', { type: 'password', minlength: 10, required: true, autocomplete: 'new-password' });
  const err = h('span', { class: 'error' });
  const active = u.status === 'active';
  const act = (fn) => async () => { try { await fn(); done(); } catch (ex) { err.textContent = ex.message; } };
  return h('div', { class: 'user-edit' },
    accountForm('Save', [
      h('div', { class: 'row' }, h('label', {}, 'Callsign', call), h('label', {}, 'Note', note)),
      h('h3', {}, 'Groups'), picks.el,
      h('h3', {}, 'Permissions'),
      h('p', { class: 'muted' }, 'Ones from a group are marked and change with it. Tick more to give them to this user alone.'),
      permBox,
    ], async () => {
      await patch(u, { callsign: call.value, note: note.value, groups: picks.value(), permissions: picker.value() });
      done();
    }),
    h('div', { class: 'user-more' },
      accountForm('Set password', [h('label', {}, 'New password, which logs them out', pw)], async () => {
        await api(`/admin/users/${u.id}/password`, { method: 'PUT', body: { password: pw.value } });
        pw.value = '';
        return 'Password set. Tell them what it is; they can change it.';
      }, { primary: false }),
      h('div', { class: 'row' },
        active ? confirmButton('Disable account', 'Log out and disable?', act(() => patch(u, { status: 'disabled' })), 'danger')
          : h('button', { type: 'button', onclick: act(() => patch(u, { status: 'active' })) }, 'Enable account'),
        u.codes ? confirmButton('Turn off codes', 'Stop their codes?', act(() => api(`/admin/users/${u.id}/codes`, { method: 'DELETE' })), 'danger') : null,
        confirmButton('Delete account', 'Delete for good?', act(() => api(`/admin/users/${u.id}`, { method: 'DELETE' })), 'danger'), err)));
}

function adminGroups(el) {
  let open = VISITORS;
  withAccess(el, (data, again) => {
    el.append(h('p', { class: 'muted' }, 'Everyone has what visitors have. An account adds what its groups have, and its own permissions.'));
    // Visitors first: that one is what the public sees.
    const order = [...data.groups].sort((a, b) => (b.name === VISITORS) - (a.name === VISITORS));
    for (const g of order) {
      const all = g.permissions[0] === '*';
      const summary = h('summary', {}, h('strong', {}, groupLabel(g.name)),
        h('span', { class: 'muted' }, all ? 'Everything' : `${g.permissions.length} permission${g.permissions.length === 1 ? '' : 's'}`,
          g.name === VISITORS ? ' · anyone who isn’t signed in' : g.name === ASSISTANT ? ' · it tells this to anyone on the air' : ` · ${fmtCount(g.members)} member${g.members === 1 ? '' : 's'}`));
      const body = h('div', { class: 'panel-body' });
      const box = h('details', { class: 'panel group', open: g.name === open, ontoggle: () => { if (box.open) open = g.name; } }, summary, body);
      el.append(box);
      if (all) {
        body.append(h('p', { class: 'muted' }, 'Admins can do everything, including anything added later. Put people in or take them out on Users; one active admin always stays.'));
        continue;
      }
      const desc = h('input', { type: 'text', maxlength: 200, value: g.description });
      const picker = permPicker(data.permissions, g.permissions);
      body.append(accountForm('Save', [h('label', {}, 'Description', desc), picker.el], async () => {
        await api(`/admin/groups/${g.name}`, { method: 'PATCH', body: { description: desc.value, permissions: picker.value() } });
        // Its own tabs may have changed too.
        await loadSession();
        again();
      }));
      if (PEOPLE(g)) {
        body.append(h('div', { class: 'row group-del' }, confirmButton('Delete group', g.members ? `Take it from ${g.members}?` : 'Delete?', async () => {
          await api(`/admin/groups/${g.name}`, { method: 'DELETE' });
          again();
        }, 'danger')));
      }
    }
    const name = h('input', { type: 'text', required: true, maxlength: 40, pattern: '[a-z0-9_\\-]+', title: 'Lowercase letters, digits, dashes and underscores', autocapitalize: 'none' });
    const desc = h('input', { type: 'text', maxlength: 200 });
    el.append(h('section', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'New group')),
      h('div', { class: 'panel-body' }, accountForm('Create group', [h('label', {}, 'Name', name), h('label', {}, 'Description', desc)], async () => {
        await api('/admin/groups', { method: 'POST', body: { name: name.value, description: desc.value } });
        open = name.value;
        again();
      }))));
  });
}

function adminSignUps(el) {
  let loaded = null;   // what loading a file just did, to show after the redraw
  withAccess(el, (data, again) => {
    const r = data.registration;
    const mode = h('select', {}, [['closed', 'Closed: only an admin adds accounts'], ['approval', 'Ask: someone approves each one'], ['open', 'Open: works at once']]
      .map(([v, t]) => h('option', { value: v, selected: r.mode === v }, t)));
    const picks = groupPicker(data.groups.filter((g) => g.name !== 'admins'), r.groups);
    const perDay = h('input', { type: 'number', min: 0, max: 10000, required: true, value: r.per_day });
    const waiting = h('input', { type: 'number', min: 0, max: 10000, required: true, value: r.max_pending });
    const signUps = h('section', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Sign-ups')),
      h('div', { class: 'panel-body' }, accountForm('Save', [
        h('label', {}, 'Who can make an account', mode),
        h('div', { class: 'muted' }, 'New accounts start in', picks.el),
        h('label', {}, 'Most sign-ups in a day, from everyone', perDay),
        h('label', {}, 'Most waiting for approval', waiting),
        h('p', { class: 'muted' }, 'One network can make 3 accounts a day. A request nobody answers is dropped after 30 days.'),
        h('p', { class: 'muted' }, state.session.turnstile ? 'Cloudflare Turnstile checks that whoever signs up is a person.' : 'Cloudflare Turnstile isn’t set up, so nothing checks that whoever signs up is a person.'),
      ], async () => {
        await api('/admin/registration', { method: 'PUT', body: { mode: mode.value, groups: picks.value(), per_day: Number(perDay.value), max_pending: Number(waiting.value) } });
        await loadSession();
        return 'Saved.';
      })));

    const file = h('input', { type: 'file', accept: '.toml,application/toml,text/plain' });
    const plan = h('div', { role: 'status' });
    let text = null;
    const show = (x, done) => fill(plan,
      x.changes.length ? h('ul', { class: 'plan' }, x.changes.map((c) => h('li', { class: 'mono' }, c))) : h('p', {}, 'Nothing in it is different from here.'),
      x.missing_users.length ? h('p', { class: 'muted' }, `No account here yet, so skipped: ${x.missing_users.join(', ')}`) : null,
      done ? h('p', { class: 'ok' }, 'Loaded.') : x.changes.length ? h('button', { type: 'button', class: 'primary', onclick: async (e) => {
        e.currentTarget.disabled = true;
        try { loaded = await api('/admin/acl', { method: 'POST', text }); await loadSession(); again(); } catch (ex) { fill(plan, h('p', { class: 'error' }, ex.message)); }
      } }, 'Make these changes') : null);
    if (loaded) { show(loaded, true); loaded = null; }
    file.onchange = async () => {
      if (!file.files[0]) return;
      try {
        text = await file.files[0].text();
        show(await api('/admin/acl?dry_run=true', { method: 'POST', text }), false);
      } catch (ex) { fill(plan, h('p', { class: 'error' }, ex.message)); }
    };
    const access = h('section', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Access file')),
      h('div', { class: 'panel-body access-file' },
        h('p', { class: 'muted' }, 'Groups, their permissions, who is in them and the sign-up settings, to keep in version control or copy to another scanner. It holds usernames, but no passwords or codes.'),
        h('div', {}, downloadLink('/api/v1/admin/acl', 'Download', 'Download the access file (.toml)')),
        state.session.role === 'admin' ? h('label', { class: 'muted' }, 'Load one (you see the changes first)', file) : null,
        plan));
    el.append(h('div', { class: 'grid two-col' }, signUps, access));
  });
}

function adminLog(el) {
  const names = {
    login: 'Logged in', logout: 'Logged out', login_failed: 'Failed login', login_refused: 'Login refused', signed_up: 'Signed up',
    user_created: 'Added user', user_changed: 'Changed user', user_deleted: 'Deleted user', password_set: 'Set password for', password_changed: 'Changed their password',
    group_created: 'Added group', group_changed: 'Changed group', group_deleted: 'Deleted group', sign_ups_changed: 'Changed sign-ups', access_imported: 'Loaded an access file',
    site_added: 'Added site', site_removed: 'Removed site', accounts_synced: 'Took over the accounts',
  };
  const many = state.sites.length > 1;
  const cols = ['Time', ...(many ? ['Site'] : []), 'Who', 'What', '', 'From'];
  const tbody = h('tbody');
  const missing = h('span', { class: 'muted', hidden: true });
  el.append(h('section', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Latest activity'), missing),
    h('div', { class: 'table-wrap' }, h('table', { class: 'stack' },
      h('thead', {}, h('tr', {}, cols.map((t) => h('th', {}, t)))), tbody))));
  // Each site keeps its own log: this one's has logins and accounts, the
  // others' what was done there.
  const LIMIT = 300;
  const sites = many ? state.sites.map((x) => x.name || '') : [''];
  Promise.allSettled(sites.map((n) => api(`${n ? `/sites/${n}` : ''}/admin/audit?limit=${LIMIT}`, { hub: true }))).then((logs) => {
    const read = logs.flatMap((l, i) => (l.status === 'fulfilled' ? [l.value.map((e) => ({ ...e, site: sites[i] }))] : []));
    if (!read.length) { fill(tbody, h('tr', {}, h('td', { colspan: cols.length, class: 'error' }, logs[0].reason.message))); return; }
    // A log cut off at the limit says nothing about the time before it.
    const from = Math.max(0, ...read.filter((l) => l.length === LIMIT).map((l) => l[LIMIT - 1].ts_ns));
    const list = read.flat().filter((e) => e.ts_ns >= from).sort((a, b) => b.ts_ns - a.ts_ns);
    fill(tbody, list.map((e) => h('tr', {},
      h('td', { class: 'mono' }, dateTimeFmt.format(nsDate(e.ts_ns))),
      many ? h('td', {}, siteLabel(e.site)) : null,
      h('td', {}, e.actor),
      h('td', {}, names[e.action] || e.action.replace(/_/g, ' ')),
      h('td', { class: 'grow' }, e.detail),
      h('td', { class: 'mono' }, e.client))));
    const away = sites.filter((_, i) => logs[i].status === 'rejected').map(siteLabel);
    missing.hidden = !away.length;
    missing.textContent = `Without ${away.join(' and ')}, which can’t be reached now`;
  });
}
