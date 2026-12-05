/* Settings > Cloud: accounts as tiles, a slide-up sheet to add one or manage it. Talks to rclone through the cloud_* commands. */

/* Every `.cl-sheet` (this one, plus the PNG-store and swarm "add account" panels, which share its CSS) slides up
   from translateY(102%) over .22s inside `.dlg.settings`, which clips it with overflow:hidden — still a valid
   scroll target even with no visible scrollbar. Focusing an input in there while the slide is still in progress
   makes the browser "helpfully" scroll that whole container to reveal the (still off-screen) input, which looks
   like the entire dialog jumping. Fixed once, here, for every focus call inside a `.cl-sheet`, present or future,
   instead of relying on each call site to remember `{ preventScroll: true }`. */
(() => {
  const nativeFocus = HTMLElement.prototype.focus;
  HTMLElement.prototype.focus = function (opts) {
    return this.closest?.('.cl-sheet') ? nativeFocus.call(this, { ...opts, preventScroll: true }) : nativeFocus.call(this, opts);
  };
})();

const CL = { info: null, accounts: [], status: {}, providers: null, sheet: null, vals: {}, adv: false, busy: false, err: '', ok: '', encOpen: false, ev: {}, q: '', cat: 'All', checking: false };

/* backends users do not pick directly (wrappers, test backends); encryption has its own switch */
const CL_HIDDEN = new Set(['local', 'memory', 'crypt', 'alias', 'combine', 'union', 'compress', 'hasher', 'chunker', 'cache', 'netstorage']);
const CL_CATS = ['All', 'Personal cloud', 'Object storage', 'Servers & protocols', 'Other'];
const CL_CAT = {};
const clCat = (cat, names) => names.split(' ').forEach(n => CL_CAT[n] = cat);
clCat('Personal cloud', 'mega drive dropbox onedrive box pcloud protondrive koofr jottacloud internxt mailru sugarsync gphotos yandex zoho hidrive sharefile putio premiumize fichier gofile pixeldrain linkbox filelu internetarchive ulozto filefabric opendrive quatrix filescom sia');
clCat('Object storage', 's3 b2 azureblob azurefiles gcs swift oracleobjectstorage qingstor storj');
clCat('Servers & protocols', 'sftp ftp smb webdav seafile hdfs http');
const CL_POP = ['mega', 'drive', 'dropbox', 'onedrive', 'protondrive', 'box', 'pcloud', 's3', 'b2', 'sftp', 'webdav', 'smb'];
const CL_KW = { drive: 'google gdrive', onedrive: 'microsoft sharepoint', s3: 'aws amazon wasabi minio cloudflare r2 digitalocean ceph', b2: 'backblaze', azureblob: 'microsoft azure', gcs: 'google cloud', gphotos: 'google photos', sftp: 'ssh', smb: 'samba cifs windows share', webdav: 'nextcloud owncloud', mailru: 'mail.ru', protondrive: 'proton', yandex: 'yandex disk', internetarchive: 'archive.org' };
/* the few backends where the full rclone option list is more than a person needs: show only these, in this order */
const CL_FIELDS = {
  mega: ['user', 'pass'],
  ftp: ['host', 'port', 'user', 'pass'],
  sftp: ['host', 'port', 'user', 'pass'],
  smb: ['host', 'user', 'pass', 'domain'],
  webdav: ['url', 'vendor', 'user', 'pass'],
  b2: ['account', 'key'],
  s3: ['provider', 'access_key_id', 'secret_access_key', 'endpoint', 'region'],
  azureblob: ['account', 'key'],
};
const CL_LABEL = { user: 'User', pass: 'Password', host: 'Host', port: 'Port', url: 'Server URL', vendor: 'Server type', domain: 'Domain', account: 'Account ID', key: 'Application key', provider: 'Provider', access_key_id: 'Access key ID', secret_access_key: 'Secret access key', endpoint: 'Endpoint', region: 'Region' };

const clHue = s => { let h = 0; for (const c of s) h = (h * 31 + c.charCodeAt(0)) % 360; return h; };
const clIni = n => { const w = n.replace(/[()]/g, '').split(/[\s\/.]+/).filter(Boolean); return (w.length > 1 ? w[0][0] + w[1][0] : n.slice(0, 2)).toUpperCase(); };
const clProv = name => (CL.providers || []).find(p => p.Name === name);
const clTitle = name => clProv(name)?.Description || name;
const clLogo = (kind, cls = '') => `<span class="clogo ${cls}" style="--h:${clHue(kind)}"><img src="logos/${esc(kind)}.svg" alt="" draggable="false"><i>${esc(clIni(clTitle(kind)))}</i></span>`;
/* a logo file that is missing falls back to the initials tile */
document.addEventListener('error', e => { const t = e.target; if (t.tagName === 'IMG' && t.parentNode?.classList?.contains('clogo')) { t.parentNode.classList.add('fb'); t.remove(); } }, true);

const clBytes = b => b == null ? '' : b >= 1099511627776 ? (b / 1099511627776).toFixed(1) + ' TB' : b >= 1073741824 ? (b / 1073741824).toFixed(1) + ' GB' : Math.round(b / 1048576).toLocaleString() + ' MB';
const clIsOAuth = p => !!p && p.Options.some(o => o.Name === 'client_id') && p.Options.some(o => o.Name === 'token');
const clMatch = (spec, sel) => { if (!spec) return true; const neg = spec.startsWith('!'); const hit = spec.replace(/^!/, '').split(',').includes(sel); return neg ? !hit : hit; };

