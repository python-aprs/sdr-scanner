// The Account page: logging in, signing up, and your own settings.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ----- Account -----
function viewAccount(root) {
  if (signedIn()) return viewMyAccount(root);
  const s = state.session;
  root.append(h('div', { class: 'page-title' }, h('h1', {}, 'Log in'), helpLink('account')));
  if (s && !s.accounts_configured) {
    root.append(notice('No accounts on this scanner', 'Logins aren’t set up here.'));
    return null;
  }
  const user = h('input', { type: 'text', autocomplete: 'username', autocapitalize: 'none', required: true, autofocus: true });
  const pw = h('input', { type: 'password', autocomplete: 'current-password', required: true });
  const login = accountForm('Log in', [h('label', {}, 'Username', user), h('label', {}, 'Password', pw)], async () => {
    try {
      state.session = await api('/auth/login', { method: 'POST', body: { username: user.value.trim(), password: pw.value } });
    } catch (ex) {
      pw.value = ''; pw.focus();
      throw ex.status === 401 ? new Error('Wrong username or password.') : ex;
    }
    await afterLoginChange();
    location.hash = `#/${homeView()}`;
  });
  const panels = [h('section', { class: 'panel' }, h('div', { class: 'panel-body' }, login))];
  const person = s && s.sign_ups !== 'closed' && s.turnstile ? turnstileBox(s.turnstile) : null;
  if (s && s.sign_ups !== 'closed') panels.push(signUpPanel(s.sign_ups === 'approval', person));
  root.append(h('div', { class: 'grid two-col account' }, panels));
  return person && person.remove;
}

/** A form with one button; `action` throws what to say when it fails, and
 * can return what to say when it works. */
function accountForm(label, fields, action, { primary = true } = {}) {
  const msg = h('div', { role: 'status' });
  const btn = h('button', { type: 'submit', class: primary ? 'primary' : null }, label);
  return h('form', { class: 'form', onsubmit: async (e) => {
    e.preventDefault();
    msg.className = ''; msg.textContent = ''; btn.disabled = true;
    try {
      const done = await action();
      if (done) { msg.className = 'ok'; fill(msg, done); }
    } catch (ex) { msg.className = 'error'; msg.textContent = ex.message; } finally { btn.disabled = false; }
  } }, fields, msg, h('div', { class: 'row' }, btn));
}

let turnstileScript = null;
/** Cloudflare's script, fetched the first time it is needed. */
function loadTurnstile() {
  turnstileScript = turnstileScript || new Promise((resolve, reject) => {
    const el = h('script', { src: 'https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit',
      onload: () => resolve(window.turnstile),
      onerror: () => { turnstileScript = null; el.remove(); reject(new Error('blocked')); } });
    document.head.append(el);
  });
  return turnstileScript;
}

/** Turnstile’s check that you’re a person. Nothing is asked of Cloudflare
 * until `show`, so logging in doesn’t involve it. */
function turnstileBox(sitekey) {
  const box = h('div'), msg = h('div', { role: 'status' });
  let api = null, id = null, token = '', state = 'idle';
  const say = (text) => { msg.className = text ? 'error' : ''; msg.textContent = text; };
  const el = h('div', { hidden: true }, box, msg);
  return {
    el,
    async show() {
      if (state !== 'idle') return;
      state = 'shown'; el.hidden = false; say('');
      try { api = await loadTurnstile(); } catch (_) {
        if (state === 'shown') state = 'idle';
        say('Couldn’t load Cloudflare’s check that you’re a person. An ad blocker may be stopping it.');
        return;
      }
      if (state !== 'shown') return;   // the page has moved on
      id = api.render(box, { sitekey, size: 'flexible',
        callback: (t) => { token = t; say(''); },
        'expired-callback': () => { token = ''; },
        'error-callback': (code) => { token = ''; say(`Cloudflare’s check that you’re a person failed (${code}).`); return true; } });
    },
    /** The token to send, which works once. */
    take() {
      if (!token) throw new Error('Finish the check that you’re a person first.');
      const t = token;
      token = '';
      return t;
    },
    again() { if (id !== null) api.reset(id); },
    remove() { state = 'gone'; if (id !== null) api.remove(id); id = null; },
  };
}