/* the form fields of a backend for the current values */
function clFields(p) {
  const sel = CL.vals.provider ?? p.Options.find(o => o.Name === 'provider')?.Default ?? '';
  const cur = CL_FIELDS[p.Name];
  let opts;
  if (cur) opts = cur.map(n => p.Options.find(o => o.Name === n)).filter(Boolean);
  else opts = p.Options.filter(o => !o.Hide && !['token', 'client_id', 'client_secret'].includes(o.Name) && (CL.adv || !o.Advanced));
  return opts.filter(o => clMatch(o.Provider, sel));
}
function clField(o) {
  const v = CL.vals[o.Name] ?? '';
  const label = CL_LABEL[o.Name] || o.Name.replace(/_/g, ' ').replace(/^./, c => c.toUpperCase());
  const hint = (o.Help || '').split(/\.\s|\n/)[0].slice(0, 140);
  const req = o.Required ? '' : ' <i>(optional)</i>';
  let input;
  if (o.Examples?.length && (o.Exclusive || o.Name === 'vendor')) input = `<select class="text" data-o="${esc(o.Name)}">${o.Exclusive ? '' : '<option value="">(not listed)</option>'}${o.Examples.map(x => `<option value="${esc(x.Value)}" ${x.Value === (v || o.Default) ? 'selected' : ''}>${esc(x.Help ? x.Value + ' · ' + x.Help.split('\n')[0].slice(0, 60) : x.Value || '(default)')}</option>`).join('')}</select>`;
  else if (o.IsPassword) input = `<div class="pw"><input class="text" data-o="${esc(o.Name)}" type="password" value="${esc(v)}" autocomplete="off"><button class="btn flat" type="button" data-eye title="Show">${ic('eye')}</button></div>`;
  else input = `<input class="text" data-o="${esc(o.Name)}" value="${esc(v)}" placeholder="${esc(o.Default || (o.Examples?.[0]?.Value ?? ''))}" autocomplete="off" spellcheck="false">`;
  return `<label>${esc(label)}${req}</label>${input}${hint && !CL_FIELDS[o.Name] ? '' : ''}`;
}
function clReadVals(root) {
  root.querySelectorAll('[data-o]').forEach(e => CL.vals[e.dataset.o] = e.value.trim());
  root.querySelectorAll('[data-e]').forEach(e => CL.ev[e.dataset.e] = e.value.trim());
  const sw = root.querySelector('#clEnc'); if (sw) CL.vals.__enc = sw.classList.contains('on');
}
function clEye(root) {
  root.querySelectorAll('[data-eye]').forEach(b => b.onclick = () => { const i = b.previousElementSibling; i.type = i.type === 'password' ? 'text' : 'password'; });
}

/* ---- the tab ---- */
async function loadCloud(force) {
  const body = $('#clBody');
  if (!CL.info || force) { try { CL.info = await call('cloud_info'); } catch (e) { CL.info = { found: false }; } }
  if (!CL.info.found) {
    body.innerHTML = `<div class="cl-empty"><b>Cloud storage needs rclone</b><p>Totality uses rclone to talk to MEGA, Google Drive, Dropbox and about 70 other services. It is a free download from rclone.org, kept in the Totality data folder.</p><button class="btn primary" id="clInstall">Download rclone (about 20 MB)</button></div>`;
    $('#clInstall').onclick = async e => {
      const b = e.currentTarget; b.disabled = true; b.textContent = 'Downloading…';
      try { await call('cloud_install'); toast('rclone installed'); loadCloud(true); } catch (er) { b.disabled = false; b.textContent = 'Download rclone (about 20 MB)'; fail(er); }
    };
    return;
  }
  try { CL.accounts = await call('cloud_accounts'); } catch (e) { body.innerHTML = `<div class="note warn">${esc(errText(e))}</div>`; return; }
  if (!CL.providers) call('cloud_providers').then(p => { CL.providers = p; if (CL.sheet) clSheet(); clDraw(); }).catch(() => { CL.providers = []; });
  clDraw();
  clCheckAll();
}
function clTile(a) {
  const st = CL.status[a.name];
  const crypt = a.type === 'crypt';
  const sub = crypt ? `Encrypted folder · ${esc(a.parent)}/${esc(a.folder)}` : esc(clTitle(a.type));
  const pill = !st ? ['', 'Checking…'] : st.busy ? ['warn', 'Checking…'] : st.ok ? ['ok', 'Connected'] : ['bad', 'Login failed'];
  const q = st?.ok && st.total ? `<div class="cl-quota"><i style="width:${Math.min(100, st.used / st.total * 100)}%"></i></div><div class="cl-sub">${clBytes(st.used)} of ${clBytes(st.total)}</div>`
    : st?.ok && st.used != null ? `<div class="cl-sub">${clBytes(st.used)} used</div>`
    : st && !st.ok && !st.busy ? `<div class="cl-sub bad">${esc((st.error || '').replace(/^rclone [\w ]+ failed: /, '').slice(0, 90))}</div>` : '<div class="cl-sub">&nbsp;</div>';
  return `<div class="itile cl-tile" data-acct="${esc(a.name)}" role="button" tabindex="0"><div class="ihead">${clLogo(a.type === 'crypt' ? (CL.accounts.find(x => x.name === a.parent)?.type || 'crypt') : a.type, 's')}<b class="inm" title="${esc(a.label)}">${esc(a.label)}</b><span class="ipill ${pill[0]}">${pill[1]}</span></div><div class="cl-sub">${crypt ? ic('lock', 'xs') + ' ' : ''}${sub}</div>${q}</div>`;
}
function clDraw() {
  const body = $('#clBody'); if (!body || !CL.info?.found) return;
  const top = CL.accounts.filter(a => a.type !== 'crypt'), enc = CL.accounts.filter(a => a.type === 'crypt');
  body.innerHTML = `<div class="itiles">${[...top, ...enc].map(clTile).join('')}<div class="itile cl-add" id="clAdd" role="button" tabindex="0">${ic('plus')}<span>Add account</span></div></div>
    <div class="cl-foot">${CL.accounts.length ? `${CL.accounts.filter(a => CL.status[a.name]?.ok).length} of ${CL.accounts.length} connected` : 'No cloud accounts yet. Add one to sync a PC folder with it from the Sync… dialog.'}<span class="spacer"></span><span>${esc(CL.info.version || '')}</span></div>`;
  $('#clAdd').onclick = () => { CL.sheet = { mode: 'pick' }; CL.vals = {}; CL.err = ''; CL.q = ''; CL.cat = 'All'; clSheet(); };
  body.querySelectorAll('[data-acct]').forEach(e => { const go = () => { CL.sheet = { mode: 'acct', name: e.dataset.acct }; CL.vals = {}; CL.err = CL.ok = ''; CL.encOpen = false; CL.ev = {}; clSheet(); }; e.onclick = go; e.onkeydown = ev => { if (ev.key === 'Enter') go(); }; });
}
/* logs in to each account once (and again when the result is old); sequential, because MEGA logs in on every call */
async function clCheckAll(names) {
  if (CL.checking) return; CL.checking = true;
  try {
    for (const a of CL.accounts) {
      if (names && !names.includes(a.name)) continue;
      const st = CL.status[a.name];
      if (!names && st && !st.busy && Date.now() - st.at < 300000) continue;
      CL.status[a.name] = { busy: true, at: Date.now() }; clDraw();
      try { const r = await call('cloud_test', { name: a.name, fresh: !!names }); CL.status[a.name] = { ...r, at: Date.now() }; } catch (e) { CL.status[a.name] = { ok: false, error: errText(e), at: Date.now() }; }
      clDraw(); if (CL.sheet?.mode === 'acct') clSheet();
    }
  } finally { CL.checking = false; }
}

/* ---- the sheet ---- */
function clSheet() {
  const sh = $('#clSheet'); const s = CL.sheet;
  sh.classList.toggle('show', !!s);
  $('.dlg.settings').classList.toggle('sheeted', !!s);
  if (!s) { sh.innerHTML = ''; return; }
  if (s.mode === 'pick') clPick(sh); else if (s.mode === 'form') clForm(sh); else clAcct(sh);
}
const clClose = () => { if (CL.busy) return; CL.sheet = null; clSheet(); };

function clPick(sh) {
  if (!sh.querySelector('#clQ')) {
    sh.innerHTML = `<div class="cl-head"><b>Add account</b><button class="btn flat icon" id="clX" title="Close">${ic('x')}</button></div>
      <div class="cl-search">${ic('search')}<input class="text" id="clQ" placeholder="Search providers…" autocomplete="off" spellcheck="false"></div>
      <div class="cl-cats" id="clCats"></div><div class="cl-list" id="clList"></div>`;
    $('#clX').onclick = clClose;
    $('#clQ').oninput = e => { CL.q = e.target.value.trim(); clPickList(); };
    setTimeout(() => $('#clQ')?.focus(), 50);
  }
  clPickList();
}
function clPickList() {
  const prov = (CL.providers || []).filter(p => !CL_HIDDEN.has(p.Name));
  $('#clCats').innerHTML = CL_CATS.map(c => `<span class="cl-cat${c === CL.cat ? ' on' : ''}" data-c="${c}">${c}</span>`).join('');
  $$('#clCats .cl-cat').forEach(e => e.onclick = () => { CL.cat = e.dataset.c; clPickList(); });
  const catOf = p => CL_CAT[p.Name] || 'Other';
  const tile = p => `<div class="cl-pt" data-k="${esc(p.Name)}" title="${esc(p.Description)}">${clLogo(p.Name, 'xs')}<span>${esc(p.Description)}</span></div>`;
  let out = '';
  if (!CL.providers) out = '<div class="cl-none">Loading providers…</div>';
  else if (CL.q) {
    const t = CL.q.toLowerCase();
    const r = prov.filter(p => (CL.cat === 'All' || catOf(p) === CL.cat) && (p.Description.toLowerCase().includes(t) || p.Name.includes(t) || (CL_KW[p.Name] || '').includes(t)));
    out = r.length ? `<div class="cl-grid">${r.map(tile).join('')}</div>` : `<div class="cl-none">No provider matches “${esc(CL.q)}”.</div>`;
  } else {
    if (CL.cat === 'All') out += `<div class="cl-sec">Popular</div><div class="cl-grid">${CL_POP.map(clProv).filter(Boolean).map(tile).join('')}</div>`;
    (CL.cat === 'All' ? CL_CATS.slice(1) : [CL.cat]).forEach(c => { const r = prov.filter(p => catOf(p) === c).sort((a, b) => a.Description.localeCompare(b.Description)); if (r.length) out += `<div class="cl-sec">${c} · ${r.length}</div><div class="cl-grid">${r.map(tile).join('')}</div>`; });
  }
  $('#clList').innerHTML = out;
  $$('#clList [data-k]').forEach(e => e.onclick = () => { CL.sheet = { mode: 'form', kind: e.dataset.k }; CL.vals = {}; CL.err = ''; CL.adv = false; clSheet(); });
}