function signUpPanel(approval, person) {
  const user = h('input', { type: 'text', autocomplete: 'username', autocapitalize: 'none', required: true, maxlength: 64, pattern: '[A-Za-z0-9._\\-]+', title: 'Letters, digits, dots, dashes and underscores' });
  const call = h('input', { type: 'text', autocapitalize: 'characters', maxlength: 16, placeholder: 'Optional' });
  const pw = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 10 });
  const pw2 = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 10 });
  const note = h('input', { type: 'text', maxlength: 300, placeholder: 'Who you are, for whoever approves it' });
  const body = h('div', { class: 'panel-body' });
  body.append(accountForm(approval ? 'Ask for an account' : 'Sign up', [
    h('label', {}, 'Username', user), h('label', {}, 'Callsign', call),
    h('label', {}, 'Password (10+ characters)', pw), h('label', {}, 'Password again', pw2),
    approval ? h('label', {}, 'Note', note) : null,
    person && person.el,
  ].filter(Boolean), async () => {
    if (pw.value !== pw2.value) throw new Error('The passwords don’t match.');
    const req = { username: user.value.trim(), password: pw.value, callsign: call.value.trim(), note: note.value.trim() };
    if (person) req.turnstile = person.take();
    let r;
    try { r = await api('/auth/register', { method: 'POST', body: req }); } catch (ex) {
      if (person) person.again();
      throw ex;
    }
    if (r.pending) {
      if (person) person.remove();
      fill(body, h('p', {}, h('strong', {}, 'Thanks! '), `Your account ${r.username} works once someone approves it. Log in here later to see.`));
      return null;
    }
    state.session = r;
    await afterLoginChange();
    location.hash = `#/${homeView()}`;
    return null;
  }));
  if (person) body.addEventListener('focusin', person.show);
  return h('section', { class: 'panel' },
    h('div', { class: 'panel-head' }, h('h2', {}, 'New here?')), body);
}

function viewMyAccount(root) {
  const s = state.session;
  root.append(h('div', { class: 'page-title' }, h('h1', {}, 'Account'), helpLink('account')));
  const logout = h('button', { type: 'button', onclick: async () => {
    try { await api('/auth/logout', { method: 'POST' }); } catch (_) { /* already gone */ }
    state.session = null; await afterLoginChange();
    location.hash = `#/${homeView()}`;
  } }, 'Log out');
  const me = h('section', { class: 'panel' },
    h('div', { class: 'panel-head' }, h('h2', {}, 'You'), h('span', { class: 'spacer' }), logout),
    h('div', { class: 'panel-body' },
      h('dl', { class: 'kv' },
        h('dt', {}, 'Signed in as'), h('dd', {}, s.username),
        s.callsign ? h('dt', {}, 'Callsign') : null, s.callsign ? h('dd', {}, s.callsign) : null,
        h('dt', {}, 'Groups'), h('dd', {}, s.groups.join(', ') || 'None'),
        h('dt', {}, 'Session ends'), h('dd', {}, s.expires_ns ? dateTimeFmt.format(nsDate(s.expires_ns)) : '–'))));
  root.append(h('div', { class: 'grid two-col account' }, [me, passwordPanel(),
    can('node.codes') ? codesPanel() : null,
    can('account.tokens') ? tokensPanel(false) : null]));
  return null;
}

/** Change your own password. */
function passwordPanel() {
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
  h('input', { type: 'text', autocomplete: 'username', value: state.session.username, hidden: true }),
  h('label', {}, 'Current password', cur), h('label', {}, 'New password (10+ characters)', nw), h('label', {}, 'New password again', nw2),
  pwMsg, h('div', { class: 'row' }, h('button', { type: 'submit' }, 'Change password')));
  const password = h('section', { class: 'panel' }, h('div', { class: 'panel-head' }, h('h2', {}, 'Password')), h('div', { class: 'panel-body' }, pwForm));
  return password;
}

/** One-time codes for giving the node commands over the air. The panel stays
 * hidden on a scanner without node commands. */