function clEncBlock() {
  return `<div class="cl-tg" id="clEncRow"><span><b>Encrypt files</b><small>Encrypt names and contents before upload. Lose the password, lose the files.</small></span><div class="sw2${CL.vals.__enc ? ' on' : ''}" id="clEnc" role="switch"></div></div>
    <div class="cl-encbox${CL.vals.__enc ? ' on' : ''}"><label>Folder for encrypted files</label><input class="text" data-e="folder" value="${esc(CL.ev.folder ?? 'Encrypted')}">
    <label>Encryption password</label><div class="pw"><input class="text" data-e="pw" type="password" value="${esc(CL.ev.pw || '')}" autocomplete="off"><button class="btn flat" type="button" data-eye>${ic('eye')}</button></div>
    <label>Confirm password</label><div class="pw"><input class="text" data-e="pw2" type="password" value="${esc(CL.ev.pw2 || '')}" autocomplete="off"><button class="btn flat" type="button" data-eye>${ic('eye')}</button></div>
    <label>Salt password <i>(optional)</i></label><div class="pw"><input class="text" data-e="salt" type="password" value="${esc(CL.ev.salt || '')}" autocomplete="off"><button class="btn flat" type="button" data-eye>${ic('eye')}</button></div>
    <div class="note warn">Store this password somewhere safe. Totality cannot recover it.</div></div>`;
}

function clForm(sh) {
  const s = CL.sheet, p = clProv(s.kind); if (!p) { clClose(); return; }
  const oauth = clIsOAuth(p), fields = clFields(p);
  const hasAdv = !CL_FIELDS[p.Name] && p.Options.some(o => o.Advanced && !o.Hide);
  const again = !!s.replace;
  sh.innerHTML = `<div class="cl-head"><b>${again ? 'Sign in again' : 'Add account'}</b><button class="btn flat icon" id="clX" title="Close" ${CL.busy ? 'disabled' : ''}>${ic('x')}</button></div>
    <div class="cl-who">${clLogo(p.Name)}<div><b>${esc(p.Description)}</b>${again ? '' : `<div><a class="cl-back" id="clBack">${ic('left', 'xs')} Change provider</a></div>`}</div></div>
    <div class="cl-body">${oauth ? `<div class="note">A browser window opens so you can sign in to ${esc(p.Description)} and allow Totality. Totality never sees your password.</div>` : ''}
      ${fields.map(clField).join('')}
      ${hasAdv ? `<a class="cl-adv" id="clAdv">${CL.adv ? 'Hide' : 'Show'} advanced options</a>` : ''}
      ${s.replace ? '' : clEncBlock()}
      ${CL.err ? `<div class="note warn">${esc(CL.err)}</div>` : ''}</div>
    <div class="cl-foot2"><button class="btn" id="clCancel">${CL.busy && oauth ? 'Cancel sign-in' : 'Cancel'}</button><button class="btn primary" id="clGo" ${CL.busy ? 'disabled' : ''}>${CL.busy ? `<span class="spin"></span>${oauth ? 'Waiting for browser sign-in…' : 'Checking login…'}` : oauth ? 'Sign in with browser' : 'Connect'}</button></div>`;
  if (CL.busy) sh.querySelectorAll('input,select').forEach(e => e.disabled = true);
  clEye(sh);
  $('#clX').onclick = clClose;
  const back = $('#clBack'); if (back) back.onclick = () => { if (CL.busy) return; clReadVals(sh); CL.sheet = { mode: 'pick' }; clSheet(); };
  const adv = $('#clAdv'); if (adv) adv.onclick = () => { clReadVals(sh); CL.adv = !CL.adv; clSheet(); };
  const prov = sh.querySelector('[data-o=provider]'); if (prov) prov.onchange = () => { clReadVals(sh); clSheet(); };
  const sw = $('#clEnc'); if (sw) $('#clEncRow').onclick = () => { clReadVals(sh); CL.vals.__enc = !CL.vals.__enc; clSheet(); };
  $('#clCancel').onclick = () => { if (CL.busy) { call('cloud_authorize_cancel').catch(() => {}); return; } clClose(); };
  $('#clGo').onclick = () => clSubmit(p, s);
}
async function clSubmit(p, s) {
  const sh = $('#clSheet'); clReadVals(sh);
  const miss = clFields(p).find(o => o.Required && !o.Default && !CL.vals[o.Name]);
  if (miss) { CL.err = `${CL_LABEL[miss.Name] || miss.Name} is required`; clSheet(); return; }
  let enc = null;
  if (CL.vals.__enc) {
    if (!CL.ev.pw) { CL.err = 'Enter an encryption password'; clSheet(); return; }
    if (CL.ev.pw !== CL.ev.pw2) { CL.err = 'Encryption passwords do not match'; clSheet(); return; }
    enc = { folder: CL.ev.folder || 'Encrypted', password: CL.ev.pw, salt: CL.ev.salt || '' };
  }
  const params = {}; clFields(p).forEach(o => { if (CL.vals[o.Name]) params[o.Name] = CL.vals[o.Name]; });
  CL.busy = true; CL.err = ''; clSheet();
  try {
    const token = clIsOAuth(p) ? await call('cloud_authorize', { kind: p.Name }) : null;
    const r = await call('cloud_add', { kind: p.Name, name: s.replace || null, params, token, enc, replace: !!s.replace });
    CL.status[r.name] = { ok: true, used: r.used, total: r.total, at: Date.now() };
    CL.busy = false; CL.ev = {}; CL.vals = {}; CL.sheet = null; clSheet();
    toast(r.crypt ? `Added ${r.name} with encrypted folder ${r.crypt}` : `Added ${r.name}`);
    CL.accounts = await call('cloud_accounts'); clDraw();
  } catch (e) { CL.busy = false; CL.err = /cancel/i.test(errText(e)) ? 'Sign-in cancelled' : errText(e).replace(/^rclone [\w ]+ failed: /, ''); if (CL.sheet) clSheet(); }
}

function clAcct(sh) {
  const a = CL.accounts.find(x => x.name === CL.sheet.name); if (!a) { clClose(); return; }
  const st = CL.status[a.name], crypt = a.type === 'crypt';
  const kind = crypt ? (CL.accounts.find(x => x.name === a.parent)?.type || 'crypt') : a.type;
  const child = CL.accounts.find(x => x.type === 'crypt' && x.parent === a.name);
  const pill = !st || st.busy ? ['warn', 'Checking…'] : st.ok ? ['ok', 'Connected'] : ['bad', 'Login failed'];
  const encSection = crypt ? `<h5>Encrypted folder</h5><div class="cl-hint">Files here are encrypted before upload. Stored in <b>${esc(a.parent)}</b> under <b>${esc(a.folder)}</b>.</div>`
    : child ? `<h5>Encrypted folder</h5><div class="cl-hint">Folder <b>${esc(child.folder)}</b> is set up as <b>${esc(child.label)}</b>. Sync with that account to encrypt.</div>`
    : !st?.ok ? ''
    : !CL.encOpen ? `<h5>Encrypted folder</h5><div class="cl-encrow"><span>Keep private files in an encrypted folder of this account. Files already there stay as they are.</span><button class="btn" id="clEncOpen">Create…</button></div>`
    : `<h5>Encrypted folder</h5><div class="cl-encform"><label>Cloud folder</label><input class="text" data-e="folder" value="${esc(CL.ev.folder ?? 'Private')}">
      <label>Encryption password</label><div class="pw"><input class="text" data-e="pw" type="password" value="${esc(CL.ev.pw || '')}" autocomplete="off"><button class="btn flat" data-eye>${ic('eye')}</button></div>
      <label>Confirm password</label><div class="pw"><input class="text" data-e="pw2" type="password" value="${esc(CL.ev.pw2 || '')}" autocomplete="off"><button class="btn flat" data-eye>${ic('eye')}</button></div>
      <label>Salt password <i>(optional)</i></label><div class="pw"><input class="text" data-e="salt" type="password" value="${esc(CL.ev.salt || '')}" autocomplete="off"><button class="btn flat" data-eye>${ic('eye')}</button></div>
      <div class="note warn">Names and contents are encrypted. Lose the password, lose the files: Totality cannot recover it.</div>
      <div class="cl-row"><button class="btn" id="clEncCancel" ${CL.busy ? 'disabled' : ''}>Cancel</button><button class="btn primary" id="clEncGo" ${CL.busy ? 'disabled' : ''}>${CL.busy ? '<span class="spin"></span>Creating…' : 'Create encrypted folder'}</button></div></div>`;
  sh.innerHTML = `<div class="cl-head"><a class="cl-back" id="clX">${ic('left', 'xs')} Cloud accounts</a></div>
    <div class="cl-who">${clLogo(kind)}<div style="flex:1;min-width:0"><b>${esc(a.label)}</b><div class="cl-sub">${crypt ? `Encrypted folder · ${esc(a.parent)}/${esc(a.folder)}` : esc(clTitle(a.type))}</div></div><span class="ipill ${pill[0]}">${pill[1]}</span></div>
    <div class="cl-body"><label>Account name</label><input class="text" id="clName" value="${esc(a.label)}">
      ${st?.ok ? `<div class="cl-kv"><span>Storage</span><b>${st.used != null ? clBytes(st.used) + (st.total ? ' of ' + clBytes(st.total) : ' used') : 'not reported'}</b><span>Encryption</span><b>${crypt ? ic('lock', 'xs') + ' On' : 'Off'}</b></div>${st.total ? `<div class="cl-quota big"><i style="width:${Math.min(100, st.used / st.total * 100)}%"></i></div>` : ''}` : ''}
      ${st && !st.ok && !st.busy ? `<div class="note warn">${esc((st.error || '').replace(/^rclone [\w ]+ failed: /, ''))}</div>` : ''}
      ${CL.err ? `<div class="note warn">${esc(CL.err)}</div>` : ''}${CL.ok ? `<div class="note ok">${esc(CL.ok)}</div>` : ''}
      ${encSection}
      <h5>Remove</h5><button class="btn danger" id="clRm">Remove account</button><div class="cl-hint">Only removes it from Totality${child ? ' together with its encrypted folder' : ''}. Files in the cloud stay untouched.</div></div>
    <div class="cl-foot2"><button class="btn" id="clClose2">Close</button>${!crypt && st && !st.ok && !st.busy ? '<button class="btn" id="clRe">Sign in again</button>' : ''}<button class="btn" id="clTest" ${st?.busy ? 'disabled' : ''}>Test connection</button><button class="btn primary" id="clSave">Save</button></div>`;
  clEye(sh);
  $('#clX').onclick = $('#clClose2').onclick = clClose;
  $('#clSave').onclick = async () => {
    const n = $('#clName').value.trim();
    try { await call('cloud_set_label', { name: a.name, label: n || a.name }); const x = CL.accounts.find(y => y.name === a.name); if (x) x.label = n || a.name; CL.ok = 'Saved.'; CL.err = ''; clDraw(); clSheet(); } catch (e) { CL.err = errText(e); clSheet(); }
  };
  $('#clTest').onclick = async () => { CL.ok = CL.err = ''; await clCheckAll([a.name]); const r = CL.status[a.name]; if (r?.ok) { CL.ok = 'Connection OK.'; } clSheet(); };
  const re = $('#clRe'); if (re) re.onclick = () => { CL.sheet = { mode: 'form', kind: a.type, replace: a.name }; CL.vals = {}; CL.err = ''; CL.adv = false; clSheet(); };
  const rm = $('#clRm'); rm.onclick = async () => {
    if (!rm.dataset.sure) { rm.dataset.sure = 1; rm.textContent = 'Click again to remove'; return; }
    try { await call('cloud_remove', { name: a.name }); delete CL.status[a.name]; CL.sheet = null; clSheet(); CL.accounts = await call('cloud_accounts'); clDraw(); toast('Account removed'); } catch (e) { CL.err = errText(e); clSheet(); }
  };
  const eo = $('#clEncOpen'); if (eo) eo.onclick = () => { CL.encOpen = true; CL.ev = {}; CL.err = CL.ok = ''; clSheet(); };
  const ec = $('#clEncCancel'); if (ec) ec.onclick = () => { CL.encOpen = false; CL.err = ''; clSheet(); };
  const eg = $('#clEncGo'); if (eg) eg.onclick = async () => {
    clReadVals(sh);
    if (!CL.ev.folder) { CL.err = 'Enter a folder name'; clSheet(); return; }
    if (!CL.ev.pw) { CL.err = 'Enter an encryption password'; clSheet(); return; }
    if (CL.ev.pw !== CL.ev.pw2) { CL.err = 'Passwords do not match'; clSheet(); return; }
    CL.busy = true; CL.err = ''; clSheet();
    try {
      const n = await call('cloud_encrypt', { parent: a.name, folder: CL.ev.folder, password: CL.ev.pw, salt: CL.ev.salt || '' });
      CL.busy = false; CL.encOpen = false; CL.ev = {}; CL.ok = `Created ${n}. Pick it in Sync… to encrypt.`;
      CL.accounts = await call('cloud_accounts'); clDraw(); clSheet(); clCheckAll([n]);
    } catch (e) { CL.busy = false; CL.err = errText(e).replace(/^rclone [\w ]+ failed: /, ''); clSheet(); }
  };
}