function codesPanel() {
  const body = h('div', { class: 'panel-body' });
  const el = h('section', { class: 'panel', hidden: true },
    h('div', { class: 'panel-head' }, h('h2', {}, 'One-time codes'), helpLink('codes')), body);
  const password = () => h('input', { type: 'password', autocomplete: 'current-password', required: true });
  const wrong = (ex) => (ex.status === 401 ? new Error('That isn’t your password.') : ex);

  async function status() {
    let codes;
    try { codes = (await api('/auth/codes')).codes; } catch (ex) {
      if (ex.status !== 404) { el.hidden = false; fill(body, h('p', { class: 'error' }, ex.message)); }
      return;
    }
    el.hidden = false;
    const about = h('p', { class: 'muted' }, 'For giving the node commands from a radio: key ', h('span', { class: 'mono' }, '*88'), ', a code, then the command. Each code works once.');
    if (!codes) { fill(body, about, start('Set up codes')); return; }
    fill(body, about,
      h('p', {}, `Set up ${dateTimeFmt.format(nsDate(codes.created_ns))}. ${codes.backup_left} backup code${codes.backup_left === 1 ? '' : 's'} left.`),
      h('details', {}, h('summary', {}, 'New backup codes'), backups()),
      h('details', {}, h('summary', {}, 'Move to another phone'), start('Set up again')),
      h('div', { class: 'row' }, confirmButton('Turn off', 'Stop all your codes?', async () => { await api('/auth/codes', { method: 'DELETE' }); status(); }, 'danger')));
  }

  function start(label) {
    const pw = password();
    return accountForm(label, [h('label', {}, 'Your password', pw)], async () => {
      try { scan(await api('/auth/codes', { method: 'POST', body: { password: pw.value } })); } catch (ex) { pw.value = ''; throw wrong(ex); }
    });
  }

  function scan(r) {
    const code = h('input', { type: 'text', inputmode: 'numeric', autocomplete: 'one-time-code', required: true, maxlength: 7 });
    fill(body,
      h('p', {}, 'Scan this with an authenticator app, or ', h('a', { href: r.uri }, 'open it in the app on this device'), '.'),
      qrCode(r.qr),
      h('p', { class: 'muted' }, 'Or type in this key (time-based): ', h('code', { class: 'otp-key' }, r.secret.replace(/(.{4})(?=.)/g, '$1 '))),
      accountForm('Finish', [h('label', {}, 'Code the app shows now', code)], async () => {
        try { list((await api('/auth/codes', { method: 'PUT', body: { code: code.value } })).backup_codes); } catch (ex) { code.value = ''; code.focus(); throw ex; }
      }),
      h('button', { type: 'button', onclick: status }, 'Cancel'));
    code.focus();
  }

  function backups() {
    const pw = password();
    return accountForm('Make a new list', [h('label', {}, 'Your password (the old list stops working)', pw)], async () => {
      try { list((await api('/auth/codes/backup', { method: 'POST', body: { password: pw.value } })).backup_codes); } catch (ex) { pw.value = ''; throw wrong(ex); }
    }, { primary: false });
  }

  function list(codes) {
    fill(body, h('p', {}, h('strong', {}, 'Your backup codes. '), 'Print or copy them now; they aren’t shown again. Use them in order, each once. They work even when the node’s clock is wrong.'),
      h('ol', { class: 'backup-codes mono' }, codes.map((c) => h('li', {}, `${c.slice(0, 3)} ${c.slice(3)}`))),
      h('div', { class: 'row' }, h('button', { type: 'button', class: 'primary', onclick: status }, 'I have them')));
  }

  status();
  return el;
}

/** A QR code from rows of "0" and "1", dark on white in either theme. */
function qrCode(rows) {
  const n = rows.length, quiet = 4, size = n + 2 * quiet;
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', `0 0 ${size} ${size}`);
  svg.setAttribute('class', 'qr');
  svg.setAttribute('role', 'img');
  svg.setAttribute('aria-label', 'QR code for an authenticator app');
  const path = document.createElementNS(ns, 'path');
  path.setAttribute('d', rows.map((row, y) => [...row].map((c, x) => (c === '1' ? `M${x + quiet} ${y + quiet}h1v1h-1z` : '')).join('')).join(''));
  svg.append(path);
  return svg;
}