/* ── PNG Stores ─────────────────────────────────────────────────────────────── */
const PNG = { accounts: [], sheet: null, err: '', ok: '', busy: false };

async function loadPng() {
  try { PNG.accounts = await call('pngstore_accounts'); } catch (e) { PNG.accounts = []; }
  pngDraw();
}

function pngDraw() {
  const el = $('#pngBody'); if (!el) return;
  const tiles = PNG.accounts.map(a => `<div class="itile cl-tile" data-pngacct="${esc(a.name)}" role="button" tabindex="0">
    <div class="ihead"><span class="clogo" style="--h:140"><i>${esc((a.label||a.name).slice(0,2).toUpperCase())}</i></span>
    <b class="inm" title="${esc(a.label)}">${esc(a.label)}</b></div>
    <div class="cl-sub">${esc(a.provider === 'local' || !a.provider ? 'Local folder' : a.provider.charAt(0).toUpperCase()+a.provider.slice(1))}</div>
    <div class="cl-sub" style="font-size:11px;opacity:.6;overflow:hidden;text-overflow:ellipsis;white-space:nowrap" title="${esc(a.path||'')}">${esc(a.path||'')}</div>
  </div>`).join('');
  el.innerHTML = `<div class="itiles">${tiles}<div class="itile cl-add" id="pngAdd" role="button" tabindex="0">${ic('plus')}<span>Add PNG store</span></div></div>`;
  $('#pngAdd').onclick = () => { PNG.sheet = { mode: 'add' }; PNG.err = ''; pngSheet(); };
  el.querySelectorAll('[data-pngacct]').forEach(e => { e.onclick = () => { PNG.sheet = { mode: 'acct', name: e.dataset.pngacct }; PNG.err = PNG.ok = ''; pngSheet(); }; });
}

function pngSheet() {
  const sh = $('#pngSheet'); const s = PNG.sheet;
  sh.classList.toggle('show', !!s);
  sh.closest('.dlg')?.classList.toggle('sheeted', !!s);
  if (!s) { sh.innerHTML = ''; return; }
  if (s.mode === 'add') pngFormAdd(sh);
  else pngFormAcct(sh);
}
const pngClose = () => { PNG.sheet = null; pngSheet(); };

function pngFormAdd(sh) {
  sh.innerHTML = `<div class="cl-head"><b>Add PNG store</b><button class="btn flat icon" id="pngX">${ic('x')}</button></div>
    <div class="cl-body">
      <label>Name <i>(internal ID, no spaces)</i></label><input class="text" id="pngName" placeholder="my-store" autocomplete="off" spellcheck="false">
      <label>Label <i>(display name)</i></label><input class="text" id="pngLabel" placeholder="My PNG Store" autocomplete="off">
      <label>Folder path</label><input class="text" id="pngPath" placeholder="C:/Users/You/Pictures/BlockStore" autocomplete="off" spellcheck="false">
      <div class="note" style="margin-top:8px;font-size:12px;opacity:.8">Point this at any synced folder — iCloud Drive, OneDrive, Dropbox — and files stored here will sync automatically via PNG carrier files.</div>
      ${PNG.err ? `<div class="note warn">${esc(PNG.err)}</div>` : ''}
    </div>
    <div class="cl-foot2"><button class="btn" id="pngCancel">Cancel</button><button class="btn primary" id="pngGo" ${PNG.busy?'disabled':''}>Add</button></div>`;
  $('#pngX').onclick = $('#pngCancel').onclick = pngClose;
  $('#pngGo').onclick = async () => {
    const name = $('#pngName').value.trim(), label = $('#pngLabel').value.trim(), path = $('#pngPath').value.trim();
    if (!name) { PNG.err = 'Name is required'; pngSheet(); return; }
    if (!/^[a-z0-9_-]+$/i.test(name)) { PNG.err = 'Name must be letters, numbers, hyphens and underscores only'; pngSheet(); return; }
    if (!path) { PNG.err = 'Folder path is required'; pngSheet(); return; }
    PNG.busy = true; PNG.err = ''; pngSheet();
    try {
      await call('pngstore_add', { name, label: label || name, path, providerKind: 'local' });
      PNG.busy = false; PNG.sheet = null; pngSheet(); toast(`Added PNG store "${label || name}"`);
      await loadPng();
    } catch (e) { PNG.busy = false; PNG.err = errText(e); pngSheet(); }
  };
}

function pngFormAcct(sh) {
  const a = PNG.accounts.find(x => x.name === PNG.sheet.name); if (!a) { pngClose(); return; }
  sh.innerHTML = `<div class="cl-head"><a class="cl-back" id="pngX">${ic('left', 'xs')} PNG stores</a></div>
    <div class="cl-who"><span class="clogo" style="--h:140"><i>${esc((a.label||a.name).slice(0,2).toUpperCase())}</i></span>
    <div><b>${esc(a.label)}</b><div class="cl-sub">${esc(a.path||'')}</div></div></div>
    <div class="cl-body">
      <label>Label</label><input class="text" id="pngLabel" value="${esc(a.label)}">
      ${PNG.err ? `<div class="note warn">${esc(PNG.err)}</div>` : ''}${PNG.ok ? `<div class="note ok">${esc(PNG.ok)}</div>` : ''}
      <h5>Remove</h5><button class="btn danger" id="pngRm">Remove account</button>
      <div class="cl-hint">Only removes from Totality. Files in the folder stay untouched.</div>
    </div>
    <div class="cl-foot2"><button class="btn" id="pngClose2">Close</button><button class="btn primary" id="pngSave">Save</button></div>`;
  $('#pngX').onclick = $('#pngClose2').onclick = pngClose;
  $('#pngSave').onclick = async () => {
    const label = $('#pngLabel').value.trim();
    try { await call('pngstore_set_label', { name: a.name, label: label || a.name }); PNG.ok = 'Saved.'; PNG.err = ''; await loadPng(); pngSheet(); } catch (e) { PNG.err = errText(e); pngSheet(); }
  };
  const rm = $('#pngRm'); rm.onclick = async () => {
    if (!rm.dataset.sure) { rm.dataset.sure = 1; rm.textContent = 'Click again to remove'; return; }
    try { await call('pngstore_remove', { name: a.name }); PNG.sheet = null; pngSheet(); toast('Removed'); await loadPng(); } catch (e) { PNG.err = errText(e); pngSheet(); }
  };
}

/* ── Swarm ───────────────────────────────────────────────────────────────────── */
const SW = { accounts: [], sheet: null, err: '', ok: '', busy: false };

async function loadSwarm() {
  try { SW.accounts = await call('swarm_accounts'); } catch (e) { SW.accounts = []; }
  swDraw();
}

function swDraw() {
  const el = $('#swBody'); if (!el) return;
  const tiles = SW.accounts.map(a => `<div class="itile cl-tile" data-swacct="${esc(a.name)}" role="button" tabindex="0">
    <div class="ihead"><span class="clogo" style="--h:30"><i>${esc((a.label||a.name).slice(0,2).toUpperCase())}</i></span>
    <b class="inm" title="${esc(a.label)}">${esc(a.label)}</b></div>
    <div class="cl-sub">${esc((a.services || []).join(', ') || 'No service')} · encrypted</div>
  </div>`).join('');
  el.innerHTML = `<div class="itiles">${tiles}<div class="itile cl-add" id="swAdd" role="button" tabindex="0">${ic('plus')}<span>Add swarm</span></div></div>`;
  $('#swAdd').onclick = () => { SW.sheet = { mode: 'add' }; SW.err = ''; swSheet(); };
  el.querySelectorAll('[data-swacct]').forEach(e => { e.onclick = () => { SW.sheet = { mode: 'acct', name: e.dataset.swacct }; SW.err = SW.ok = ''; swSheet(); }; });
}

function swSheet() {
  const sh = $('#swSheet'); const s = SW.sheet;
  sh.classList.toggle('show', !!s);
  sh.closest('.dlg')?.classList.toggle('sheeted', !!s);
  if (!s) { sh.innerHTML = ''; return; }
  if (s.mode === 'add') swFormAdd(sh);
  else swFormAcct(sh);
}
const swClose = () => { SW.sheet = null; swSheet(); };