/** Your API tokens, or everyone’s to look over and revoke. */
function tokensPanel(all) {
  // Tokens.
  const tokBody = h('tbody');
  const tokName = h('input', { type: 'text', placeholder: 'e.g. backup script', required: true, maxlength: 64 });
  const tokDays = h('input', { type: 'number', min: '1', max: '3650', placeholder: 'never', style: 'width:96px' });
  const tokMsg = h('div');
  const scope = permPicker(state.session.permissions.map((key) => ({ key, section: key.split('.')[0], label: key, detail: '' })), []);
  const limit = h('input', { type: 'checkbox', onchange: () => { scope.el.hidden = !limit.checked; } });
  scope.el.hidden = true;
  const tokForm = h('form', { class: 'filters', onsubmit: async (e) => {
    e.preventDefault(); tokMsg.replaceChildren();
    try {
      const body = { name: tokName.value.trim() };
      if (tokDays.value) body.expires_days = Number(tokDays.value);
      if (limit.checked) body.scope = scope.value();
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
  h('label', {}, 'Name', tokName), h('label', {}, 'Expires after (days)', tokDays), h('label', { class: 'check' }, limit, 'Limit what it can do'), h('button', { type: 'submit', class: 'primary' }, 'Create token'), scope.el);
  const tokens = h('section', { class: 'panel', style: 'grid-column: 1 / -1' },
    h('div', { class: 'panel-head' }, h('h2', {}, all ? 'Everyone’s API tokens' : 'API tokens')),
    all ? null : h('div', { class: 'panel-body' }, h('p', { class: 'muted' }, 'For scripts. A token can do what you can, or only what you tick, and stops working with your account.'), tokForm, tokMsg),
    h('div', { class: 'table-wrap' }, h('table', { class: 'stack' },
      h('thead', {}, h('tr', {}, ['Name', all ? 'Owner' : 'Can do', 'Created', 'Last used', 'Expires', '', ''].map((t) => h('th', {}, t)))), tokBody)));

  async function loadTokens() {
    try {
      const list = (await api('/auth/tokens')).filter((t) => all || t.owner === state.session.username);
      const now = Date.now() * 1e6;
      tokBody.replaceChildren(...(list.length ? list.map((t) => {
        const expired = t.expires_ns && t.expires_ns <= now;
        const st = t.revoked ? h('span', { class: 'badge lock' }, 'Revoked') : expired ? h('span', { class: 'badge' }, 'Expired') : h('span', { class: 'badge live' }, 'Active');
        return h('tr', {},
          h('td', { class: 'grow' }, t.name),
          h('td', { 'data-label': all ? 'Owner' : 'Can do' }, all ? t.owner || h('span', { class: 'muted', title: 'Made on the scanner; can do everything' }, 'The scanner') : t.scope ? t.scope.join(', ') || 'Nothing' : 'What you can'),
          h('td', { 'data-label': 'Created' }, dateTimeFmt.format(nsDate(t.created_ns))),
          h('td', { 'data-label': 'Last used' }, t.last_used_ns ? dateTimeFmt.format(nsDate(t.last_used_ns)) : h('span', { class: 'muted' }, 'Never')),
          h('td', { 'data-label': 'Expires' }, t.expires_ns ? dateTimeFmt.format(nsDate(t.expires_ns)) : h('span', { class: 'muted' }, 'Never')),
          h('td', {}, st),
          h('td', {}, t.revoked ? null : h('button', { type: 'button', class: 'danger', onclick: async (e) => {
            const b = e.currentTarget;
            if (b.dataset.confirm !== '1') { b.dataset.confirm = '1'; b.textContent = 'Really revoke?'; return; }
            try { await api(`/auth/tokens/${t.id}`, { method: 'DELETE' }); loadTokens(); } catch (ex) { b.textContent = ex.message; }
          } }, 'Revoke')));
      }) : [h('tr', {}, h('td', { colspan: 7, class: 'empty' }, 'No tokens yet.'))]));
    } catch (ex) { tokBody.replaceChildren(h('tr', {}, h('td', { colspan: 7, class: 'error' }, ex.message))); }
  }
  loadTokens();
  return tokens;
}

async function afterLoginChange() {
  if (!state.session) await loadSession();
  else { setBudget(state.session.budget); renderWho(); renderTabs(); }
  await loadChannels();
  await loadNodeTab();
  // Reopen the socket so it runs as the new user.
  live.reconnect();
}