function swFormAdd(sh) {
  const field = (id, label, secret, hint) => `<label>${label}</label>` + (secret
    ? `<div class="pw"><input class="text" id="${id}" type="password" autocomplete="off"><button class="btn flat" data-eye>${ic('eye')}</button></div>`
    : `<input class="text" id="${id}" autocomplete="off" spellcheck="false" placeholder="${hint || ''}">`);
  const part = (title, note, body) => `<h5 style="margin-top:14px">${title}</h5><div class="note" style="font-size:12px;opacity:.8;margin-bottom:8px">${note}</div>${body}`;
  sh.innerHTML = `<div class="cl-head"><b>Add swarm account</b><button class="btn flat icon" id="swX">${ic('x')}</button></div>
    <div class="cl-body">
      ${field('swName', 'Name <i>(internal ID, no spaces)</i>', false, 'my-swarm')}
      ${field('swLabel', 'Label', false, 'My Swarm')}
      ${field('swEnc', 'Encryption passphrase <i>(12 characters or more; keep it, files cannot be read without it)</i>', true)}
      <div class="note" style="font-size:12px;opacity:.8;margin-top:10px">Fill in one service or more. Each file is stored on every service you fill in. These services have their own rules: they can remove files or close accounts.</div>
      ${part('Telegram', 'Make a bot with <b>@BotFather</b> and make it an administrator of a private channel of yours, allowed to post and pin. Several bots work faster: separate their tokens with commas.', field('swTgToken', 'Bot tokens', true) + field('swTgChat', 'Chat ID', false, '-1001234567890'))}
      ${part('Discord', 'Make bots at <b>discord.com/developers</b> and invite them to a server of yours, allowed to send, attach files and manage messages in one channel.', field('swDcToken', 'Bot tokens', true) + field('swDcChannel', 'Channel ID', false))}
      ${part('GitHub', 'A repository of yours that has at least one commit, and an access token that may write to it. Keep it private. GitHub limits how large a repository may grow, and removed files stay in its history.', field('swGhToken', 'Access tokens', true) + field('swGhRepo', 'Repository', false, 'you/your-store'))}
      ${part('Archive.org', 'Get free keys at <b>archive.org/account/s3.php</b>. Everything there is public: Totality only sends it encrypted pieces.', field('swArKey', 'Access key') + field('swArSecret', 'Secret key', true) + field('swArItem', 'Item name', false, 'my-block-storage'))}
      ${SW.err ? `<div class="note warn">${esc(SW.err)}</div>` : ''}
    </div>
    <div class="cl-foot2"><button class="btn" id="swCancel">Cancel</button><button class="btn primary" id="swGo" ${SW.busy?'disabled':''}>Add</button></div>`;
  $('#swX').onclick = $('#swCancel').onclick = swClose;
  sh.querySelectorAll('[data-eye]').forEach(b => b.onclick = () => { const i = b.previousElementSibling; i.type = i.type === 'password' ? 'text' : 'password'; });
  const ids = ['swName', 'swLabel', 'swEnc', 'swTgToken', 'swTgChat', 'swDcToken', 'swDcChannel', 'swGhToken', 'swGhRepo', 'swArKey', 'swArSecret', 'swArItem'];
  // what was typed stays when the form is drawn again to show a message
  ids.forEach(id => { const i = $('#' + id); i.value = (SW.form || {})[id] || ''; });
  $('#swGo').onclick = async () => {
    const v = Object.fromEntries(ids.map(id => [id, $('#' + id).value.trim()]));
    SW.form = v; SW.busy = true; SW.err = ''; swSheet();
    try {
      await call('swarm_add', { name: v.swName, label: v.swLabel || v.swName, services: {
        passphrase: v.swEnc,
        telegram: { bot_tokens: v.swTgToken, chat_id: v.swTgChat },
        discord: { bot_tokens: v.swDcToken, channel_id: v.swDcChannel },
        github: { tokens: v.swGhToken, repo: v.swGhRepo },
        archive: { access_key: v.swArKey, secret_key: v.swArSecret, item: v.swArItem },
      } });
      SW.busy = false; SW.form = null; SW.sheet = null; swSheet(); toast(`Added swarm "${v.swLabel || v.swName}"`);
      await loadSwarm();
    } catch (e) { SW.busy = false; SW.err = errText(e); swSheet(); }
  };
}

function swFormAcct(sh) {
  const a = SW.accounts.find(x => x.name === SW.sheet.name); if (!a) { swClose(); return; }
  sh.innerHTML = `<div class="cl-head"><a class="cl-back" id="swX">${ic('left', 'xs')} Swarm accounts</a></div>
    <div class="cl-who"><span class="clogo" style="--h:30"><i>${esc((a.label||a.name).slice(0,2).toUpperCase())}</i></span>
    <div><b>${esc(a.label)}</b><div class="cl-sub">${esc((a.services || []).join(', '))} · encrypted</div></div></div>
    <div class="cl-body">
      <label>Label</label><input class="text" id="swLabel" value="${esc(a.label)}">
      ${SW.err ? `<div class="note warn">${esc(SW.err)}</div>` : ''}${SW.ok ? `<div class="note ok">${esc(SW.ok)}</div>` : ''}
      <h5>Files</h5>
      <button class="btn" id="swFetch">Get file list from the services</button>
      <div class="cl-hint">For a new PC, or after changes made on another one. Use the same bots, chat and passphrase.</div>
      <button class="btn" id="swFix">Check and repair copies</button>
      <div class="cl-hint">Asks the services about every piece. This takes long for many files.</div>
      <label>Import from fileswarm: path of its <i>store.db</i></label>
      <input class="text" id="swStore" autocomplete="off" spellcheck="false" placeholder="C:\\...\\fileswarm\\data\\store.db">
      <button class="btn" id="swImp">Import</button>
      <div class="cl-hint">Use the bots fileswarm used, in the same order. Only its Telegram and Discord copies are taken over. Its files stay unencrypted.</div>
      <h5>Remove</h5><button class="btn danger" id="swRm">Remove account</button>
      <div class="cl-hint">Only removes from Totality. Files on the services stay untouched.</div>
    </div>
    <div class="cl-foot2"><button class="btn" id="swClose2">Close</button><button class="btn primary" id="swSave">Save</button></div>`;
  $('#swX').onclick = $('#swClose2').onclick = swClose;
  $('#swSave').onclick = async () => {
    const label = $('#swLabel').value.trim();
    try { await call('swarm_set_label', { name: a.name, label: label || a.name }); SW.ok = 'Saved.'; SW.err = ''; await loadSwarm(); swSheet(); } catch (e) { SW.err = errText(e); swSheet(); }
  };
  const run = (id, busy, command, args) => {
    $(id).onclick = async () => {
      const given = args();
      if (!given) return;
      SW.ok = busy; SW.err = ''; swSheet();
      try { SW.ok = await call(command, given); } catch (e) { SW.ok = ''; SW.err = errText(e); }
      if (SW.sheet && SW.sheet.name === a.name) swSheet();
    };
  };
  run('#swFetch', 'Reading the list...', 'swarm_fetch_list', () => ({ name: a.name }));
  run('#swFix', 'Checking...', 'swarm_repair', () => ({ name: a.name }));
  run('#swImp', 'Importing...', 'swarm_import', () => { const store = $('#swStore').value.trim(); return store && { name: a.name, store }; });
  const rm = $('#swRm'); rm.onclick = async () => {
    if (!rm.dataset.sure) { rm.dataset.sure = 1; rm.textContent = 'Click again to remove'; return; }
    try { await call('swarm_remove', { name: a.name }); SW.sheet = null; swSheet(); toast('Removed'); await loadSwarm(); } catch (e) { SW.err = errText(e); swSheet(); }
  };
}
