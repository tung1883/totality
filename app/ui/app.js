/* Block front end. All filesystem work happens in Rust; this file only talks to it through
   Tauri commands (invoke) and events (job:update, locations:changed). */
const GB = 1024 ** 3, MB = 1024 ** 2, KB = 1024;
const T = window.__TAURI__;
/* the same page also runs as the small quick-search window (?mode=quick, opened by the global hotkey) */
const QUICK = new URLSearchParams(location.search).get('mode') === 'quick';
const call = (cmd, args) => T.core.invoke(cmd, args || {});
const $ = s => document.querySelector(s), $$ = s => [...document.querySelectorAll(s)];
const esc = s => String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

/* vector icons (24px grid, currentColor) */
const P = {
  folder: '<path class="fold" d="M3 7.5A2.5 2.5 0 0 1 5.5 5H9l2 2h7.5A2.5 2.5 0 0 1 21 9.5v8A2.5 2.5 0 0 1 18.5 20h-13A2.5 2.5 0 0 1 3 17.5z" fill="url(#gF)" stroke="rgba(255,255,255,.35)" stroke-width="1"/>',
  file: '<path d="M7 3h7l5 5v11a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z"/><path d="M14 3v5h5"/>',
  drive: '<rect x="3" y="8" width="18" height="9" rx="3"/><circle cx="17" cy="12.5" r="1" fill="currentColor"/><path d="M6 12.5h6"/>',
  plus: '<path d="M12 5v14M5 12h14"/>', copy: '<rect x="8" y="8" width="12" height="12" rx="3"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>',
  paste: '<rect x="5" y="5" width="14" height="16" rx="3"/><path d="M9 5V4a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v1M9 12h6M9 16h4"/>',
  to: '<path d="M12 4v12m0 0l-4-4m4 4l4-4M5 20h14"/>', trash: '<path d="M4 7h16M10 11v6M14 11v6M6 7l1 12a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-12M9 7V4h6v3"/>',
  sync: '<path d="M20 7H8a4 4 0 0 0-4 4M20 7l-3-3m3 3l-3 3M4 17h12a4 4 0 0 0 4-4M4 17l3-3m-3 3l3 3"/>',
  mount: '<rect x="3" y="5" width="18" height="12" rx="3"/><path d="M8 21h8M12 17v4"/>',
  palette: '<path d="M12 3a9 9 0 1 0 0 18c1.2 0 2-.8 2-1.8 0-.6-.3-1-.6-1.4-.3-.4-.4-.8-.4-1.3 0-1 .8-1.8 1.8-1.8H17a4 4 0 0 0 4-4C21 6.5 17 3 12 3z"/><circle cx="7.5" cy="11.5" r="1" fill="currentColor"/><circle cx="10" cy="7.5" r="1" fill="currentColor"/><circle cx="14.5" cy="7.5" r="1" fill="currentColor"/>',
  gear: '<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z"/>',
  left: '<path d="M15 5l-7 7 7 7"/>', right: '<path d="M9 5l7 7-7 7"/>', up: '<path d="M5 15l7-7 7 7"/>', x: '<path d="M6 6l12 12M18 6L6 18"/>',
  check: '<path d="M5 12.5l4.5 4.5L19 7.5"/>', lock: '<rect x="5" y="11" width="14" height="9" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>',
  search: '<circle cx="11" cy="11" r="7"/><path d="M20 20l-4-4"/>', eye: '<path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7-10-7-10-7z"/><circle cx="12" cy="12" r="3"/>'
};
const ic = (n, cls = '') => `<svg class="ico ${cls}" viewBox="0 0 24 24">${P[n]}</svg>`;
const folderIc = () => ic('folder', 'sm fold g'), fileIc = () => ic('file', 'sm fileic');
/* a folder with something inside: same folder, with a pale sheet peeking out of its front pocket (the empty one stays flat) */
const folderFullIc = () => `<svg class="ico sm fold g" viewBox="0 0 24 24"><path class="fold" d="M3 7.5A2.5 2.5 0 0 1 5.5 5H9l2 2h7.5A2.5 2.5 0 0 1 21 9.5v8A2.5 2.5 0 0 1 18.5 20h-13A2.5 2.5 0 0 1 3 17.5z" fill="url(#gF)" stroke="rgba(255,255,255,.35)" stroke-width="1"/><rect x="6" y="3.6" width="12.5" height="10" rx="1.2" fill="#fbf8ee" stroke="#c9c2aa" stroke-width=".6"/><path d="M8.5 6.6h7.5M8.5 9h7.5" stroke="#b9b29a" stroke-width=".9" stroke-linecap="round"/><path d="M3 12A2 2 0 0 1 5 10.8h14a2 2 0 0 1 2 2v4.7A2.5 2.5 0 0 1 18.5 20h-13A2.5 2.5 0 0 1 3 17.5z" fill="url(#gF)" stroke="rgba(255,255,255,.35)" stroke-width="1"/></svg>`;
/* does a folder hold anything? (listed lazily, 3 at a time, remembered) — drives the "full folder" icon in lists and the sidebar */
const fullVal = new Map(), fullWait = new Map(), fullQ = []; let fullBusy = 0;
function dirFull(key, loc, path) {
  if (!fullWait.has(key)) fullWait.set(key, new Promise(res => { fullQ.push({ key, loc, path, res }); pumpFull(); }));
  return fullWait.get(key);
}
function pumpFull() {
  while (fullBusy < 3 && fullQ.length) {
    const j = fullQ.shift(); fullBusy++;
    call('list_dir', { location: j.loc, path: j.path }).then(es => es.length > 0, () => false)
      .then(v => { fullVal.set(j.key, v); j.res(v); }).finally(() => { fullBusy--; pumpFull(); });
  }
}
/* the Recycle Bin: Windows' own shape and its trick for telling empty from full at a glance (the lid sits flat,
   or ajar with a pale paper mound bulging out), painted in this app's soft metal-gradient finish instead of
   Windows' flat colour. One icon, reused everywhere the bin shows up. */
const recycleBinIc = full => `<svg class="ico sm" viewBox="0 0 24 24" style="fill:none;stroke:none">
  <defs><linearGradient id="gBin" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#dfe3ea"/><stop offset=".5" stop-color="#a8aeba"/><stop offset="1" stop-color="#848b99"/></linearGradient></defs>
  <path d="M6.3 9h11.4l-1.1 10.8a1.6 1.6 0 0 1-1.6 1.4H9a1.6 1.6 0 0 1-1.6-1.4z" fill="url(#gBin)" stroke="rgba(255,255,255,.4)" stroke-width=".7"/>
  <path d="M9.3 11.3v7.8M12 11.3v7.8M14.7 11.3v7.8" stroke="rgba(255,255,255,.3)" stroke-width=".7"/>
  ${full ? '<path d="M8 7.8c.8-1.6 3.1-2.3 4.6-1.6 1.4.6 2.8-.1 3.6 1.2.6 1 .2 2-.9 2.1-2.6.3-5.8.1-7-.4-.6-.3-.7-.8-.3-1.3z" fill="#f5f1e4" stroke="#d8d2bd" stroke-width=".4"/>' : ''}
  <rect x="4.7" y="7.2" width="14.6" height="2" rx="1" fill="url(#gBin)" stroke="rgba(255,255,255,.4)" stroke-width=".5"${full ? ' transform="rotate(-11 6 8)"' : ''}/>
  <rect x="9.7" y="4.8" width="4.6" height="1.6" rx=".8" fill="#a8aeba"${full ? ' transform="rotate(-11 6 8)"' : ''}/>
</svg>`;
const diskIc = k => `<svg class="ico sm diskc ${k === 'apfs' ? 'apfs' : ''}" viewBox="0 0 24 24">${P.drive}</svg>`;
$$('[data-i]').forEach(e => e.insertAdjacentHTML('afterbegin', ic(e.dataset.i, 'sm')));

const fmt = n => n >= GB ? (n / GB).toFixed(n >= 10 * GB ? 1 : 2) + ' GB' : n >= MB ? (n / MB).toFixed(n >= 10 * MB ? 0 : 1) + ' MB' : n >= KB ? Math.round(n / KB) + ' KB' : n + ' B';
const fmtDate = s => s ? new Date(s * 1000).toLocaleDateString(undefined, { day: 'numeric', month: 'short', year: 'numeric' }) : '';
const kindOf = e => e.is_dir ? 'File folder' : (e.name.includes('.') && !e.name.startsWith('.') ? e.name.split('.').pop().toUpperCase() + ' file' : 'File');
const pstr = p => p.join('/');

/* ---------- state ---------- */
const S = {
  locs: [], view: { loc: null, path: [] }, entries: [], sel: new Set(), last: null, hist: [], hi: -1, clip: null,
  rw: 'ro', jobs: new Map(), kids: new Map(), expanded: new Set(), filter: '', info: { admin: false, winfsp: false, mount_supported: false },
  settings: {}, drag: null, loadErr: null,
  sMode: QUICK ? 'all' : 'disk', q: '', results: null, rs: new Set(), idx: new Map(), grid: false, previews: true
};
const loc = id => S.locs.find(l => l.id === id);
const locLabel = (id, path) => (loc(id)?.label || id) + (path.length ? ' › ' + path.join(' › ') : '');
/* a cloud account's logo (cloud.js), or a plain drive icon until that file has loaded */
const cloudIc = l => typeof clLogo === 'function' ? clLogo(l.provider || 'crypt', 'xs') : diskIc('cloud');
const isApfs = id => loc(id)?.kind === 'apfs';
const isCloudLoc = id => loc(id)?.kind === 'cloud';
const isVeraLoc = id => loc(id)?.kind === 'vera';
const isPngstore = id => loc(id)?.kind === 'pngstore';
const isSwarm = id => loc(id)?.kind === 'swarm';
const isRemoteLoc = id => isCloudLoc(id) || isPngstore(id) || isSwarm(id);
const canRename = () => isPc(S.view.loc) || isRemoteLoc(S.view.loc) || (isVeraLoc(S.view.loc) && !!loc(S.view.loc)?.writable);

function toast(t) { const e = $('#toast'); e.textContent = t; e.classList.add('show'); clearTimeout(toast.h); toast.h = setTimeout(() => e.classList.remove('show'), 3200); }
const errText = e => (e && e.message) ? e.message : String(e);
const fail = e => { console.error(e); toast(errText(e)); };

/* ---------- locations / connections ---------- */
async function refreshLocations() {
  S.locs = await call('list_locations');
  S.quick = await call('quick_access').catch(() => []);
  S.recycleBin = await call('recycle_bin_status').catch(() => null);
  if (!QUICK && (!S.view.loc || !loc(S.view.loc))) {
    // start in the user's home folder (falls back to the first drive's root)
    const h = (S.info.home || '').split(String.fromCharCode(92)).join('/'), m = h.match(/^([A-Za-z]:)[/](.*)$/);
    const first = (m && S.locs.find(l => l.id === 'pc:' + m[1].toUpperCase())) || S.locs.find(l => l.kind === 'pc');
    if (first) {
      const path = m && first.id === 'pc:' + m[1].toUpperCase() ? m[2].split('/').filter(Boolean) : [];
      S.view = { loc: first.id, path }; S.hist = [{ loc: first.id, path }]; S.hi = 0;
      await loadDir();
    }
  }
  renderTree(); renderStatus();
}

async function ensureConnected(id) {
  const l = loc(id);
  if (!l || l.kind === 'pc' || l.kind === 'cloud' || l.kind === 'pngstore' || l.kind === 'swarm' || l.connected) return true;
  if (l.kind === 'vera') { window.openVera?.(id.slice(5)); return false; }
  try {
    const msg = await call('connect', { location: id, writable: S.rw === 'rw' });
    if (msg) toast(msg);
    S.locs = await call('list_locations');
    return true;
  } catch (e) {
    if (e.kind === 'NeedsAdmin') {
      confirmDlg('Administrator rights needed', 'Reading a Mac disk directly needs administrator rights. Restart the app as Administrator? (Windows will ask for permission.)', 'Restart as Administrator', () => call('relaunch_admin').catch(fail));
    } else fail(e);
    return false;
  }
}

/* ---------- navigation ---------- */
async function loadDir() {
  S.loadErr = null;
  try { S.entries = await call('list_dir', { location: S.view.loc, path: pstr(S.view.path) }); }
  catch (e) { S.entries = []; S.loadErr = e; if (e.kind !== 'NotConnected') toast(errText(e)); }
}

async function go(id, path, push = true) {
  S.recycleView = false; // the Recycle Bin is its own view; any real navigation leaves it
  if (!(await ensureConnected(id))) return;
  S.view = { loc: id, path: [...path] }; S.sel.clear(); S.last = null; S.filter = ''; S.q = ''; S.results = null; S.rs.clear(); $('#search').value = '';
  kbCursor = kbAnchor = null; // a new folder's rows have nothing to do with wherever the arrow keys were
  if (push) { S.hist = S.hist.slice(0, S.hi + 1); S.hist.push({ loc: id, path: [...path] }); S.hi = S.hist.length - 1; }
  await loadDir(); renderAll();
}
/* ---------- Recycle Bin: Block's own list, no hand-off to Explorer ---------- */
async function openRecycleBin() {
  S.recycleView = true; S.sel.clear(); S.recSel = new Set(); S.recLast = null; renderTree(); renderAll();
  try { S.recycleItems = await call('list_recycle_bin'); } catch (e) { S.recycleItems = null; S.recycleErr = errText(e); }
  renderList();
}
async function recycleAction(item, verb) {
  const run = async () => {
    try {
      await call(verb === 'undelete' ? 'recycle_bin_restore' : 'recycle_bin_delete', { name: item.name, original: item.original, deleted: item.deleted });
    } catch (e) { fail(e); }
    S.recycleBin = await call('recycle_bin_status').catch(() => S.recycleBin);
    renderTree();
    if (S.recycleView) openRecycleBin();
  };
  if (verb === 'undelete') return run();
  confirmDlg('Delete "' + item.name + '" forever?', 'This item is already in the Recycle Bin - deleting it here cannot be undone.', 'Delete forever', run);
}
/* The column header is its own strip above the scroller, so a row can never slide underneath it. Both tables use
   fixed layout and the same <colgroup> (0 = take the remaining width), which keeps header and rows aligned. */
function syncHead() { const L = $('#list'), H = $('#lhead'); if (H) H.style.paddingRight = (10 + L.offsetWidth - L.clientWidth) + 'px'; }
function splitHead(widths) {
  const L = $('#list'), H = $('#lhead'), t = L.querySelector('table');
  if (!H) return;
  if (!t || !widths || !t.querySelector('thead')) { H.style.display = 'none'; H.innerHTML = ''; return; }
  const cg = '<colgroup>' + widths.map(w => w ? `<col style="width:${w}px">` : '<col>').join('') + '</colgroup>';
  t.classList.add('fx'); t.insertAdjacentHTML('afterbegin', cg);
  H.innerHTML = `<table class="fx">${cg}</table>`;
  H.firstChild.appendChild(t.querySelector('thead'));
  H.style.display = 'block'; syncHead();
}
new ResizeObserver(syncHead).observe($('#list'));
function renderRecycleList() {
  const items = S.recycleItems;
  let empty = '';
  if (!items) empty = `<div class="msg">${esc(S.recycleErr || 'Could not read the Recycle Bin.')}</div>`;
  else if (!items.length) empty = `<div class="empty">The Recycle Bin is empty.</div>`;
  const actions = i => `<button class="btn sm" data-act="undelete" data-ri="${i}">Restore</button> <button class="btn sm danger" data-act="delete" data-ri="${i}">Delete forever</button>`;
  if (S.grid) {
    const tiles = (items || []).map((it, i) => `<div class="row tile" data-ri="${i}" title="${esc(it.name)}">
      <span class="th ri-pic pic" data-ri="${i}">${it.is_dir ? folderIc() : fileIc()}</span><span class="cap">${esc(it.name)}</span></div>`).join('');
    $('#list').innerHTML = (items && items.length ? `<div class="grid">${tiles}</div>` : '') + empty;
  } else {
    const rows = (items || []).map((it, i) => `<tr class="row" data-ri="${i}">
      <td class="n"><span class="nm"><span class="th ri-pic" data-ri="${i}">${it.is_dir ? folderIc() : fileIc()}</span>${esc(it.name)}</span></td>
      <td class="m">${esc(it.original || '')}</td><td class="m">${fmtDate(it.deleted ? it.deleted / 1000 : null)}</td>
      <td class="s" style="text-align:right">${actions(i)}</td></tr>`).join('');
    $('#list').innerHTML = (items && items.length ? `<table><thead><tr><th>Name</th><th>Original location</th><th>Date deleted</th><th></th></tr></thead><tbody>${rows}</tbody></table>` : '') + empty;
  }
  splitHead(!S.grid && items && items.length ? [0, 260, 150, 230] : null);
  $$('#list [data-act]').forEach(b => b.onclick = e => { e.stopPropagation(); recycleAction(items[+b.dataset.ri], b.dataset.act); });
  /* selection is a class flip only: a re-render would rebuild every row and restart the thumbnail loads (the flicker) */
  S.recSel = new Set([...(S.recSel || [])].filter(i => i < (items || []).length));
  const paint = () => $$('#list .row[data-ri]').forEach(r => r.classList.toggle('sel', S.recSel.has(+r.dataset.ri)));
  $$('#list .row[data-ri]').forEach(r => r.onclick = e => {
    const i = +r.dataset.ri;
    if (e.ctrlKey || e.metaKey) { S.recSel.has(i) ? S.recSel.delete(i) : S.recSel.add(i); }
    else if (e.shiftKey && S.recLast != null) { const a = Math.min(S.recLast, i), b = Math.max(S.recLast, i); S.recSel = new Set(Array.from({ length: b - a + 1 }, (_, k) => a + k)); }
    else S.recSel = new Set([i]);
    S.recLast = i; paint(); renderStatus();
  });
  paint();
  watchRecycleThumbs(items || []);
}
/* arrow keys in the Recycle Bin: its rows are keyed by index (data-ri), not by name */
let recAnchor = null;
function recycleMoveSel(delta, extend) {
  const rows = $$('#list .row[data-ri]'); if (!rows.length) return;
  const sel = [...(S.recSel || [])], cur = S.recLast != null ? S.recLast : (sel.length ? sel[sel.length - 1] : -1);
  const next = cur < 0 ? (delta > 0 ? 0 : rows.length - 1) : Math.min(rows.length - 1, Math.max(0, cur + delta));
  if (extend) {
    if (recAnchor == null) recAnchor = cur < 0 ? next : cur;
    const a = Math.min(recAnchor, next), b = Math.max(recAnchor, next);
    S.recSel = new Set(Array.from({ length: b - a + 1 }, (_, k) => a + k));
  } else { recAnchor = null; S.recSel = new Set([next]); }
  S.recLast = next;
  rows.forEach(r => r.classList.toggle('sel', S.recSel.has(+r.dataset.ri)));
  renderStatus();
  rows[next].scrollIntoView({ block: 'nearest' });
}
function recycleSelectAll() {
  S.recSel = new Set((S.recycleItems || []).map((_, i) => i));
  $$('#list .row[data-ri]').forEach(r => r.classList.add('sel'));
  renderStatus();
}
function watchRecycleThumbs(items) {
  const io = new IntersectionObserver((entries, obs) => {
    entries.forEach(async e => {
      if (!e.isIntersecting) return;
      obs.unobserve(e.target);
      const it = items[+e.target.dataset.ri];
      if (!it) return;
      try {
        const blob = await rgbaBlob(await call('recycle_item_thumbnail', { name: it.name, original: it.original, deleted: it.deleted }));
        e.target.innerHTML = icoImg(URL.createObjectURL(blob));
      } catch { /* no thumbnail for this item: keep the generic icon */ }
    });
  }, { root: $('#list') });
  $$('#list .ri-pic').forEach(el => io.observe(el));
}
$('#back').onclick = () => { if (S.hi > 0) { S.hi--; go(S.hist[S.hi].loc, S.hist[S.hi].path, false); } };
$('#fwd').onclick = () => { if (S.hi < S.hist.length - 1) { S.hi++; go(S.hist[S.hi].loc, S.hist[S.hi].path, false); } };
$('#up').onclick = () => { if (S.view.path.length) go(S.view.loc, S.view.path.slice(0, -1)); };
/* ---------- search: this folder (filter), this disk / all disks (instant, from the disk's index) ---------- */
const SCOPES = { folder: 'This folder', disk: 'This disk', pc: 'PC drives', all: 'Everywhere' };
const PLACEHOLDERS = { folder: 'Search this folder', disk: 'Search this disk', pc: 'Search all PC drives', all: 'Search everywhere (PC and Mac disks)' };
/* "This disk" needs an index for the disk being viewed; without one it falls back to filtering the folder */
const effScope = () => (S.sMode === 'disk' && !S.idx.has(S.view.loc)) ? 'folder' : S.sMode;
const multiScope = () => effScope() === 'pc' || effScope() === 'all';
function syncScope() {
  const sc = effScope();
  $('#scope').textContent = SCOPES[sc];
  $('#search').placeholder = PLACEHOLDERS[sc];
}
$('#scope').onclick = () => {
  const order = QUICK ? ['all', 'pc'] : ['folder', 'disk', 'pc', 'all'], cur = effScope();
  S.sMode = order[(order.indexOf(cur) + 1) % order.length]; syncScope(); onSearchInput();
};
function onSearchInput() {
  const v = $('#search').value;
  if (effScope() === 'folder') { S.filter = v.toLowerCase(); S.q = ''; S.results = null; renderList(); }
  else { S.filter = ''; S.q = v; clearTimeout(runSearch.h); runSearch.h = setTimeout(runSearch, 30); }
}
$('#search').oninput = onSearchInput;
/* Results are virtual: every row is 32px tall plus 2px spacing, so only the rows around the viewport exist in the DOM
   and 5000 results scroll as smoothly as 50. */
let RES_LIMIT = 5000; // Settings > General
let ROW = 34; // measured from two rendered rows below: at 125% zoom the 2px spacing rounds, so the pitch is not exactly 34
const sortOf = () => S.sort || (S.sort = { key: 'rank', desc: false });
/* a content: search runs in the background: stop the one that is running (a new search or an empty box) */
function stopContent() { if (S.contentJob) call('cancel', { job: S.contentJob }).catch(() => { }); S.contentJob = null; S.contentProg = null; }
async function runSearch() {
  const raw = S.q;
  stopContent();
  if (!raw.trim()) { S.results = null; S.total = 0; S.err = null; S.rs.clear(); renderList(); return; }
  try {
    const sc = effScope(), so = sortOf();
    const r = await call('search_page', { location: sc === 'disk' ? S.view.loc : sc === 'pc' ? '@pc' : null, query: effQuery(raw), sort: so.key, desc: so.desc, limit: RES_LIMIT });
    if (raw !== S.q) { if (r.content_job) call('cancel', { job: r.content_job }).catch(() => { }); return; }
    S.err = r.error || null;
    if (r.content_job) { S.contentJob = r.content_job; S.contentProg = { scanned: 0, total: r.total, matches: 0, done: false }; S.results = []; S.total = 0; S.rs = new Set(); }
    else { S.results = r.hits; S.total = r.total; S.rs = new Set(r.hits.length ? [0] : []); }
  } catch (e) { return fail(e); }
  renderResults(true);
  noteRecent(raw);
}
/* the name with the matched characters in <mark> (the server sends the ranges) */
const hl = h => {
  const r = h.ranges; if (!r || !r.length) return esc(h.name);
  const cs = Array.from(h.name); let out = '', at = 0;
  for (const [a, b] of r) { out += esc(cs.slice(at, a).join('')) + '<mark>' + esc(cs.slice(a, b).join('')) + '</mark>'; at = b; }
  return out + esc(cs.slice(at).join(''));
};
$('#search').onkeydown = e => {
  if (e.key === 'Escape') { e.target.value = ''; onSearchInput(); e.target.blur(); }
  else if (S.results && (e.key === 'ArrowDown' || e.key === 'ArrowUp')) {
    e.preventDefault();
    const cur = S.rs.size ? Math.max(...S.rs) : -1, n = Math.min(S.results.length - 1, Math.max(0, cur + (e.key === 'ArrowDown' ? 1 : -1)));
    S.rs = new Set([n]); ensureResultVisible(n);
  } else if (e.key === 'Enter' && S.results && S.results.length) reveal(S.results[S.rs.size ? Math.min(...S.rs) : 0]);
};
document.addEventListener('keydown', e => { if ((e.ctrlKey || e.metaKey) && (e.key === 'k' || e.key === 'f')) { e.preventDefault(); $('#search').focus(); $('#search').select(); } });
const hitDir = h => h.path.split('/').slice(0, -1);
/* open the folder that holds a result, with it selected (a folder result opens itself) */
async function reveal(h) {
  const parts = h.path.split('/');
  if (h.is_dir) { await go(h.location, parts); return; }
  await go(h.location, parts.slice(0, -1));
  S.sel = new Set([h.name]); S.last = h.name; renderList();
  $('#list .sel')?.scrollIntoView({ block: 'nearest' });
}
function renderIndexChip() {
  const el = $('#stIndex');
  if (S.recycleView) { el.textContent = ''; el.classList.remove('busy'); return; }
  const st = S.idx.get(S.view.loc);
  if (!st) { el.textContent = ''; el.classList.remove('busy'); return; }
  const n = (st.count || 0).toLocaleString();
  el.textContent = st.state === 'building' ? `Indexing… ${n} files` : st.state === 'stale' ? `Updating the search index… ${n} files` : st.state === 'ready' ? `Search ready · ${n} files` : st.state === 'error' ? 'Search index failed: ' + st.message : '';
  el.classList.toggle('busy', st.state === 'building' || st.state === 'stale');
}
function updateResultsStatus() {
  const cp = S.contentProg;
  if (cp) {
    $('#stItems').textContent = cp.done ? `${cp.matches.toLocaleString()} file${cp.matches === 1 ? '' : 's'} contain${cp.matches === 1 ? 's' : ''} it · looked inside ${cp.scanned.toLocaleString()}` : `Looking inside files… ${cp.scanned.toLocaleString()} of ${cp.total.toLocaleString()} · ${cp.matches.toLocaleString()} found`;
    return;
  }
  const n = S.results ? S.results.length : 0, t = S.total || n;
  $('#stItems').textContent = `${t.toLocaleString()} result${t === 1 ? '' : 's'}` + (n < t ? ` · showing the first ${n.toLocaleString()}` : '') + (S.rs.size > 1 ? ` · ${S.rs.size} selected` : '');
}
function ensureResultVisible(n) {
  const L = $('#list');
  if (n * ROW < L.scrollTop) L.scrollTop = n * ROW;
  else if ((n + 1) * ROW > L.scrollTop + L.clientHeight) L.scrollTop = (n + 1) * ROW - L.clientHeight;
  drawResults(); updateResultsStatus();
}
/* only the rows around the viewport are in the DOM; spacer rows stand in for the rest */
function drawResults(top) {
  const L = $('#list'), tb = $('#list tbody.rs'), hs = S.results;
  if (!tb || !hs) return;
  if (top == null) top = L.scrollTop;
  const hh = 0 /* the header lives outside the scroller */, vh = L.clientHeight || 600;
  const first = Math.max(0, Math.floor((top - hh) / ROW) - 10), last = Math.min(hs.length, Math.ceil((top + vh - hh) / ROW) + 10);
  const all = multiScope();
  const where = h => { const p = hitDir(h), root = all ? (loc(h.location)?.label || h.location) : ''; return [root, ...p].filter(Boolean).join(' › ') || (loc(h.location)?.label || ''); };
  const sp = n => n > 0 ? `<tr class="sp" style="height:${n}px"><td colspan="4" style="padding:0;border:0"></td></tr>` : '';
  let html = sp(first * ROW);
  for (let i = first; i < last; i++) {
    const h = hs[i], w = where(h);
    html += `<tr class="row ${S.rs.has(i) ? 'sel' : ''}" draggable="true" data-i="${i}"><td class="n"><span class="nm">${thumbSpan('th', h, h.location, hitDir(h))}${hl(h)}</span></td><td class="w" title="${esc(w)}">${esc(w)}</td><td class="m">${fmtDate(h.mtime)}</td><td class="s">${h.is_dir && !h.size ? '' : fmt(h.size)}</td></tr>`;
  }
  tb.innerHTML = html + sp((hs.length - last) * ROW);
  const rows = tb.querySelectorAll('tr.row');
  if (rows.length > 1) {
    const p = rows[1].getBoundingClientRect().top - rows[0].getBoundingClientRect().top;
    if (p > 20 && Math.abs(p - ROW) > 0.05) { ROW = p; return drawResults(top); }
  }
  watchThumbs();
}
function renderResults(reset) {
  const hs = S.results, all = multiScope(), L = $('#list'), prev = reset ? 0 : L.scrollTop;
  const st = S.idx.get(S.view.loc);
  let empty = '';
  const cp = S.contentProg;
  if (S.err) empty = `<div class="empty err">${esc(S.err)}</div>`;
  else if (!hs.length && cp) empty = `<div class="empty">${cp.done ? 'No file contains that text.' : `Looking inside ${cp.total.toLocaleString()} files…`}</div>`;
  else if (!hs.length) {
    const busy = [...S.idx.values()].filter(x => (x.state === 'building' || x.state === 'stale') && (all ? effScope() === 'all' || x.location.startsWith('pc:') : x === st));
    const files = busy.reduce((a, x) => a + (x.count || 0), 0).toLocaleString();
    empty = `<div class="empty">${!all && !st ? 'This disk has no search index yet.' : !all && busy.length ? `Still indexing this disk (${files} files so far). Results appear as soon as it finishes.` : all && busy.length ? `Still indexing ${busy.length} drive${busy.length > 1 ? 's' : ''} (${files} files so far). Results appear as soon as they finish.` : 'No matches.'}</div>`;
  }
  const so = sortOf(), th = (k, label, style = '') => `<th data-s="${k}" title="Sort by ${label.toLowerCase()}" style="cursor:pointer;${style}">${label}${so.key === k ? (so.desc ? ' ▼' : ' ▲') : ''}</th>`;
  L.innerHTML = `<table class="res"><thead><tr>${th('name', 'Name')}${th('path', 'Folder')}${th('date', 'Date modified')}${th('size', 'Size', 'text-align:right')}</tr></thead><tbody class="rs"></tbody></table>` + empty;
  splitHead([0, 260, 150, 100]);
  drawResults(prev); L.scrollTop = prev;
  updateResultsStatus();
  /* a header click cycles ascending, descending, back to relevance */
  $$('#lhead th[data-s]').forEach(h => h.onclick = () => {
    const k = h.dataset.s;
    S.sort = so.key !== k ? { key: k, desc: false } : !so.desc ? { key: k, desc: true } : { key: 'rank', desc: false };
    runSearch();
  });
  const tb = $('#list tbody.rs'), rowOf = e => { const r = e.target.closest('tr.row'); return r ? { i: +r.dataset.i, h: hs[+r.dataset.i] } : null; };
  tb.onclick = e => {
    const r = rowOf(e); if (!r) return;
    if (e.ctrlKey || e.metaKey) { S.rs.has(r.i) ? S.rs.delete(r.i) : S.rs.add(r.i); } else S.rs = new Set([r.i]);
    drawResults(); updateResultsStatus();
  };
  tb.ondblclick = e => { const r = rowOf(e); if (r) QUICK ? quickOpen(r.h) : reveal(r.h); };
  tb.oncontextmenu = e => {
    const r = rowOf(e); if (!r) return;
    e.preventDefault(); if (!S.rs.has(r.i)) { S.rs = new Set([r.i]); drawResults(); updateResultsStatus(); }
    if (QUICK) return quickMenu(e, r.h);
    const m = $('#ctx');
    m.innerHTML = '<div data-a="copy">Copy</div><div data-a="show">Show in folder</div>';
    m.style.display = 'block'; m.style.left = Math.min(e.clientX, innerWidth - 240) + 'px'; m.style.top = Math.min(e.clientY, innerHeight - 120) + 'px';
    m.onclick = ev => { const a = ev.target.dataset.a; m.style.display = 'none'; if (a === 'copy') doCopy(); else if (a === 'show') reveal(r.h); };
  };
  tb.ondragstart = e => {
    const r = rowOf(e); if (!r) return;
    if (!S.rs.has(r.i)) { S.rs = new Set([r.i]); }
    const sel = [...S.rs].map(k => hs[k]), d0 = sel[0], same = sel.filter(x => x.location === d0.location && pstr(hitDir(x)) === pstr(hitDir(d0)));
    S.drag = { loc: d0.location, path: hitDir(d0), names: same.map(x => x.name) };
    const g = $('#ghost'); g.textContent = same.length > 1 ? same.length + ' items' : d0.name;
    e.dataTransfer.setDragImage(g, -8, -8); e.dataTransfer.setData('text/plain', d0.name); e.dataTransfer.effectAllowed = 'copy';
  };
  tb.ondragend = () => { $('#tip').style.display = 'none'; S.drag = null; };
}
$('#list').addEventListener('scroll', () => { if (S.results && $('#list tbody.rs')) { cancelAnimationFrame(S.raf); S.raf = requestAnimationFrame(() => drawResults()); } });
window.addEventListener('resize', () => { if (S.results && $('#list tbody.rs')) drawResults(); });

/* ---------- sidebar tree (folders load lazily) ---------- */
const kidKey = (id, path) => id + '|' + pstr(path);
async function loadKids(id, path) {
  const k = kidKey(id, path);
  if (S.kids.has(k)) return;
  S.kids.set(k, []);
  try { const es = await call('list_dir', { location: id, path: pstr(path) }); fullVal.set('s:' + k, es.length > 0); S.kids.set(k, es.filter(e => e.is_dir).map(e => e.name)); }
  catch (e) { S.kids.delete(k); return; }
  renderTree();
}
let treeT = 0;
const scheduleTree = () => { clearTimeout(treeT); treeT = setTimeout(renderTree, 60); };
function treeRows(id, path, depth, out) {
  const kids = S.kids.get(kidKey(id, path)) || [];
  kids.slice().sort((a, b) => a.localeCompare(b)).forEach(n => {
    const p = [...path, n], key = [id, ...p].join('/'), open = S.expanded.has(key), fk = 's:' + kidKey(id, p), fv = fullVal.get(fk);
    if (fv === undefined) dirFull(fk, id, pstr(p)).then(v => { if (v) scheduleTree(); });
    out.push({ id, path: p, depth, label: n, key, open, hasKids: true, icon: fv ? folderFullIc() : folderIc() });
    if (open) { loadKids(id, p); treeRows(id, p, depth + 1, out); }
  });
}
function renderTree() {
  const rows = [];
  const section = (title, kinds) => {
    const kindArr = Array.isArray(kinds) ? kinds : [kinds];
    const ls = S.locs.filter(l => kindArr.includes(l.kind));
    if (!ls.length && (kindArr.includes('pc') || kindArr.includes('cloud'))) return;
    rows.push({ h: title });
    ls.forEach(l => {
      const live = l.kind === 'pc' || l.kind === 'cloud' || l.kind === 'pngstore' || l.kind === 'swarm' || l.connected;
      const open = S.expanded.has(l.id) && live;
      const dot = (l.kind === 'cloud' || l.kind === 'pngstore' || l.kind === 'swarm') ? `<span class="loc-dot loc-dot-${l.kind}"></span>` : '';
      const icon = l.kind === 'cloud' ? cloudIc(l) : diskIc(l.kind);
      const free = (l.kind === 'cloud' || l.kind === 'pngstore' || l.kind === 'swarm') ? '' : l.kind === 'vera' && !l.connected ? 'locked' : l.free != null ? fmt(l.free) + ' free' : (l.needs_admin ? 'needs admin' : 'not opened');
      rows.push({ rm: l.id.startsWith('img:') || l.id.startsWith('vera:'), id: l.id, path: [], depth: 0, label: l.label, key: l.id, hasKids: live, open, icon, dot, free, kind: l.kind, dim: (l.kind === 'apfs' || l.kind === 'vera') && !l.connected });
      if (open) { loadKids(l.id, []); treeRows(l.id, [], 1, rows); }
    });
    if (kindArr.includes('apfs')) rows.push({ addImg: true });
    if (kindArr.includes('vera')) rows.push({ addVera: true }, { newVera: true });
  };
  // the Recycle Bin, above everything else — Block has no view of its own for it, so this just opens Explorer's
  if (S.recycleBin) rows.push({ recycleBin: true, full: S.recycleBin.count > 0, count: S.recycleBin.count });
  /* Explorer's top group: cloud folders (MEGA, OneDrive...) first, then Desktop, Downloads... */
  const qo = quickOpts();
  const quick = !qo.on ? [] : (S.quick || []).filter(q => S.locs.some(l => l.id === q.location) && (q.kind === 'cloud' ? qo.cloud : qo.folders));
  if (quick.length) {
    rows.push({ h: 'Quick access' });
    quick.forEach(q => {
      const key = 'qa:' + [q.location, ...q.path].join('/'), open = S.expanded.has(key);
      const qk = 's:' + kidKey(q.location, q.path), qv = fullVal.get(qk);
      if (qv === undefined) dirFull(qk, q.location, pstr(q.path)).then(v => { if (v) scheduleTree(); });
      rows.push({ id: q.location, path: q.path, depth: 0, label: q.label, key, open, hasKids: true, icon: q.kind !== 'cloud' && qv ? folderFullIc() : q.icon ? shellIcon(q.icon).replace('class="ico"', 'class="ico sm"') || folderIc() : folderIc() });
      if (open) { loadKids(q.location, q.path); treeRows(q.location, q.path, 1, rows); }
    });
  }
  section('This PC', 'pc'); section('Mac-formatted disks', 'apfs'); section('Cloud', ['cloud', 'pngstore', 'swarm']); section('Vaults', 'vera');
  $('#side').innerHTML = rows.map(r => r.h ? `<h4>${r.h}</h4>` : r.newVera ? `<div class="addrow" id="newVera" title="Make a new encrypted volume, or a hidden one"><span>＋</span>Create vault…</div>` : r.addVera ? `<div class="addrow" id="addVera" title="Open a vault file with its password"><span>＋</span>Open vault…</div>` : r.addImg ? `<div class="addrow" id="addImg" title="Add a disk image file (.img, .dmg) to the list of Mac disks"><span>＋</span>Add disk image…</div>` : r.note ? `<div class="msg" style="padding:10px 12px;text-align:left;font-size:12px">${esc(r.note)}</div>` :
    r.recycleBin ? `<div class="tn" id="sideRecycle"><span class="car"></span>${recycleBinIc(r.full)}<span class="lbl">Recycle bin</span>${r.full ? `<span class="free">${r.count.toLocaleString()} item${r.count === 1 ? '' : 's'}</span>` : ''}</div>` :
    `<div class="tn ${r.kind === 'apfs' ? 'apfs' : ''} ${r.dim ? 'dim' : ''} ${S.view.loc === r.id && pstr(S.view.path) === pstr(r.path) ? 'cur' : ''}" style="padding-left:${8 + r.depth * 15}px" data-id="${esc(r.id)}" data-path="${esc(pstr(r.path))}" data-key="${esc(r.key)}">
     <span class="car${r.open ? ' open' : ''}">${r.hasKids ? ic('right', 'sm') : ''}</span>${r.icon}<span class="lbl">${esc(r.label)}</span>${r.dot || ''}${r.free ? `<span class="free">${esc(r.free)}</span>` : ''}${r.rm ? '<span class="rm" title="Remove this image from the list">×</span>' : ''}</div>`).join('');
  const sr = $('#sideRecycle'); if (sr) { sr.classList.toggle('cur', !!S.recycleView); sr.onclick = openRecycleBin; }
  const ai = $('#addImg'); if (ai) ai.onclick = addImage;
  const av = $('#addVera'); if (av) av.onclick = () => window.addVeraVolume?.();
  const nv = $('#newVera'); if (nv) nv.onclick = () => window.openVeraCreate?.();
  $$('#side .tn').forEach(el => {
    if (!el.dataset.id) return; // the Recycle Bin row: no location to go to, its own click handler is set above
    const id = el.dataset.id, path = el.dataset.path ? el.dataset.path.split('/') : [], key = el.dataset.key;
    el.querySelector('.car').onclick = async e => {
      e.stopPropagation();
      if (!(await ensureConnected(id))) return;
      S.expanded.has(key) ? S.expanded.delete(key) : S.expanded.add(key); renderTree();
    };
    el.onclick = () => go(id, path);
    const rmb = el.querySelector('.rm');
    if (rmb) rmb.onclick = async e => {
      e.stopPropagation();
      try {
        if (id.startsWith('vera:') && loc(id)?.connected) await call('disconnect', { location: id });
        else await call(id.startsWith('vera:') ? 'vera_forget' : 'forget_image', { path: id.slice(id.startsWith('vera:') ? 5 : 4) });
        S.locs = await call('list_locations');
        if (S.view.loc === id) { const pc = S.locs.find(l => l.kind === 'pc'); if (pc) await go(pc.id, []); }
        renderAll();
      } catch (err) { fail(err); }
    };
    dropTarget(el, () => ({ loc: id, path }), 'drop', () => {
      clearTimeout(dropTarget.h);
      dropTarget.h = setTimeout(() => { if (!S.expanded.has(key) && S.drag) { S.expanded.add(key); renderTree(); } }, 700);
    });
  });
}

/* ---------- thumbnails and file-type icons ----------
   Pictures the browser can decode are decoded here from the file bytes. Everything else Explorer can preview
   (HEIC, PDF, video, Office...) comes from the Windows shell, and any file without a thumbnail gets its
   Explorer file-type icon. Results are cached in IndexedDB, so a disk file is read once. */
const IMG_EXT = new Set(['jpg', 'jpeg', 'png', 'gif', 'webp', 'bmp', 'avif', 'ico']);
const SHELL_EXT = new Set('heic heif hif tif tiff jxl dng cr2 cr3 nef arw orf rw2 raf psd pdf mp4 m4v mov mkv avi wmv webm mpg mpeg 3gp mts m2ts docx xlsx pptx doc xls ppt odt ods odp mp3 m4a flac'.split(' '));
/* colour for a folder-preview badge card, by file type; nothing recognised falls back to the neutral grey, with
   the file's own extension as the label (rather than a generic "?") */
const KIND_COLOR = { pdf: '#e5484d', doc: '#2b579a', docx: '#2b579a', xls: '#1f7244', xlsx: '#1f7244', ppt: '#c6410a', pptx: '#c6410a',
  zip: '#8a8f9c', '7z': '#8a8f9c', rar: '#8a8f9c',
  mp4: '#7b4fe0', m4v: '#7b4fe0', mov: '#7b4fe0', mkv: '#7b4fe0', avi: '#7b4fe0', webm: '#7b4fe0', wmv: '#7b4fe0', mpg: '#7b4fe0', mpeg: '#7b4fe0',
  mp3: '#1f9e8f', m4a: '#1f9e8f', flac: '#1f9e8f', wav: '#1f9e8f', ogg: '#1f9e8f' };
const kindColor = ext => KIND_COLOR[ext] || '#6b7280';
const THUMB_PX = 192, THUMB_MAX = 32 * MB, SHELL_MAX = 96 * MB;
const extOf = n => { const i = n.lastIndexOf('.'); return i > 0 ? n.slice(i + 1).toLowerCase() : ''; };
const canThumb = e => !e.is_dir && e.size > 0 && e.size <= THUMB_MAX && IMG_EXT.has(extOf(e.name));
/* 'img' = decode in the webview, 'shell' = ask Windows, 'icon' = file-type icon only, null = folder / no extension */
const thumbKind = e => e.is_dir || !extOf(e.name) ? null : canThumb(e) ? 'img' : (SHELL_EXT.has(extOf(e.name)) && e.size > 0 && e.size <= SHELL_MAX) ? 'shell' : 'icon';
const thumbUrl = new Map(), thumbBad = new Set(), iconUrl = new Map(), iconWait = new Map();
/* a folder's own preview (Thumbnails view only): key -> the fanned-cards HTML, or null for "no files to show,
   plain folder icon". List view keeps the plain folder icon regardless (it has no room for this). */
const folderPrevHtml = new Map();
/* the 2 marks cloud keys made after previews worked there: an earlier build cached "no thumbnail" for every cloud picture */
const thumbKey = (l, dir, e) => `${l.startsWith('cloud:') ? '2|' : ''}${l}|${dir}|${e.name}|${e.mtime}|${e.size}`;
let idbP = null;
const idb = () => idbP || (idbP = new Promise(res => { try { const r = indexedDB.open('block-thumbs', 1); r.onupgradeneeded = () => r.result.createObjectStore('t'); r.onsuccess = () => res(r.result); r.onerror = () => res(null); } catch (e) { res(null); } }));
async function idbGet(k) { const d = await idb(); return d ? new Promise(res => { try { const q = d.transaction('t').objectStore('t').get(k); q.onsuccess = () => res(q.result || null); q.onerror = () => res(null); } catch (e) { res(null); } }) : null; }
async function idbPut(k, v) { const d = await idb(); if (d) try { d.transaction('t', 'readwrite').objectStore('t').put(v, k); } catch (e) { } }
/* [w u32][h u32][RGBA] from the shell -> image blob */
async function rgbaBlob(buf, type = 'image/webp') {
  const dv = new DataView(buf), w = dv.getUint32(0, true), h = dv.getUint32(4, true), c = new OffscreenCanvas(w, h);
  c.getContext('2d').putImageData(new ImageData(new Uint8ClampedArray(buf, 8, w * h * 4), w, h), 0, 0);
  return c.convertToBlob({ type, quality: 0.85 });
}
/* `force`: skip the cache and ask Windows again (the file list never does — it renders this per row, often, and
   the generic icon for a type almost never changes; Properties does, since the default app can change between
   two separate times it's opened, and that one call is cheap next to opening a whole dialog). */
function loadIcon(ext, force = false) {
  if (!force && iconUrl.has(ext)) return Promise.resolve(iconUrl.get(ext));
  if (force || !iconWait.has(ext)) {
    const old = iconUrl.get(ext);
    iconWait.set(ext, (async () => {
      try {
        const u = URL.createObjectURL(await rgbaBlob(await call('file_icon', { ext }), 'image/png'));
        iconUrl.set(ext, u);
        if (old && old !== u) URL.revokeObjectURL(old); // the refreshed icon replaces it everywhere (file list rows included)
        return u;
      } catch (e) { iconUrl.set(ext, null); return null; }
    })());
  }
  return iconWait.get(ext);
}
const icoImg = u => `<img class="fi" src="${u}" alt="" draggable="false">`;
const picImg = u => `<img src="${u}" alt="" draggable="false">`;
const thumbQ = []; let thumbBusy = 0, thumbObs = null;
/* local disk: decode is CPU/disk-bound, 2 in flight already saturates it. Remote (cloud/vault/Mac disk): each
   read is a network round trip, not CPU — more in flight overlaps that latency instead of serializing behind it. */
function pumpThumbs() {
  const cap = isPc(S.view.loc) ? 2 : 8;
  while (thumbBusy < cap && thumbQ.length) {
    const j = thumbQ.shift(); if (j.cancel) continue;
    thumbBusy++; makeThumb(j).finally(() => { thumbBusy--; pumpThumbs(); });
  }
}
/* up to 2 of a folder's own items to preview: images first (newest), then any other file (newest), then — only
   once there is no file at all — its own subfolders (newest), so a folder of folders still shows something. */
function pickPreviewFiles(entries) {
  const byNew = (a, b) => b.mtime - a.mtime;
  const files = entries.filter(x => !x.is_dir);
  const imgs = files.filter(x => IMG_EXT.has(extOf(x.name))).sort(byNew);
  const rest = files.filter(x => !IMG_EXT.has(extOf(x.name))).sort(byNew);
  const dirs = entries.filter(x => x.is_dir).sort(byNew);
  return [...imgs, ...rest, ...dirs].slice(0, 2);
}
/* one fanned card: a real (already-decoded) thumbnail for a picture, a bare mini folder (no card mat — it
   already has its own shape) for a subfolder, else a plain badge card with the file's extension — folder
   previews never fetch a shell/Office/PDF thumbnail for their own sake, only a real picture's bytes. */
function fcardHtml(pos, f, r) {
  if (f.is_dir) return `<div class="fcard ${pos} fsub" title="${esc(f.name)}">${folderIc()}</div>`;
  const ext = extOf(f.name);
  if (r.url) return `<div class="fcard ${pos}">${picImg(r.url)}</div>`;
  return `<div class="fcard ${pos} doccard" title="${esc(f.name)}${r.why ? ' — ' + esc(r.why) : ''}"><span class="ftag" style="background:${kindColor(ext)}">${esc(ext ? ext.toUpperCase() : '?')}</span></div>`;
}
async function makeFolderPreview(j) {
  try {
    const entries = await call('list_dir', { location: j.loc, path: j.path });
    const picks = pickPreviewFiles(entries);
    if (!picks.length) { folderPrevHtml.set(j.key, null); if (j.el.isConnected) j.el.innerHTML = folderIc(); return; }
    const positions = picks.length === 1 ? ['single'] : ['back', 'front'];
    const results = await Promise.all(picks.map(async f => {
      if (f.is_dir) return { url: null, why: null };
      const ext = extOf(f.name);
      if (!IMG_EXT.has(ext)) return { url: null, why: `not a picture type (.${ext || 'none'})` };
      if (f.size <= 0) return { url: null, why: 'size 0' };
      if (f.size > THUMB_MAX) return { url: null, why: `too large (${f.size} bytes, cap ${THUMB_MAX})` };
      const fpath = j.path ? `${j.path}/${f.name}` : f.name;
      const viaShell = async () => URL.createObjectURL(await rgbaBlob(await call('shell_thumb', { location: j.loc, path: fpath })));
      const viaDecode = async () => {
        const bmp = await createImageBitmap(new Blob([await call('read_bytes', { location: j.loc, path: fpath })]));
        const k = Math.min(1, THUMB_PX / Math.max(bmp.width, bmp.height)), w = Math.max(1, Math.round(bmp.width * k)), h = Math.max(1, Math.round(bmp.height * k));
        const c = new OffscreenCanvas(w, h); c.getContext('2d').drawImage(bmp, 0, 0, w, h); bmp.close();
        return URL.createObjectURL(await c.convertToBlob({ type: 'image/webp', quality: 0.8 }));
      };
      // on This PC, shell_thumb reads straight from the path — no whole file over IPC first, unlike decoding here
      const [first, second] = isPc(j.loc) ? [viaShell, viaDecode] : [viaDecode, viaShell];
      try { return { url: await first(), why: null }; }
      catch (e) {
        try { return { url: await second(), why: null }; }
        catch (e2) { return { url: null, why: errText(e2) }; }
      }
    }));
    const html = `<span class="fprev"><span class="ftab2"></span><span class="fbody2"></span><span class="fcards">${picks.map((f, i) => fcardHtml(positions[i], f, results[i])).join('')}</span></span>`;
    folderPrevHtml.set(j.key, html);
    if (j.el.isConnected) j.el.innerHTML = html;
  } catch (e) {
    folderPrevHtml.set(j.key, null); // the folder couldn't be listed (permissions, vanished...): fall back quietly
    if (j.el.isConnected) j.el.innerHTML = folderIc();
  }
}
async function makeThumb(j) {
  if (j.kind === 'folder') return makeFolderPreview(j);
  if (j.kind === 'foldchk') { const v = await dirFull(j.key, j.loc, j.path); if (v && j.el.isConnected) j.el.innerHTML = folderFullIc(); return; }
  try {
    let blob = await idbGet(j.key);
    if (blob === 'none') throw { kind: 'Unsupported' };
    if (!blob) {
      const decode = async () => {
        const bmp = await createImageBitmap(new Blob([await call('read_bytes', { location: j.loc, path: j.path })]));
        const k = Math.min(1, THUMB_PX / Math.max(bmp.width, bmp.height)), w = Math.max(1, Math.round(bmp.width * k)), h = Math.max(1, Math.round(bmp.height * k));
        const c = new OffscreenCanvas(w, h); c.getContext('2d').drawImage(bmp, 0, 0, w, h); bmp.close();
        return c.convertToBlob({ type: 'image/webp', quality: 0.8 });
      };
      if (j.kind === 'shell') blob = await rgbaBlob(await call('shell_thumb', { location: j.loc, path: j.path }));
      else if (isPc(j.loc)) {
        // on This PC, shell_thumb reads straight from the path — no whole file over IPC first, unlike decode()
        try { blob = await rgbaBlob(await call('shell_thumb', { location: j.loc, path: j.path })); }
        catch (e) { blob = await decode(); } // a type Explorer has no handler for: fall back to the browser
      } else {
        try { blob = await decode(); }
        catch (decodeErr) {
          // a "picture" extension the browser's own decoder refuses (corrupt file, an encoder quirk...): Windows'
          // own codecs are often more forgiving, same fallback already used for HEIC/PDF/video
          blob = await rgbaBlob(await call('shell_thumb', { location: j.loc, path: j.path }));
        }
      }
      idbPut(j.key, blob);
    }
    const url = URL.createObjectURL(blob); thumbUrl.set(j.key, url);
    if (j.el.isConnected) j.el.innerHTML = picImg(url);
  } catch (e) {
    thumbBad.add(j.key);
    if (!e || !e.kind || e.kind === 'Unsupported') idbPut(j.key, 'none'); // no thumbnail / undecodable: do not retry next time
    const x = extOf(j.path), u = x && await loadIcon(x);
    if (u && j.el.isConnected && !j.el.querySelector('img:not(.fi)')) j.el.innerHTML = icoImg(u);
  }
}
/* an icon slot: folder icon, the Explorer file-type icon, or (images, PDF, video...) the picture once it is ready */
function thumbSpan(cls, e, l, dir) {
  if (e.is_dir) {
    const k = thumbKey(l, pstr(dir), e);
    if (cls !== 'pic' || !S.previews) { // list view (or previews off): just the folder icon, "full" when it holds something
      const fk = 'f:' + k, v = fullVal.get(fk);
      if (v !== undefined) return `<span class="${cls}">${v ? folderFullIc() : folderIc()}</span>`;
      return `<span class="${cls} fc" data-fk="${esc(fk)}" data-fl="${esc(l)}" data-fp="${esc(pstr([...dir, e.name]))}">${folderIc()}</span>`;
    }
    if (folderPrevHtml.has(k)) { const h = folderPrevHtml.get(k); return `<span class="${cls}">${h || folderIc()}</span>`; }
    return `<span class="${cls} fp" data-fk="${esc(k)}" data-fl="${esc(l)}" data-fp="${esc(pstr([...dir, e.name]))}">${folderIc()}</span>`;
  }
  const x = extOf(e.name), kind = thumbKind(e), iu = x ? iconUrl.get(x) : null;
  const inner = iu ? icoImg(iu) : fileIc(), ie = x && iu === undefined ? ` data-ie="${esc(x)}"` : '';
  if (!kind) return `<span class="${cls}">${inner}</span>`;
  if (kind === 'icon' || !S.previews) return `<span class="${cls}"${ie}>${inner}</span>`;
  const k = thumbKey(l, pstr(dir), e), u = thumbUrl.get(k);
  if (u) return `<span class="${cls}">${picImg(u)}</span>`;
  if (thumbBad.has(k)) return `<span class="${cls}"${ie}>${inner}</span>`;
  return `<span class="${cls} tp"${ie} data-tk="${esc(k)}" data-tl="${esc(l)}" data-tp="${esc(pstr([...dir, e.name]))}" data-tx="${kind}">${inner}</span>`;
}
function watchThumbs() {
  if (thumbObs) thumbObs.disconnect();
  thumbQ.forEach(j => j.cancel = true); thumbQ.length = 0;
  $$('#list [data-ie]').forEach(el => loadIcon(el.dataset.ie).then(u => { if (u && el.isConnected && !el.querySelector('img:not(.fi)')) el.innerHTML = icoImg(u); }));
  const els = $$('#list .tp, #list .fp, #list .fc'); if (!els.length) return;
  thumbObs = new IntersectionObserver(es => es.forEach(en => {
    const el = en.target;
    if (en.isIntersecting) {
      if (!el.__j) {
        el.__j = el.classList.contains('fp') || el.classList.contains('fc') ? { key: el.dataset.fk, loc: el.dataset.fl, path: el.dataset.fp, kind: el.classList.contains('fc') ? 'foldchk' : 'folder', el } : { key: el.dataset.tk, loc: el.dataset.tl, path: el.dataset.tp, kind: el.dataset.tx, el };
        thumbQ.push(el.__j); pumpThumbs();
      }
    }
    else if (el.__j) { el.__j.cancel = true; el.__j = null; }
  }), { root: $('#list'), rootMargin: '120px' });
  els.forEach(el => thumbObs.observe(el));
}
function saveView() {
  S.settings = { ...S.settings, view: { grid: S.grid, previews: S.previews } };
  call('set_settings', { settings: S.settings }).catch(() => { });
}
function syncView() {
  $$('#viewToggle button').forEach(b => b.classList.toggle('on', (b.dataset.v === 'grid') === S.grid));
  $('#btnPrev').textContent = 'Previews: ' + (S.previews ? 'on' : 'off');
}
$$('#viewToggle button').forEach(b => b.onclick = () => { S.grid = b.dataset.v === 'grid'; saveView(); syncView(); renderList(); });
$('#btnPrev').onclick = () => { S.previews = !S.previews; saveView(); syncView(); renderList(); };

/* ---------- main list ---------- */
/* the real filesystem path of the current folder (no trailing name) — same convention as fullPath() uses for a
   file inside it, so Copy path and the address bar always agree. */
function currentPath() {
  return isPc(S.view.loc) ? S.view.loc.slice(3) + (S.view.path.length ? '\\' + S.view.path.join('\\') : '\\') : '/' + S.view.path.join('/');
}
function renderAddr() {
  if (S.recycleView) { $('#addr').innerHTML = `<span class="crumb">Recycle bin</span>`; $('#addr').onclick = null; return; }
  const parts = [{ label: 'This PC', path: null }, { label: loc(S.view.loc)?.label || '', path: [] }, ...S.view.path.map((p, i) => ({ label: p, path: S.view.path.slice(0, i + 1) }))];
  $('#addr').innerHTML = parts.map((p, i) => (i ? '<span class="sepc">›</span>' : '') + `<span class="crumb" data-i="${i}">${esc(p.label)}</span>`).join('');
  $$('#addr .crumb').forEach(c => {
    const i = +c.dataset.i;
    if (i === 0) { c.onclick = () => go(S.view.loc, []); return; }
    const path = parts[i].path; c.onclick = () => go(S.view.loc, path);
    dropTarget(c, () => ({ loc: S.view.loc, path }), 'drop');
  });
  // clicking empty space in the bar (not a crumb) turns it into the real path, selected, ready to copy — like
  // Explorer's address bar. Escape or clicking away reverts to the breadcrumbs.
  $('#addr').onclick = e => { if (e.target === e.currentTarget) openAddrEdit(); };
}
function openAddrEdit() {
  const text = currentPath();
  $('#addr').innerHTML = `<input class="addr-edit" id="addrEdit" value="${esc(text)}" spellcheck="false" autocomplete="off">`;
  const i = $('#addrEdit'); i.focus(); i.select();
  i.onblur = () => renderAddr();
  i.onkeydown = e => {
    if (e.key === 'Escape') { e.preventDefault(); i.blur(); return; }
    if (e.key !== 'Enter') return;
    e.preventDefault();
    const v = i.value.trim();
    const drive = v.match(/^([A-Za-z]):[\\/]?(.*)$/); // "C:\Users\Tung" or "C:/Users/Tung"
    // go()'s own render replaces this input with fresh breadcrumbs once it's done — disarm onblur first, or the
    // input being removed from the document mid-navigation re-enters renderAddr() while go()'s own call is still
    // running, racing it
    i.onblur = null;
    const id = drive ? `pc:${drive[1].toUpperCase()}:` : v.startsWith('/') ? S.view.loc : null;
    const path = drive ? drive[2].split(/[\\/]/).filter(Boolean) : id ? v.slice(1).split('/').filter(Boolean) : null;
    if (!id) { renderAddr(); return; } // nothing recognisable to go on: back to breadcrumbs, no toast for no reason
    // a typo'd path must not land us on a broken folder — check it resolves before go() ever touches S.view,
    // same as Explorer rejecting a bad address instead of "navigating" to nowhere
    call('list_dir', { location: id, path: pstr(path) }).then(() => go(id, path)).catch(e => { fail(e); renderAddr(); });
  };
}
function visible() { return S.entries.filter(e => !S.filter || e.name.toLowerCase().includes(S.filter)); }
function renderStatus() {
  if (S.recycleView) { const n = (S.recycleItems || []).length, k = S.recSel ? S.recSel.size : 0; $('#stItems').textContent = `${n} item${n === 1 ? '' : 's'}` + (k ? ` · ${k} selected` : ''); return; }
  const vis = visible(), selSize = vis.filter(e => S.sel.has(e.name)).reduce((a, e) => a + e.size, 0);
  if (!S.results) $('#stItems').textContent = `${vis.length} item${vis.length === 1 ? '' : 's'}` + (S.sel.size ? ` · ${S.sel.size} selected${selSize ? ' (' + fmt(selSize) + ')' : ''}` : '');
  const l = loc(S.view.loc);
  $('#stFree').textContent = l && l.free != null ? `${fmt(l.free)} free of ${fmt(l.total)}` : '';
  $('#btnPaste').classList.toggle('off', !S.clip);
}
/* ---------- arrow-key movement in the list ----------
   `kbCursor` is where the arrow keys currently are, independent of the click-based anchor (`S.last`), so that
   holding Shift and pressing an arrow repeatedly keeps growing the selection from the same starting point
   instead of from wherever the previous press left off. `kbAnchor` is that starting point, and is only set
   while a Shift-extension is in progress; a plain arrow move (or a click, detected below) clears it. */
let kbCursor = null, kbAnchor = null;
function gridCols() {
  const rows = $$('#list .row');
  if (rows.length < 2) return 1;
  const top0 = rows[0].offsetTop;
  let n = 0;
  for (const r of rows) { if (r.offsetTop !== top0) break; n++; }
  return Math.max(1, n);
}
function navIndex(all) {
  const lastIdx = S.last && all.includes(S.last) ? all.indexOf(S.last) : -1;
  if (kbAnchor == null && lastIdx >= 0 && lastIdx !== kbCursor) kbCursor = lastIdx; // the selection moved some other way (a click) since the last arrow press
  if (kbCursor != null && kbCursor >= 0 && kbCursor < all.length) return kbCursor;
  if (lastIdx >= 0) return lastIdx;
  const sel = [...S.sel].map(n => all.indexOf(n)).filter(i => i >= 0).sort((a, b) => a - b);
  return sel.length ? sel[sel.length - 1] : -1;
}
function moveSel(delta, extend) {
  if (S.results) return;
  if (S.recycleView) return recycleMoveSel(delta, extend);
  const rows = $$('#list .row'); if (!rows.length) return;
  const all = rows.map(r => r.dataset.n);
  const cur = navIndex(all);
  const next = cur < 0 ? (delta > 0 ? 0 : all.length - 1) : Math.min(all.length - 1, Math.max(0, cur + delta));
  kbCursor = next;
  if (extend) {
    if (kbAnchor == null) kbAnchor = cur < 0 ? next : cur;
    S.sel = new Set(all.slice(Math.min(kbAnchor, next), Math.max(kbAnchor, next) + 1));
  } else {
    kbAnchor = null;
    S.sel = new Set([all[next]]);
    S.last = all[next];
  }
  /* a full renderList() (innerHTML rebuild + re-binding every row + the thumbnail watcher) per keystroke is fine
     for a click, but arrow-key auto-repeat can fire 20-30 of these a second, and that's where it visibly lagged;
     only the highlighted row(s) actually changed, so just flip the one CSS class instead. */
  rows.forEach(r => r.classList.toggle('sel', S.sel.has(r.dataset.n)));
  renderStatus(); prefetchShell();
  rows[next]?.scrollIntoView({ block: 'nearest' });
}
function renderList() {
  if (S.recycleView) return renderRecycleList();
  if (S.results) return renderResults();
  const names = visible();
  const rows = names.map(e => `<tr class="row ${S.sel.has(e.name) ? 'sel' : ''}" draggable="true" data-n="${esc(e.name)}" data-t="${e.is_dir ? 'd' : 'f'}">
    <td class="n"><span class="nm">${thumbSpan('th', e, S.view.loc, S.view.path)}${esc(e.name)}</span></td><td class="m">${fmtDate(e.mtime)}</td><td class="k">${esc(kindOf(e))}</td><td class="s">${e.is_dir ? '' : fmt(e.size)}</td></tr>`).join('');
  const tiles = names.map(e => `<div class="row tile ${S.sel.has(e.name) ? 'sel' : ''}" draggable="true" data-n="${esc(e.name)}" data-t="${e.is_dir ? 'd' : 'f'}" title="${esc(e.name)}">${thumbSpan('pic', e, S.view.loc, S.view.path)}<span class="cap">${esc(e.name)}</span></div>`).join('');
  let empty = '';
  if (S.loadErr && S.loadErr.kind === 'NotConnected') empty = `<div class="msg">This disk is not opened yet.<br><button class="btn primary" id="btnConnectHere">Open it</button></div>`;
  else if (S.loadErr) empty = `<div class="msg">${esc(errText(S.loadErr))}</div>`;
  else if (!names.length) empty = `<div class="empty">${S.filter ? 'No matches.' : 'This folder is empty. Drag files here, or press Paste.'}</div>`;
  $('#list').innerHTML = (S.grid ? `<div class="grid">${tiles}</div>` : `<table><thead><tr><th>Name</th><th>Date modified</th><th>Type</th><th style="text-align:right">Size</th></tr></thead><tbody>${rows}</tbody></table>`) + empty;
  splitHead(S.grid ? null : [0, 150, 130, 100]);
  watchThumbs();
  const cb = $('#btnConnectHere'); if (cb) cb.onclick = () => go(S.view.loc, S.view.path);
  renderStatus();
  $$('#list .row').forEach(r => {
    const n = r.dataset.n;
    r.onclick = e => {
      if (e.ctrlKey || e.metaKey) { S.sel.has(n) ? S.sel.delete(n) : S.sel.add(n); }
      else if (e.shiftKey && S.last) { const all = $$('#list .row').map(x => x.dataset.n), a = all.indexOf(S.last), b = all.indexOf(n); S.sel = new Set(all.slice(Math.min(a, b), Math.max(a, b) + 1)); }
      else S.sel = new Set([n]);
      S.last = n; renderList(); prefetchShell();
    };
    r.ondblclick = () => { S.sel = new Set([n]); openSel(); };
    r.oncontextmenu = e => { e.preventDefault(); e.stopPropagation(); if (!S.sel.has(n)) { S.sel = new Set([n]); renderList(); } ctxMenu(e.clientX, e.clientY); };
    r.ondragstart = e => {
      if (!S.sel.has(n)) S.sel = new Set([n]);
      S.drag = { loc: S.view.loc, path: [...S.view.path], names: [...S.sel] };
      const g = $('#ghost'); g.textContent = S.drag.names.length > 1 ? S.drag.names.length + ' items' : n;
      e.dataTransfer.setDragImage(g, -8, -8); e.dataTransfer.setData('text/plain', n); e.dataTransfer.effectAllowed = 'copy';
    };
    r.ondragend = () => { $('#tip').style.display = 'none'; S.drag = null; };
    if (r.dataset.t === 'd') dropTarget(r, () => ({ loc: S.view.loc, path: [...S.view.path, n] }), 'drop');
  });
  dropTarget($('#main'), () => ({ loc: S.view.loc, path: S.view.path }), 'dropping', null, true);
}
function renderAll() { renderTree(); renderAddr(); syncScope(); syncView(); renderIndexChip(); renderList(); }

/* drag & drop: every target reports where a drop would copy to, shown in a tip like Explorer */
function dropTarget(el, where, cls, onHover, isMain) {
  el.ondragover = e => {
    if (!S.drag) return; e.preventDefault(); if (!isMain) e.stopPropagation(); el.classList.add(cls);
    const t = where(), same = S.drag.loc === t.loc && pstr(S.drag.path) === pstr(t.path);
    const tip = $('#tip'); tip.style.display = 'block'; tip.style.left = (e.clientX + 14) + 'px'; tip.style.top = (e.clientY + 14) + 'px';
    tip.textContent = same ? 'Already in this folder' : 'Copy to ' + locLabel(t.loc, t.path); if (onHover) onHover();
  };
  el.ondragleave = e => { if (!el.contains(e.relatedTarget)) { el.classList.remove(cls); $('#tip').style.display = 'none'; } };
  el.ondrop = e => {
    e.preventDefault(); if (!isMain) e.stopPropagation(); el.classList.remove(cls); $('#tip').style.display = 'none'; clearTimeout(dropTarget.h);
    if (!S.drag) return; const t = where(), src = S.drag; S.drag = null;
    if (src.loc === t.loc && pstr(src.path) === pstr(t.path)) { toast('Already in this folder'); return; }
    startTransfer(src.loc, src.path, src.names, t.loc, t.path);
  };
}

/* ---------- context menu / clipboard ---------- */
const selEntries = () => S.entries.filter(e => S.sel.has(e.name));
const isPc = id => id && id.startsWith('pc:');
const roDisk = () => isApfs(S.view.loc) && S.rw === 'ro';
/* the real path shown by "Copy path": a Windows path on the PC, the path inside the volume on a Mac disk */
function fullPath(name) {
  const parts = [...S.view.path, name].filter(Boolean);
  return isPc(S.view.loc) ? S.view.loc.slice(3) + '\\' + parts.join('\\') : '/' + parts.join('/');
}
/* Explorer-style menu: items depend on what is selected (nothing = the folder background). For PC files the
   shell's own entries (Send to, 7-Zip, Git, Share...) are read from Windows and drawn at the bottom. The menu opens
   complete: the shell entries are fetched when the selection changes, so the right-click usually finds them ready. */
const inUseHtml = users => users.length ? (endTask.list = users, '<div class="lbl">In use by</div>') + (users.length > 1 ? '<div class="inuse" data-k="all" data-kn="all" title="End every program listed below"><span>All of these</span><span class="endtask">End all</span></div>' : '') + users.map(u => `<div class="inuse" data-k="${u.pid}" data-kn="${esc(u.name)}" title="End this program so the file is released"><span>${esc(u.name)} <span class="kb">PID ${u.pid}</span></span><span class="endtask">End task</span></div>`).join('') + '<hr>' : '';
function usersFetch() {
  const key = shellKey(), now = Date.now();
  if (!usersFetch.p || usersFetch.key !== key || now - usersFetch.t > 4000) { // locks change: never trust an old answer for long
    usersFetch.key = key; usersFetch.t = now;
    usersFetch.p = call('file_users', { location: S.view.loc, path: pstr(S.view.path), names: selEntries().map(e => e.name) }).catch(() => []);
  }
  return usersFetch.p;
}
const shellKey = () => [S.view.loc, pstr(S.view.path), ...selEntries().map(e => e.name)].join('|');
function shellFetch() {
  const key = shellKey();
  if (!shellFetch.p || shellFetch.key !== key) {
    shellFetch.key = key;
    shellFetch.p = call('shell_menu_items', { location: S.view.loc, path: pstr(S.view.path), names: selEntries().map(e => e.name) }).catch(() => null);
  }
  return shellFetch.p;
}
function prefetchShell() { if (!isPc(S.view.loc)) return; clearTimeout(prefetchShell.t); prefetchShell.t = setTimeout(() => { shellFetch(); usersFetch(); }, 120); }
async function ctxMenu(x, y) {
  const tok = ctxMenu.tok = (ctxMenu.tok || 0) + 1;
  const pcView = isPc(S.view.loc);
  /* Explorer's entries and the "in use by" check both start when the selection changes. The menu never waits long
     for the in-use answer (it can take a while for big folders): if it is not ready, the section is added on top later. */
  const usersP = pcView ? usersFetch() : Promise.resolve([]);
  const shell = pcView ? await shellFetch() : null;
  const users = await Promise.race([usersP, new Promise(r => setTimeout(() => r(null), 60))]);
  if (ctxMenu.tok !== tok) return; // another menu was requested meanwhile
  const m = $('#ctx'), sel = selEntries(), n = sel.length, one = n === 1 ? sel[0] : null, pc = isPc(S.view.loc), ro = roDisk();
  const it = (a, label, o = {}) => ({ a, label, ...o });
  const row = i => i === 'hr' ? '<hr>' : i.html ? i.html : `<div data-a="${i.a}" class="${i.dis ? 'dis' : ''}"><span>${i.bold ? `<b>${i.label}</b>` : i.label}</span>${i.kb ? `<span class="kb">${i.kb}</span>` : ''}</div>`;
  let items;
  if (!n) items = [it('new', 'New folder', { dis: ro }), it('paste', 'Paste', { kb: 'Ctrl+V', dis: !S.clip || ro }), 'hr', it('selall', 'Select all', { kb: 'Ctrl+A' }), it('refresh', 'Refresh', { kb: 'F5' }), 'hr', it('props', 'Properties', { kb: 'Alt+Enter' })];
  else items = [
    it('open', 'Open', { bold: true, kb: 'Enter' }),
    ...(one && !one.is_dir ? [{ html: '<div class="hs" data-ow="1"><div class="hh"><span>Open with</span><span class="kb">▸</span></div><div class="subctx"><div class="dis sub-note">Loading…</div></div></div>' }] : []),
    'hr',
    it('copy', 'Copy', { kb: 'Ctrl+C' }), it('copyto', 'Copy to…'), it('copypath', 'Copy path'),
    'hr',
    it('rename', canRename() ? 'Rename' : 'Rename (not on Mac disks yet)', { kb: 'F2', dis: !one || !canRename() }),
    it('del', 'Delete…', { kb: 'Del', dis: ro }),
    'hr',
    ...(pc ? [it('reveal', 'Show in Explorer', { dis: !one })] : []),
    it('props', 'Properties', { kb: 'Alt+Enter' }),
  ];
  const shellOn = shell && shell.items.length;
  if (shellOn) S.shellSession = shell.session;
  m.innerHTML = inUseHtml(users || []) + items.map(row).join('') + (shellOn ? '<hr>' + shell.items.map(shellRow).join('') : '');
  m.style.display = 'block'; m.style.left = Math.min(x, innerWidth - 270) + 'px'; m.style.top = Math.max(6, Math.min(y, innerHeight - m.offsetHeight - 6)) + 'px';
  m.scrollTop = 0;
  if (users === null) usersP.then(u => { // the check was slow: add the section now, if this menu is still the one on screen
    if (ctxMenu.tok !== tok || m.style.display !== 'block' || !u.length) return;
    m.insertAdjacentHTML('afterbegin', inUseHtml(u)); syncMore(m);
    m.style.top = Math.max(6, Math.min(parseFloat(m.style.top), innerHeight - m.offsetHeight - 6)) + 'px';
  });
  /* a fading chevron at the bottom while there is more to scroll to */
  m.insertAdjacentHTML('beforeend', '<div class="dn"><i><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M6 9l6 6 6-6"/></svg></i></div>');
  m.onscroll = () => syncMore(m); syncMore(m);
  if (one && !one.is_dir) owApps(one.name).catch(() => { }); // the app list is usually ready before the sub-menu opens
  const acts = { open: openSel, openwith: () => owPicker('open'), owother: () => owPicker('open'), copy: doCopy, paste: doPaste, copyto: openCopyTo, copypath: copyPath, rename: openRename, del: askDelete, new: openNew, selall: selectAll, refresh: () => refreshAll(), reveal: revealSel, props: openProps };
  m.onclick = e => {
    if (e.target.closest('.dn')) { e.stopPropagation(); m.scrollBy({ top: 140, behavior: 'smooth' }); return; }
    const hh = e.target.closest('.hh');
    if (hh) { // sub-menus open in place; the shell reads their entries only now
      e.stopPropagation(); const hs = hh.parentElement; hs.classList.toggle('open'); syncMore(m);
      if (hs.dataset.ow && hs.classList.contains('open') && one) {
        delete hs.dataset.ow;
        const box = hs.querySelector(':scope > .subctx');
        owApps(one.name).then(r => {
          box.innerHTML = r.apps.map(a => `<div data-owapp="${esc(a.id)}" class="${a.missing ? 'dis' : ''}" title="${a.missing ? 'This app is registered, but its program is no longer on this PC' : ''}"><span class="ow-app">${appIcon(a.icon)}${esc(a.name)}</span>${a.default || a.missing ? `<span class="kb">${[a.default && 'default', a.missing && 'not found'].filter(Boolean).join(' · ')}</span>` : ''}</div>`).join('')
            + (r.apps.length ? '<hr>' : '') + '<div data-a="owother"><span>Choose another app…</span></div>';
          syncMore(m);
        }).catch(err => { box.innerHTML = `<div class="dis sub-note">${esc(errText(err))}</div><div data-a="owother"><span>Choose another app…</span></div>`; });
      }
      if (hs.dataset.x && hs.classList.contains('open')) {
        const idx = +hs.dataset.x; delete hs.dataset.x;
        call('shell_menu_expand', { session: S.shellSession, idx }).then(items => {
          const box = hs.querySelector(':scope > .subctx'); if (!box) return;
          box.innerHTML = items.length ? items.map(shellRow).join('') : '<div class="dis sub-note">(empty)</div>'; syncMore(m);
        }).catch(err => { const box = hs.querySelector(':scope > .subctx'); if (box) box.innerHTML = `<div class="dis sub-note">${esc(errText(err))}</div>`; });
      }
      return;
    }
    const k = e.target.closest('div[data-k]');
    if (k) { m.style.display = 'none'; endTask(k.dataset.k === 'all' ? 'all' : +k.dataset.k, k.dataset.kn); return; }
    const d = e.target.closest('div[data-a],div[data-c],div[data-owapp]'); if (!d || d.classList.contains('dis')) return;
    m.style.display = 'none';
    if (d.dataset.owapp) openWithApp(d.dataset.owapp); else if (d.dataset.c) runShell(+d.dataset.c); else acts[d.dataset.a]?.();
  };
}
const syncMore = m => { const d = m.querySelector('.dn'); if (d) d.classList.toggle('on', m.scrollHeight - m.scrollTop - m.clientHeight > 4); };
const shellIcon = ic => {
  try {
    const raw = atob(ic.rgba), px = new Uint8ClampedArray(raw.length); for (let i = 0; i < raw.length; i++) px[i] = raw.charCodeAt(i);
    const c = document.createElement('canvas'); c.width = ic.w; c.height = ic.h; c.getContext('2d').putImageData(new ImageData(px, ic.w, ic.h), 0, 0);
    return `<img class="ico" src="${c.toDataURL()}" alt="">`;
  } catch (e) { return ''; }
};
const shellRow = i => i.sep ? '<hr>' : i.sub && i.sub.length
  ? `<div class="hs"><div class="hh"><span>${i.icon ? shellIcon(i.icon) : ''}${esc(i.label)}</span><span class="kb">▸</span></div><div class="subctx">${i.sub.map(shellRow).join('')}</div></div>`
  : i.expand ? `<div class="hs" data-x="${i.expand}"><div class="hh"><span>${i.icon ? shellIcon(i.icon) : ''}${esc(i.label)}</span><span class="kb">▸</span></div><div class="subctx"><div class="dis sub-note">Loading…</div></div></div>`
  : `<div data-c="${i.id}" class="${i.disabled ? 'dis' : ''}"><span>${i.icon ? shellIcon(i.icon) : ''}${esc(i.label)}</span></div>`;
function endTask(pid, name) {
  const all = pid === 'all', list = all ? (endTask.list || []) : [{ pid, name }];
  if (!list.length) return;
  const title = all ? `End ${list.length} programs?` : `End “${name}”?`;
  confirmDlg(title, 'The program closes right away. Anything unsaved in it is lost.', 'End task', async () => {
    let done = 0;
    for (const u of list) { try { await call('kill_process', { pid: u.pid }); done++; } catch (e) { fail(e); } }
    usersFetch.p = null; // the in-use answer is stale now
    if (done) toast(all ? `Ended ${done} programs` : `Ended ${name}`);
  });
}
async function runShell(id) {
  try { await call('shell_menu_invoke', { session: S.shellSession, id }); } catch (e) { fail(e); }
  shellFetch.p = null; // the folder (and so the entries) may have changed
  setTimeout(() => refreshAll(), 400);
}
$('#list').oncontextmenu = e => {
  if (S.recycleView) {
    e.preventDefault();
    const row = e.target.closest('[data-ri]'); if (!row) return;
    const it = S.recycleItems?.[+row.dataset.ri]; if (!it) return;
    recycleCtxMenu(e.clientX, e.clientY, it);
    return;
  }
  if (e.target.closest('.row') || S.results) return; e.preventDefault(); S.sel.clear(); renderList(); ctxMenu(e.clientX, e.clientY);
};
function recycleCtxMenu(x, y, item) {
  const m = $('#ctx');
  m.innerHTML = `<div data-a="undelete"><span>Restore</span></div><div data-a="delete"><span>Delete forever</span></div>`;
  m.style.display = 'block'; m.style.left = Math.min(x, innerWidth - 270) + 'px'; m.style.top = Math.max(6, Math.min(y, innerHeight - m.offsetHeight - 6)) + 'px';
  m.onclick = e => {
    const d = e.target.closest('div[data-a]'); if (!d) return;
    m.style.display = 'none';
    recycleAction(item, d.dataset.a);
  };
}
function selectAll() { if (S.recycleView) return recycleSelectAll(); S.sel = new Set(visible().map(e => e.name)); renderList(); }
async function openSel(withDlg = false) {
  const sel = selEntries(); if (!sel.length) return;
  if (sel.length === 1 && sel[0].is_dir) { go(S.view.loc, [...S.view.path, sel[0].name]); return; }
  const files = sel.filter(e => !e.is_dir);
  if (!files.length) return;
  if (files.length > 8) { toast('Select fewer files to open at once'); return; }
  if (!withDlg && files.length === 1 && window.quickLook?.(files[0].name)) return;
  for (const f of files) {
    if (isCloudLoc(S.view.loc)) toast(`Downloading ${f.name}… (a copy; changes are not uploaded)`);
    else if (!isPc(S.view.loc)) toast(`Opening ${f.name}… (a read-only copy; changes are not saved to the disk)`);
    try { await call('open_item', { location: S.view.loc, path: pstr(S.view.path), name: f.name, with: withDlg }); } catch (e) { fail(e); }
  }
}
async function copyPath() {
  const sel = selEntries(); if (!sel.length) return;
  const text = sel.map(e => fullPath(e.name)).join('\n');
  try { await navigator.clipboard.writeText(text); toast(sel.length > 1 ? 'Paths copied' : 'Path copied'); } catch (e) { toast(text); }
}
async function revealSel() {
  const sel = selEntries(); if (sel.length !== 1) return;
  try { await call('reveal_item', { location: S.view.loc, path: pstr(S.view.path), name: sel[0].name }); } catch (e) { fail(e); }
}
/* rename (PC only: the Mac-disk writer has no rename yet) */
function openRename() {
  const sel = selEntries(); if (sel.length !== 1) { toast('Select one item to rename'); return; }
  if (!canRename()) { toast('Renaming on Mac disks is not supported yet.'); return; }
  const n = sel[0].name; $('#renName').value = n; $('#renNote').textContent = ''; $('#ovRename').classList.add('show');
  setTimeout(() => { const i = $('#renName'); i.focus(); const dot = sel[0].is_dir ? -1 : n.lastIndexOf('.'); i.setSelectionRange(0, dot > 0 ? dot : n.length); }, 30);
}
const doRename = async () => {
  const old = [...S.sel][0], nn = $('#renName').value.trim();
  if (!nn || nn === old) { $('#ovRename').classList.remove('show'); return; }
  try { await call('rename_item', { location: S.view.loc, path: pstr(S.view.path), old, new: nn }); } catch (e) { $('#renNote').textContent = errText(e); return; }
  $('#ovRename').classList.remove('show'); await loadDir(); S.sel = new Set([nn]); renderAll(); toast('Renamed');
};
$('#renOk').onclick = doRename; $('#renCancel').onclick = () => $('#ovRename').classList.remove('show');
$('#renName').onkeydown = e => { if (e.key === 'Enter') doRename(); };
/* ---------- Open with: the apps Windows suggests for a file type ----------
   Cached briefly per extension, only to avoid two calls firing at once (the submenu prefetch and the user opening
   it right after). Not cached longer than that: the default can change outside Block too (Windows Settings), so
   a stale answer must not survive past the moment that triggered this lookup. */
const owCache = new Map();
const OW_CACHE_MS = 2000;
const owApps = name => {
  const k = extOf(name), now = Date.now(), hit = owCache.get(k);
  if (!hit || now - hit.t > OW_CACHE_MS) owCache.set(k, { t: now, p: call('open_with_apps', { name }).catch(e => { owCache.delete(k); throw e; }) });
  return owCache.get(k).p;
};
const appIcon = ic => !ic ? '<span class="ico"></span>' : ic.png ? `<img class="ico" src="data:image/png;base64,${ic.png}" alt="">` : shellIcon(ic);
const copyNote = name => { if (isCloudLoc(S.view.loc)) toast(`Downloading ${name}… (a copy; changes are not uploaded)`); else if (!isPc(S.view.loc)) toast(`Opening ${name}… (a read-only copy; changes are not saved to the disk)`); };
async function openWithApp(id) {
  const f = selEntries()[0]; if (!f || f.is_dir) return;
  copyNote(f.name);
  try { await call('open_with_app', { location: S.view.loc, path: pstr(S.view.path), name: f.name, app: id }); } catch (e) { fail(e); }
}
/* Windows' own Open with box. setDefault: only choose the app for this file type (Windows lets no program set it
   silently; the user confirms there). Returns true unless cancelled. */
async function openWithDialog(setDefault, at = { loc: S.view.loc, path: S.view.path, name: selEntries()[0]?.name }) {
  if (!at.name) return false;
  if (!setDefault) copyNote(at.name);
  try {
    const ok = await call('open_with_dialog', { location: at.loc, path: pstr(at.path), name: at.name, setDefault });
    owCache.delete(extOf(at.name)); // the default may have changed
    return ok;
  } catch (e) { fail(e); return false; }
}

/* ---------- Block's own app picker ----------
   mode 'open': open the file with the app picked (and, with the box ticked, make it the default);
   mode 'default': only make it the default for the file's type. Resolves true when something was done. */
const OW = {};
async function owPicker(mode, at = { loc: S.view.loc, path: S.view.path, name: selEntries()[0]?.name }) {
  if (!at.name) return false;
  OW.done?.(false);
  const ext = extOf(at.name), dot = ext ? '.' + ext : '';
  Object.assign(OW, { mode, at, sel: null, custom: null, apps: [], done: null, toSettings: false });
  $('#owWin').textContent = "Windows' list…"; $('#owWin').title = "Windows' own Open with box";
  $('#owTitle').textContent = mode === 'default' ? `Open ${dot || 'these'} files with` : `Open ${at.name} with`;
  $('#owOk').textContent = mode === 'default' ? 'Set as default' : 'Open';
  $('#owAlwaysL').style.display = mode === 'default' || !ext ? 'none' : ''; // (dialog labels are display:block, which beats [hidden])
  $('#owAlways').checked = false;
  $('#owAlwaysT').textContent = `Always use this app to open ${dot} files`;
  $('#owSearch').value = ''; $('#owNote').textContent = '';
  $('#owList').innerHTML = '<div class="ow-sec">Loading…</div>'; $('#owOk').disabled = true;
  $('#ovOw').classList.add('show'); setTimeout(() => $('#owSearch').focus(), 30);
  const done = new Promise(res => OW.done = res);
  try {
    const r = await call('open_with_apps', { name: at.name, all: true });
    if (OW.at !== at) return done;
    OW.apps = r.apps;
    OW.sel = (r.apps.find(a => a.default && !a.missing) || r.apps.find(a => !a.missing))?.id ?? null;
    OW.protectedType = !!r.protected;
    if (r.protected) owToSettings(dot);
    owRender();
  } catch (e) { $('#owList').innerHTML = `<div class="ow-sec">${esc(errText(e))}</div>`; }
  return done;
}
function owRender() {
  const q = $('#owSearch').value.trim().toLowerCase();
  const fit = a => !q || a.name.toLowerCase().includes(q);
  const row = a => `<div class="it${a.id === OW.sel ? ' on' : ''}${a.missing ? ' miss' : ''}" data-id="${esc(a.id)}" title="${a.missing ? 'Its program is no longer on this PC' : esc(a.program || a.id)}">${appIcon(a.icon)}<span>${esc(a.name)}</span>${a.default || a.missing ? `<span class="tag">${[a.default && 'current default', a.missing && 'not found'].filter(Boolean).join(' · ')}</span>` : ''}</div>`;
  const rec = OW.apps.filter(a => a.recommended && fit(a)), other = OW.apps.filter(a => !a.recommended && fit(a));
  $('#owList').innerHTML = (OW.custom ? '<div class="ow-sec">Picked</div>' + row(OW.custom) : '')
    + (rec.length ? '<div class="ow-sec">Suggested</div>' + rec.map(row).join('') : '')
    + (other.length ? '<div class="ow-sec">Other apps</div>' + other.map(row).join('') : '')
    + (!rec.length && !other.length && !OW.custom ? '<div class="ow-sec">No app matches</div>' : '')
    + '<div class="it" data-browse="1"><span class="ico"></span><span>Browse for an app on this PC…</span></div>';
  const pick = owPick();
  $('#owOk').disabled = !pick || !!pick.missing;
}
/* Windows lets no other program change the default for this type: say so, and offer Settings instead of a dead box */
function owToSettings(dot) {
  OW.toSettings = true;
  $('#owNote').textContent = `Windows lets only its own Settings change the default app for ${dot} files, so Block cannot do it. You can still open this file with any app from the list.`;
  $('#owWin').textContent = 'Open Windows Settings'; $('#owWin').title = 'Settings › Apps › Default apps';
}
const owPick = () => OW.custom && OW.sel === OW.custom.id ? OW.custom : OW.apps.find(a => a.id === OW.sel);
const owClose = v => { $('#ovOw').classList.remove('show'); const d = OW.done; OW.done = null; OW.at = null; d?.(v); };
$('#owList').onclick = async e => {
  const it = e.target.closest('.it'); if (!it) return;
  if (it.dataset.browse) {
    const f = await T.dialog.open({ multiple: false, title: 'Choose an app', filters: [{ name: 'Programs', extensions: ['exe'] }] }).catch(() => null);
    if (!f) return;
    const path = typeof f === 'string' ? f : f.path;
    OW.custom = { id: 'program:' + path, name: path.split(/[\\/]/).pop().replace(/\.exe$/i, ''), program: path, icon: null };
    OW.sel = OW.custom.id; owRender(); return;
  }
  OW.sel = it.dataset.id; owRender();
};
$('#owList').ondblclick = e => { if (e.target.closest('.it[data-id]') && !$('#owOk').disabled) owGo(); };
$('#owSearch').oninput = owRender;
$('#owSearch').onkeydown = e => { if (e.key === 'Enter' && !$('#owOk').disabled) owGo(); };
$('#owCancel').onclick = () => owClose(false);
$('#owWin').onclick = async () => {
  if (OW.toSettings) { try { await call('open_default_apps_settings'); } catch (e) { fail(e); } owClose(false); return; }
  const { mode, at } = OW; owClose(await openWithDialog(mode === 'default', at));
};
$('#owOk').onclick = () => owGo();
async function owGo() {
  const { mode, at } = OW, a = owPick(); if (!a || !at) return;
  const ext = extOf(at.name);
  $('#owOk').disabled = true; $('#owNote').textContent = '';
  try {
    if (ext && (mode === 'default' || $('#owAlways').checked)) {
      try {
        await call('set_default_app', a.program ? { name: at.name, program: a.program } : { name: at.name, app: a.id });
        owCache.delete(ext);
        toast(`${a.name} now opens .${ext} files`);
      } catch (e) {
        if (e.kind !== 'Protected') throw e;
        /* Windows keeps this type for itself: only its Settings page can change it */
        owToSettings('.' + ext);
        if (mode === 'default') { $('#owOk').disabled = true; return; }
      }
    }
    if (mode === 'open') {
      copyNote(at.name);
      const where = { location: at.loc, path: pstr(at.path), name: at.name };
      if (a.program) await call('open_with_program', { ...where, program: a.program });
      else await call('open_with_app', { ...where, app: a.id });
    }
    owClose(true);
  } catch (e) { $('#owNote').textContent = errText(e); $('#owOk').disabled = false; }
}

/* ---------- Properties: General / Details / Checksums ---------- */
const PR = { tok: 0 };
const prRow = (k, v, id) => `<tr><td>${k}</td><td${id ? ` id="${id}"` : ''}>${v}</td></tr>`;
const prSep = '<tr class="pr-sep"><td colspan="2"></td></tr>';
const prWhen = s => s ? new Date(s * 1000).toLocaleString(undefined, { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric', hour: '2-digit', minute: '2-digit', second: '2-digit' }) : '—';
const prBytes = n => `${fmt(n)} (${n.toLocaleString()} bytes)`;
const FOLDER_SVG = '<svg width="30" height="30" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>';
function prTab(id) {
  document.querySelectorAll('#prTabs button').forEach(b => b.classList.toggle('on', b.dataset.t === id));
  ['prGen', 'prDet', 'prSum'].forEach(t => $('#' + t).hidden = t !== id);
}
$('#prTabs').onclick = e => { const b = e.target.closest('button'); if (b && !b.hidden) prTab(b.dataset.t); };
async function openProps() {
  const tok = ++PR.tok;
  const sel = selEntries(), names = sel.map(e => e.name);
  /* the one item described: the selected one, or (nothing selected) the open folder itself */
  const me = S.view.path.slice(-1)[0];
  const one = sel.length === 1 ? { ...sel[0], at: S.view.path } : !sel.length && me ? { name: me, is_dir: true, at: S.view.path.slice(0, -1) } : null;
  const isFile = !!one && !one.is_dir;
  Object.assign(PR, { one, loc: S.view.loc, attrs: null, set: null, sums: null });
  $('#prTitle').textContent = one ? one.name : sel.length ? `${sel.length} items` : (loc(S.view.loc)?.label || 'Folder');
  $('#prIcon').innerHTML = !one || one.is_dir ? FOLDER_SVG : '';
  if (isFile) loadIcon(extOf(one.name), true).then(u => { if (u && PR.tok === tok) $('#prIcon').innerHTML = `<img src="${u}" alt="">`; });
  document.querySelectorAll('#prTabs button').forEach(b => b.hidden = b.dataset.t === 'prDet' ? !one : b.dataset.t === 'prSum' ? !isFile : false);
  prTab('prGen');
  const where = locLabel(S.view.loc, one ? one.at : S.view.path);
  const ext = isFile ? extOf(one.name) : '';
  $('#prBody').innerHTML =
    prRow('Type', one ? esc(kindOf(one)) + (ext ? ` (.${esc(ext)})` : '') : sel.length ? 'Multiple items' : 'Drive')
    + (isFile ? prRow('Opens with', '<div class="pr-row"><span class="pr-app" id="prApp">…</span><button class="btn sm" id="prChange">Change…</button></div>') : '')
    + prSep
    + prRow('Location', esc(where))
    + prRow('Size', 'Calculating…', 'prSize')
    + (isFile ? prRow('Size on disk', '…', 'prDisk') : one ? prRow('Contains', '…', 'prCount') : '')
    + (one ? prSep + prRow('Created', '…', 'prCreated') + prRow('Modified', esc(one.mtime ? prWhen(one.mtime) : '…'), 'prModified') + prRow('Accessed', '…', 'prAccessed') : '')
    + (one ? prSep + prRow('Attributes', '<span id="prAttrs">…</span>') : '')
    + (isApfs(S.view.loc) ? prRow('Stored on', 'Mac disk (APFS)') : '');
  $('#prDetBody').innerHTML = one ? prRow('Name', esc(one.name)) : '';
  $('#prSum').innerHTML = isFile ? `<table class="props">${['MD5', 'SHA-256', 'SHA-512'].map(h => prRow(h, '—', 'prH' + h.replace('-', ''))).join('')}</table>
    <div class="pr-row" style="margin-top:12px"><input class="text" id="prCmp" placeholder="Paste a checksum to compare" spellcheck="false"><button class="btn" id="prCalc">Calculate</button></div>
    <div class="pr-note" id="prSumNote">${isPc(S.view.loc) ? '' : 'The file is copied to this PC first to be read.'}</div>` : '';
  $('#ovProps').classList.add('show');
  if (isFile) {
    const showApp = () => owApps(one.name).then(r => {
      if (PR.tok !== tok) return;
      const d = r.apps.find(a => a.default);
      $('#prApp').innerHTML = d ? appIcon(d.icon) + esc(d.name) + (d.missing ? ' <span class="pr-bad" title="Its program is no longer on this PC, so these files do not open. Pick another app.">(not found)</span>' : '') : r.default ? esc(r.default) : '<span style="color:var(--muted)">No app chosen</span>';
    }).catch(() => { if (PR.tok === tok) $('#prApp').textContent = '—'; });
    showApp();
    $('#prChange').onclick = async () => { if (await owPicker('default', { loc: PR.loc, path: one.at, name: one.name })) showApp(); };
    $('#prCalc').onclick = () => prChecksums(tok);
    $('#prCmp').oninput = prCompare;
  }
  /* The aggregate size (folders summed recursively) is the slow part on a Mac disk, and it holds the volume lock
     while it runs, so it is started only AFTER the one quick lookup below, never before it. */
  const sumSize = () => {
    const statsP = sel.length ? call('item_stats', { location: S.view.loc, path: pstr(S.view.path), names })
      : one ? call('item_stats', { location: S.view.loc, path: pstr(one.at), names: [one.name] })
      : Promise.resolve({ files: S.entries.filter(e => !e.is_dir).length, folders: S.entries.filter(e => e.is_dir).length, bytes: S.entries.reduce((a, e) => a + (e.is_dir ? 0 : e.size), 0) });
    statsP.then(st => {
      if (PR.tok !== tok) return;
      const folders = one && one.is_dir ? st.folders - 1 : st.folders;
      const parts = [st.files ? `${st.files.toLocaleString()} file${st.files === 1 ? '' : 's'}` : '', folders > 0 ? `${folders.toLocaleString()} folder${folders === 1 ? '' : 's'}` : ''].filter(Boolean);
      $('#prSize').textContent = prBytes(st.bytes) + (!one && parts.length ? ' · ' + parts.join(', ') : '');
      if ($('#prCount')) $('#prCount').textContent = parts.join(', ') || 'Empty';
    }).catch(e => { if (PR.tok === tok) $('#prSize').textContent = errText(e); });
  };
  if (!one) { sumSize(); return; }
  /* dates, attributes, size on disk and Windows' Details — one quick lookup */
  try {
    const d = await call('item_details', { location: S.view.loc, path: pstr(one.at), name: one.name });
    if (PR.tok !== tok) return;
    const set = (id, v) => { const el = $('#' + id); if (el) el.textContent = v; };
    set('prCreated', d.created ? prWhen(d.created) : 'Not known here');
    set('prModified', d.modified ? prWhen(d.modified) : '—');
    set('prAccessed', d.accessed ? prWhen(d.accessed) : 'Not known here');
    set('prDisk', d.on_disk != null ? prBytes(d.on_disk) : 'Not known here');
    if (isFile) $('#prSize').textContent = prBytes(d.size || 0); // a file's size is already known; no folder walk
    PR.attrs = { readonly: !!d.readonly, hidden: !!d.hidden };
    PR.set = { ...PR.attrs };
    const box = (k, label) => `<label class="pr-attr${d.editable ? '' : ' dis'}"><input type="checkbox" data-attr="${k}"${d[k] ? ' checked' : ''}${d.editable ? '' : ' disabled'}> ${label}</label>`;
    const extra = ['system', 'compressed', 'encrypted', 'archive'].filter(k => d[k]).map(k => k[0].toUpperCase() + k.slice(1));
    $('#prAttrs').innerHTML = (one.is_dir ? '' : box('readonly', 'Read-only')) + box('hidden', 'Hidden')
      + (extra.length ? `<div class="pr-note" style="margin-top:6px">Also: ${extra.join(', ')}</div>` : '')
      + (d.editable ? '' : '<div class="pr-note" style="margin-top:6px">Can only be changed for files on this PC.</div>');
    document.querySelectorAll('#prAttrs input').forEach(i => i.onchange = () => { PR.set[i.dataset.attr] = i.checked; });
    /* Details: Explorer's own list for items on this PC, else what Block knows */
    $('#prDetBody').innerHTML = d.props && d.props.length
      ? d.props.map(p => p.heading ? `<tr class="pr-h"><td colspan="2">${esc(p.label)}</td></tr>` : prRow(esc(p.label), esc(p.value))).join('')
      : prRow('Name', esc(one.name)) + prRow('Type', esc(kindOf(one))) + (one.is_dir ? '' : prRow('Size', prBytes(d.size || 0))) + prRow('Modified', esc(prWhen(d.modified))) + prRow('Location', esc(where))
        + (isPc(S.view.loc) ? '' : '<tr><td colspan="2"><div class="pr-note">Windows adds more details (author, dimensions, duration…) only for files on this PC.</div></td></tr>');
  } catch (e) {
    if (PR.tok === tok) $('#prDetBody').innerHTML = prRow('Name', esc(one.name)) + `<tr><td colspan="2"><div class="pr-note">${esc(errText(e))}</div></td></tr>`;
  }
  if (one.is_dir) sumSize(); // only a folder needs the recursive walk, and only after the quick lookup is done
}
async function prChecksums(tok) {
  const one = PR.one; if (!one) return;
  $('#prCalc').disabled = true; $('#prSumNote').textContent = 'Reading the file…';
  try {
    const h = await call('item_checksums', { location: PR.loc, path: pstr(one.at), name: one.name });
    if (PR.tok !== tok) return;
    PR.sums = h;
    $('#prHMD5').innerHTML = `<span class="pr-hash" title="Click to copy">${h.md5}</span>`;
    $('#prHSHA256').innerHTML = `<span class="pr-hash" title="Click to copy">${h.sha256}</span>`;
    $('#prHSHA512').innerHTML = `<span class="pr-hash" title="Click to copy">${h.sha512}</span>`;
    $('#prSumNote').textContent = 'Click a checksum to copy it.';
    document.querySelectorAll('#prSum .pr-hash').forEach(el => el.onclick = () => navigator.clipboard.writeText(el.textContent).then(() => toast('Checksum copied')).catch(() => { }));
    prCompare();
  } catch (e) { if (PR.tok === tok) $('#prSumNote').textContent = errText(e); }
  finally { if (PR.tok === tok) $('#prCalc').disabled = false; }
}
function prCompare() {
  const v = ($('#prCmp')?.value || '').trim().toLowerCase().replace(/\s+/g, '');
  const els = [...document.querySelectorAll('#prSum .pr-hash')];
  els.forEach(el => el.classList.remove('pr-ok'));
  if (!v || !PR.sums) return;
  const hit = els.find(el => el.textContent === v);
  if (hit) { hit.classList.add('pr-ok'); $('#prSumNote').innerHTML = '<span class="pr-ok">✓ Matches</span>'; }
  else $('#prSumNote').innerHTML = '<span class="pr-bad">✗ Does not match any of these</span>';
}
const prClose = () => { PR.tok++; $('#ovProps').classList.remove('show'); };
$('#prCancel').onclick = prClose;
$('#prOk').onclick = async () => {
  const { one, attrs, set } = PR;
  if (one && attrs && set && (attrs.readonly !== set.readonly || attrs.hidden !== set.hidden)) {
    try { await call('set_item_attributes', { location: PR.loc, path: pstr(one.at), name: one.name, readonly: set.readonly, hidden: set.hidden }); }
    catch (e) { fail(e); return; }
    toast('Attributes saved');
  }
  prClose();
};
document.addEventListener('click', () => $('#ctx').style.display = 'none');
function doCopy() {
  if (S.results) {
    const sel = [...S.rs].map(k => S.results[k]).filter(Boolean); if (!sel.length) { toast('Select something first'); return; }
    const same = sel.filter(x => x.location === sel[0].location && pstr(hitDir(x)) === pstr(hitDir(sel[0])));
    S.clip = { loc: sel[0].location, path: hitDir(sel[0]), names: same.map(x => x.name) };
    toast(`Copied ${same.length} item${same.length > 1 ? 's' : ''}` + (same.length < sel.length ? ' from the same folder (others skipped)' : '') + ' — open a folder and press Paste'); renderStatus(); return;
  }
  if (!S.sel.size) { toast('Select something first'); return; } S.clip = { loc: S.view.loc, path: [...S.view.path], names: [...S.sel] }; toast(`Copied ${S.clip.names.length} item${S.clip.names.length > 1 ? 's' : ''} — open a folder and press Paste`); renderStatus(); }
function doPaste() {
  if (!S.clip) { toast('Nothing to paste'); return; }
  if (S.clip.loc === S.view.loc && pstr(S.clip.path) === pstr(S.view.path)) { toast('Already in this folder'); return; }
  startTransfer(S.clip.loc, S.clip.path, S.clip.names, S.view.loc, S.view.path);
}
const ARROWS = { ArrowUp: 1, ArrowDown: 1, ArrowLeft: 1, ArrowRight: 1 };
document.addEventListener('keydown', e => {
  /* Ctrl+R / F5 would reload the whole webview (losing every open disk and the view); make them a refresh instead */
  if (e.key === 'F5' || ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'r')) {
    e.preventDefault();
    if (e.target.tagName !== 'INPUT' && !document.querySelector('.overlay.show')) S.recycleView ? openRecycleBin() : refreshAll();
    return;
  }
  if (e.target.tagName === 'INPUT' || e.target.tagName === 'SELECT') return;
  if (document.querySelector('.overlay.show')) return; // a dialog owns the keyboard while it's open
  if ((e.ctrlKey || e.metaKey) && e.key === 'c') doCopy();
  if ((e.ctrlKey || e.metaKey) && e.key === 'v') doPaste();
  if (e.key === ' ' && S.sel.size === 1 && !S.results && isCloudLoc(S.view.loc)) { const f = selEntries()[0]; if (f && !f.is_dir) { e.preventDefault(); window.quickLook?.(f.name, true); return; } }
  if (e.key === 'Delete') askDelete();
  if (S.results) return;
  if (ARROWS[e.key]) { e.preventDefault(); const cols = S.grid ? gridCols() : 1; moveSel(e.key === 'ArrowUp' ? -cols : e.key === 'ArrowDown' ? cols : e.key === 'ArrowLeft' ? -1 : 1, e.shiftKey); }
  else if (e.key === 'Enter' && e.altKey) { e.preventDefault(); openProps(); }
  else if (e.key === 'Enter') openSel();
  else if (e.key === 'F2') openRename();
  else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'a') { e.preventDefault(); selectAll(); }
  else if (e.key === 'Backspace') { e.preventDefault(); $('#up').click(); }
});
$('#btnCopy').onclick = doCopy; $('#btnPaste').onclick = doPaste;

/* ---------- transfers ---------- */
async function startTransfer(sl, sp, names, dl, dp) {
  if (!names.length) { toast('Select something first'); return; }
  if (isApfs(dl) && S.rw === 'ro') { toast('Mac disks are connected read-only. Switch to Read / write to copy onto them.'); return; }
  if (!(await ensureConnected(dl)) || !(await ensureConnected(sl))) return;
  const dst = { location: dl, path: pstr(dp) }, src = { location: sl, path: pstr(sp) };
  const go_ = policy => call('start_transfer', { req: { src, names, dst, policy } }).catch(fail);
  let clashes = [];
  try { clashes = await call('check_conflicts', { dst, names }); } catch (e) { return fail(e); }
  if (!clashes.length) return go_(null);
  $('#cnTitle').textContent = clashes.length === 1 ? `“${clashes[0]}” already exists` : `${clashes.length} items already exist`;
  $('#cnBody').innerHTML = `<p>The destination <b>${esc(locLabel(dl, dp))}</b> already has ${clashes.length === 1 ? 'an item' : 'items'} with the same name.</p>`;
  const close = () => $('#ovConflict').classList.remove('show');
  $('#cnReplace').onclick = () => { close(); go_('replace'); }; $('#cnSkip').onclick = () => { close(); go_('skip'); };
  $('#cnKeep').onclick = () => { close(); go_('keep'); }; $('#cnCancel').onclick = close;
  $('#ovConflict').classList.add('show');
}

const TAGS = { preparing: ['prep', 'Preparing'], copying: ['copying', 'Copying'], committing: ['verifying', 'Committing'], verifying: ['verifying', 'Verifying'], done: ['done', 'Done ✓'], failed: ['err', 'Failed'], cancelled: ['cancelled', 'Cancelled'] };
const finishedPhase = p => ['done', 'failed', 'cancelled'].includes(p);
const etaText = s => { if (s == null || !isFinite(s) || s <= 0) return ''; const m = Math.round(s / 60); return m >= 1 ? `~${m} min left` : `~${Math.max(1, Math.round(s))} s left`; };

function extraText(j) {
  if (j.phase === 'committing') return 'Writing the final changes to the disk. Do not unplug it.';
  if (j.phase === 'verifying') return 'Reading it back from the disk and comparing hashes…';
  if (j.phase === 'copying' && j.to_apfs) return 'Nothing on the disk changes until the final commit.';
  if (j.phase === 'done') return j.to_apfs ? 'Verified: every file was read back and matches.' : 'Copied.';
  if (j.phase === 'cancelled') return j.message || 'Cancelled.';
  if (j.phase === 'failed') return j.message;
  return '';
}
/* keyed DOM updates: cards are created once and patched in place, so nothing restarts on each tick */
function drawJob(j) {
  S.jobs.set(j.id, j);
  let card = document.getElementById('job' + j.id);
  if (!card) {
    card = document.createElement('div'); card.className = 'job'; card.id = 'job' + j.id;
    card.innerHTML = `<div class="top"><span class="tag"></span><span class="title"></span><span class="route cnt"></span><button class="xbtn"></button></div>
      <div class="route fromto"></div><div class="bar"><i></i></div>
      <div class="meta"><span class="pct"></span><span class="amt"></span><span class="rate"></span><span class="eta"></span><span class="cur"></span></div>`;
    card.querySelector('.title').textContent = j.title;
    const lab = (l, p) => l ? locLabel(l, p ? p.split('/') : []) : p;
    card.querySelector('.fromto').textContent = `${lab(j.from_loc, j.from_path)} → ${lab(j.to_loc, j.to_path)}`;
    $('#tlist').prepend(card);
  }
  const active = !finishedPhase(j.phase), [cls, label] = TAGS[j.phase] || ['prep', j.phase];
  const pct = j.phase === 'preparing' ? 0 : j.bytes_total ? Math.round(100 * Math.min(1, j.bytes_done / j.bytes_total)) : (j.phase === 'done' ? 100 : 0);
  const tag = card.querySelector('.tag'); tag.className = 'tag ' + cls; tag.textContent = label;
  card.querySelector('.cnt').textContent = j.bytes_total ? `${j.files_total} file${j.files_total === 1 ? '' : 's'} · ${fmt(j.bytes_total)}` : '';
  const x = card.querySelector('.xbtn');
  x.innerHTML = active ? ic('x', 'sm') + 'Cancel' : ic('x', 'sm'); x.title = active ? '' : 'Dismiss';
  x.onclick = active ? () => call('cancel', { job: j.id }) : () => { card.remove(); S.jobs.delete(j.id); summarize(); };
  const bar = card.querySelector('.bar'); bar.className = 'bar ' + (j.phase === 'verifying' || j.phase === 'committing' ? 'verify' : j.phase === 'done' ? 'done' : j.phase === 'failed' ? 'err' : '');
  card.querySelector('.bar i').style.width = (j.phase === 'done' ? 100 : pct) + '%';
  card.querySelector('.pct').textContent = (j.phase === 'verifying' ? 'Verifying ' : '') + pct + '%';
  card.querySelector('.amt').textContent = j.bytes_total && j.phase !== 'preparing' ? `${fmt(Math.min(j.bytes_done, j.bytes_total))} of ${fmt(j.bytes_total)}` : '';
  card.querySelector('.rate').textContent = active && j.rate ? (j.rate / MB).toFixed(1) + ' MB/s' : '';
  card.querySelector('.eta').textContent = active ? etaText(j.eta_s) : '';
  const extra = extraText(j);
  card.querySelector('.cur').textContent = active && j.current ? '● ' + j.current + (extra ? ' — ' + extra : '') : extra;
  summarize();
}
function summarize() {
  const all = [...S.jobs.values()], act = all.filter(j => !finishedPhase(j.phase));
  const tot = act.reduce((a, j) => a + j.bytes_total, 0), dn = act.reduce((a, j) => a + Math.min(j.bytes_done, j.bytes_total), 0);
  $('#tsummary').textContent = act.length ? `${act.length} active · ${tot ? Math.round(100 * dn / tot) : 0}%` : (all.length ? 'all done' : 'No transfers');
  $('#ttitle').textContent = 'Transfers' + (all.length ? ` (${all.length})` : '');
  $('#journalPill').textContent = act.some(j => j.to_apfs) ? 'Undo journal: armed' : 'Undo journal: clean';
  $('#stNote').textContent = act.some(j => j.to_apfs) ? 'Do not unplug the disk' : 'Write verification is on';
  const l = $('#tlist'); if (!all.length) l.style.display = 'none'; else if ($('#tcaret').textContent === '▾') l.style.display = 'grid';
}
$('#thead').onclick = e => { if (e.target.closest('#btnClear')) return; const l = $('#tlist'), hide = l.style.display !== 'none'; l.style.display = hide ? 'none' : 'grid'; $('#tcaret').textContent = hide ? '▸' : '▾'; };
$('#btnClear').onclick = e => { e.stopPropagation(); [...S.jobs.values()].filter(j => finishedPhase(j.phase)).forEach(j => { document.getElementById('job' + j.id)?.remove(); S.jobs.delete(j.id); }); summarize(); };

async function refreshAll() {
  if (isCloudLoc(S.view.loc)) await call('cloud_refresh', { location: S.view.loc }).catch(() => { });
  S.kids.clear();
  for (const m of [fullVal, fullWait]) for (const k of [...m.keys()]) if (k.startsWith('s:')) m.delete(k); // sidebar folders: re-check what is inside
  S.locs = await call('list_locations');
  S.recycleBin = await call('recycle_bin_status').catch(() => S.recycleBin); // a PC delete just filled it
  await loadDir(); renderAll();
}

/* ---------- dialogs ---------- */
let ct = null;
async function openCopyTo() {
  if (!S.sel.size) { toast('Select something first'); return; }
  const first = S.locs.find(l => l.id !== S.view.loc && (l.kind === 'pc' || l.connected)) || loc(S.view.loc);
  ct = { loc: first.id, path: [], dirs: [] };
  $('#ctCount').textContent = S.sel.size === 1 ? '“' + [...S.sel][0] + '”' : S.sel.size + ' items';
  $('#ctDisk').innerHTML = S.locs.map(l => `<option value="${esc(l.id)}" ${l.id === ct.loc ? 'selected' : ''}>${esc(l.label)}${l.kind === 'apfs' && !l.connected ? ' (not opened)' : ''}</option>`).join('');
  await drawCt(); $('#ovCopyTo').classList.add('show');
  setTimeout(() => $('#ctOk').focus(), 30); // so Enter copies to the destination shown, same as clicking OK
}
async function drawCt() {
  if (!(await ensureConnected(ct.loc))) { ct.dirs = []; }
  else { try { ct.dirs = (await call('list_dir', { location: ct.loc, path: pstr(ct.path) })).filter(e => e.is_dir).map(e => e.name); } catch (e) { ct.dirs = []; } }
  $('#ctTree').innerHTML = (ct.path.length ? `<div class="it" data-up="1">${ic('up', 'sm')} ..</div>` : '') + (ct.dirs.map(n => `<div class="it" data-n="${esc(n)}">${folderIc()} ${esc(n)}</div>`).join('') || '<div class="it" style="color:var(--muted)">No subfolders</div>');
  $('#ctNote').textContent = 'Destination: ' + locLabel(ct.loc, ct.path);
  const apfs = isApfs(ct.loc), w = $('#ctWarn'); w.style.display = apfs ? 'block' : 'none';
  w.textContent = apfs ? (S.rw === 'ro' ? 'Mac disks are read-only. Switch to Read / write first.' : 'Writes to this disk are verified after the copy. Keep it plugged in until it says Done.') : '';
  $$('#ctTree .it').forEach(e => e.onclick = () => { if (e.dataset.up) ct.path.pop(); else if (e.dataset.n) ct.path.push(e.dataset.n); drawCt(); });
}
$('#ctDisk').onchange = e => { ct.loc = e.target.value; ct.path = []; drawCt(); };
$('#ctCancel').onclick = () => $('#ovCopyTo').classList.remove('show');
$('#ctOk').onclick = () => { $('#ovCopyTo').classList.remove('show'); startTransfer(S.view.loc, S.view.path, [...S.sel], ct.loc, [...ct.path]); };
$('#btnCopyTo').onclick = openCopyTo;

function openNew() {
  if (isApfs(S.view.loc) && S.rw === 'ro') { toast('Mac disks are read-only'); return; }
  $('#newWhere').textContent = 'In: ' + locLabel(S.view.loc, S.view.path); $('#newName').value = ''; $('#ovNew').classList.add('show'); setTimeout(() => $('#newName').focus(), 30);
}
$('#btnNew').onclick = openNew; $('#newCancel').onclick = () => $('#ovNew').classList.remove('show');
const doNew = async () => {
  const n = $('#newName').value.trim(); if (!n) return;
  try { await call('new_folder', { location: S.view.loc, path: pstr(S.view.path), name: n }); } catch (e) { return fail(e); }
  $('#ovNew').classList.remove('show'); await loadDir(); renderAll(); toast('Folder created');
};
$('#newOk').onclick = doNew; $('#newName').onkeydown = e => { if (e.key === 'Enter') doNew(); };

function confirmDlg(title, body, yes, cb) {
  $('#cfTitle').textContent = title; $('#cfBody').innerHTML = body; $('#cfYes').textContent = yes; $('#ovConfirm').classList.add('show');
  $('#cfNo').onclick = () => $('#ovConfirm').classList.remove('show'); $('#cfYes').onclick = () => { $('#ovConfirm').classList.remove('show'); cb(); };
  setTimeout(() => $('#cfYes').focus(), 30); // so Enter does the confirmed action (e.g. Delete), not whatever key the list would otherwise do with it
}
/* Del in the Recycle Bin: delete the selected items for good (after a confirmation) */
function recycleDeleteSelected() {
  const items = [...(S.recSel || [])].sort((a, b) => a - b).map(i => S.recycleItems?.[i]).filter(Boolean);
  if (!items.length) { toast('Select something first'); return; }
  confirmDlg(items.length === 1 ? 'Delete "' + items[0].name + '" forever?' : 'Delete ' + items.length + ' items forever?', 'These items are already in the Recycle Bin - deleting them here cannot be undone.', 'Delete forever', async () => {
    for (const it of items) {
      try { await call('recycle_bin_delete', { name: it.name, original: it.original, deleted: it.deleted }); } catch (e) { fail(e); break; }
    }
    S.recycleBin = await call('recycle_bin_status').catch(() => S.recycleBin);
    renderTree();
    if (S.recycleView) openRecycleBin();
  });
}
function askDelete() {
  if (S.recycleView) return recycleDeleteSelected();
  if (!S.sel.size) { toast('Select something first'); return; }
  const apfs = isApfs(S.view.loc), cloud = isCloudLoc(S.view.loc), names = [...S.sel];
  if (apfs && S.rw === 'ro') { toast('Mac disks are read-only'); return; }
  confirmDlg('Delete ' + names.length + ' item' + (names.length > 1 ? 's' : '') + '?',
    cloud ? 'The selected items are moved to a .block-trash folder in this cloud account, so you can still get them back from there.' : apfs ? 'A copy of every file is kept on this PC first (in the app’s disk-trash folder), then it is removed from the disk.' : 'The selected items are moved to the Recycle Bin.', 'Delete', async () => {
      try { await call('delete', { location: S.view.loc, path: pstr(S.view.path), names }); } catch (e) { return fail(e); }
      S.sel.clear(); await refreshAll(); toast('Deleted');
    });
}
$('#btnDelete').onclick = askDelete;

/* read-only / read-write: applies to every opened Mac disk */
$('#rwToggle').onclick = e => {
  const v = e.target.dataset.v; if (!v || v === S.rw) return;
  if (v === 'rw') confirmDlg('Enable writing to Mac disks?', 'The app writes APFS itself. Interrupted writes are rolled back, but a bug could still damage a disk. <b>Do you have a backup?</b>', 'Yes, enable writing', () => setRW('rw'));
  else setRW('ro');
};
async function setRW(v) {
  if ([...S.jobs.values()].some(j => !finishedPhase(j.phase))) { toast('Wait for the running transfers to finish first'); return; }
  S.rw = v; $$('#rwToggle button').forEach(b => b.classList.toggle('on', b.dataset.v === v));
  for (const l of S.locs.filter(l => l.kind === 'apfs' && l.connected)) {
    try { const m = await call('connect', { location: l.id, writable: v === 'rw' }); if (m) toast(m); } catch (e) { fail(e); }
  }
  await refreshAll();
}

/* open an image file as a Mac disk */
async function addImage() {
  try {
    const f = await T.dialog.open({ multiple: false, title: 'Open a disk image', filters: [{ name: 'Disk images', extensions: ['img', 'dmg', 'raw', 'bin'] }, { name: 'All files', extensions: ['*'] }] });
    if (!f) return;
    const id = await call('open_image', { path: f });
    S.locs = await call('list_locations'); await go(id, []);
  } catch (e) { fail(e); }
}

/* ---------- sync ---------- */
const syncPair = () => ({ local: $('#syLocal').value.trim(), location: $('#syLoc').value, remote: $('#syRemote').value.trim() });
const isCloud = id => String(id).startsWith('cloud:');
const isSyncRemote = id => String(id).startsWith('cloud:') || String(id).startsWith('pngstore:') || String(id).startsWith('swarm:');
function syncTarget() {
  const remote = isSyncRemote($('#syLoc').value);
  $('#syRemoteLbl').textContent = remote ? 'Remote folder (empty = root of account)' : 'Folder on the Mac disk';
  $('#syRemote').placeholder = remote ? 'e.g. Backup/work' : 'e.g. work';
}
$('#syLoc').onchange = syncTarget;
$('#btnSync').onclick = async () => {
  const ls = S.locs.filter(l => l.kind === 'apfs' && l.connected);
  let ci = { found: false, remotes: [] };
  try { ci = await call('cloud_info', {}); } catch (e) { /* no cloud support available */ }
  const pngAccounts = S.locs.filter(l => l.kind === 'pngstore');
  const swarmAccounts = S.locs.filter(l => l.kind === 'swarm');
  $('#syLoc').innerHTML = ls.map(l => `<option value="${esc(l.id)}" ${l.id === S.view.loc ? 'selected' : ''}>${esc(l.label)}</option>`).join('')
    + ci.remotes.map(r => `<option value="${esc(r.id)}">Cloud: ${esc(r.name.replace(/:$/, ''))}${r.type ? ' (' + esc(r.type) + ')' : ''}</option>`).join('')
    + pngAccounts.map(l => `<option value="${esc(l.id)}" ${l.id === S.view.loc ? 'selected' : ''}>PNG: ${esc(l.label)}</option>`).join('')
    + swarmAccounts.map(l => `<option value="${esc(l.id)}" ${l.id === S.view.loc ? 'selected' : ''}>Swarm: ${esc(l.label)}</option>`).join('');
  const note = $('#syCloudNote');
  note.style.display = ci.found && ci.remotes.length ? 'none' : 'block';
  if (!$('#syLoc').options.length) $('#syLoc').innerHTML = '<option value="">(nothing to sync with yet)</option>';
  note.innerHTML = !ci.found ? 'To sync with MEGA, Google Drive, Dropbox… Block needs <b>rclone</b>. <div style="margin-top:8px"><button class="btn primary" id="syCloudInstall">Download rclone (about 20 MB)</button></div><span style="font-size:11.5px">From rclone.org, kept in the Block data folder.</span>'
    : ci.remotes.length ? '' : 'rclone is installed but has no account yet. <div style="margin-top:8px"><button class="btn primary" id="syCloudAdd">Add a cloud account…</button></div>';
  const inst = $('#syCloudInstall');
  if (inst) inst.onclick = async e => {
    inst.textContent = 'Downloading…'; inst.disabled = true;
    try { await call('cloud_install', {}); toast('rclone installed'); $('#ovSync').classList.remove('show'); $('#btnSync').click(); } catch (er) { inst.textContent = 'Download rclone (about 20 MB)'; inst.disabled = false; fail(er); }
  };
  const add = $('#syCloudAdd'); if (add) add.onclick = () => openCloudSetup();
  if (isApfs(S.view.loc)) $('#syRemote').value = pstr(S.view.path);
  syncTarget();
  $('#syOut').innerHTML = ''; $('#syForceRow').style.display = 'none'; $('#ovSync').classList.add('show');
};
function openCloudSetup() { $('#ovSync').classList.remove('show'); openSettings('cloud'); }
$('#syClose').onclick = () => $('#ovSync').classList.remove('show');
$('#syBrowse').onclick = async () => { const d = await T.dialog.open({ directory: true, title: 'Folder on this PC' }); if (d) $('#syLocal').value = d; };
const PLAN_LABELS = { push: 'Copy to the disk', pull: 'Copy to the PC', del_local: 'Delete on the PC (kept in trash)', del_remote: 'Delete on the disk (copy kept on the PC)', conflict_local: 'Conflict: PC copy is older', conflict_remote: 'Conflict: disk copy is older', mkdir_local: 'New folders on the PC', mkdir_remote: 'New folders on the disk', rmdir_local: 'Remove empty folders on the PC', rmdir_remote: 'Remove empty folders on the disk' };
$('#syPreview').onclick = async () => {
  const p = syncPair(); if (!p.local) { toast('Choose a folder on this PC'); return; }
  try {
    const r = await call('sync_preview', { pair: p, force: $('#syForce').checked });
    $('#syOut').innerHTML = r.empty ? '<div class="note ok">Everything is already in sync.</div>' :
      `<div class="plan">${r.counts.map(([k, n]) => `<span>${esc((PLAN_LABELS[k] || k).replace(/the disk/, isSyncRemote(p.location) ? 'the cloud' : 'the disk'))}</span><span>${n}</span>`).join('')}</div>` + (r.plan.warnings.length ? `<div class="note warn">${r.plan.warnings.map(esc).join('<br>')}</div>` : '');
  } catch (e) {
    $('#syOut').innerHTML = `<div class="note warn">${esc(errText(e))}</div>`;
    if (/refusing/.test(errText(e))) $('#syForceRow').style.display = 'flex';
  }
};
$('#syRun').onclick = async () => {
  const p = syncPair(); if (!p.local) { toast('Choose a folder on this PC'); return; }
  if (!isSyncRemote(p.location) && S.rw === 'ro') { toast('Syncing writes to the disk: switch to Read / write first'); return; }
  try { await call('sync_run', { pair: p, force: $('#syForce').checked }); $('#ovSync').classList.remove('show'); toast('Sync started — see Transfers'); }
  catch (e) { $('#syOut').innerHTML = `<div class="note warn">${esc(errText(e))}</div>`; if (/refusing/.test(errText(e))) $('#syForceRow').style.display = 'flex'; }
};

/* ---------- mount (optional WinFsp) ---------- */
function mountUi() {
  const ok = S.info.winfsp && S.info.mount_supported;
  $('#btnMount').classList.toggle('off', !ok);
  $('#btnMount').title = ok ? 'Show the Mac disk as a drive letter in Explorer' : (S.info.winfsp ? 'WinFsp is installed, but mounting is not built into this version yet.' : 'Needs the WinFsp driver (not installed). Click for details.');
}
$('#btnMount').onclick = () => {
  $('#mountBody').innerHTML = S.info.winfsp
    ? `<p>WinFsp is installed on this PC.</p><div class="note warn">Mounting a Mac disk as a drive letter is not part of this version yet. Browse and copy work in this window.</div>`
    : `<p>A real drive letter needs the free <b>WinFsp</b> driver, a standard component that many disk tools use. It is installed once per PC and can be removed from Windows’ Apps list at any time.</p><div class="note warn">Not installed on this PC. Everything else in this app works without it.</div>`;
  $('#mountGo').style.display = 'none'; $('#ovMount').classList.add('show');
};
$('#mountClose').onclick = () => $('#ovMount').classList.remove('show');
$$('.overlay').forEach(o => o.addEventListener('mousedown', e => { if (e.target === o) o.classList.remove('show'); }));

/* ---------- appearance (persisted in the app's settings file, not localStorage) ---------- */
const THEMES = { aurora: { n: 'Aurora', bg: '#08070f', o: ['#4b3aa8', '#8a3a66', '#1d6f6a'], a: ['#e3ad8f', '#8d7be0'] }, midnight: { n: 'Midnight', bg: '#060a14', o: ['#1e3fa8', '#3b2f9a', '#0e6f8f'], a: ['#9dbcff', '#6c63ff'] },
  graphite: { n: 'Graphite', bg: '#0f1012', o: ['#3a3d45', '#2e3037', '#40434b'], a: ['#b3bccb', '#6d7a92'] }, forest: { n: 'Forest', bg: '#060e0b', o: ['#14683f', '#2a7a5a', '#0f5f66'], a: ['#9be0b2', '#2f9e8a'] },
  sunset: { n: 'Sunset', bg: '#100709', o: ['#a8432a', '#8a2f5a', '#b06a1a'], a: ['#f3b08a', '#c0508f'] }, light: { n: 'Light', bg: '#e9ecf6', o: ['#b9a4ff', '#ffb0cf', '#8fe3d6'], a: ['#ff9a6b', '#6d4df0'] }, sand: { n: 'Sand', bg: '#f3ece1', o: ['#f0c9a0', '#e8b4a0', '#d9d8a8'], a: ['#eaa57f', '#b5655a'] } };
const ACCENTS = { default: null, violet: ['#c8b3ff', '#a78bfa', '#7c5cf0'], blue: ['#a9c8ff', '#6ea0ff', '#4f7df2'], teal: ['#9fe6d5', '#4fc9b0', '#2aa395'], green: ['#b5e8a8', '#6fcf80', '#3fa95a'], amber: ['#ffd28a', '#f2a948', '#d98412'], rose: ['#ffb3c7', '#f07aa0', '#d4508a'], steel: ['#c3cad6', '#97a2b5', '#6f7c92'] };
const DEF = { theme: 'graphite', accent: 'steel', glass: 100, glow: 60, motion: true, system: false };
let ap = Object.assign({}, DEF), saveT = null;
function applyAppearance(save = true) {
  const r = document.documentElement; let theme = ap.theme;
  if (ap.system) theme = (window.matchMedia && matchMedia('(prefers-color-scheme: light)').matches) ? 'light' : 'aurora';
  r.dataset.theme = theme; r.dataset.motion = ap.motion ? 'on' : 'off';
  r.style.setProperty('--gi', ap.glass / 100); r.style.setProperty('--go', ap.glow / 100);
  const ac = ACCENTS[ap.accent]; ['--a1', '--a2', '--a3'].forEach((k, i) => ac ? r.style.setProperty(k, ac[i]) : r.style.removeProperty(k));
  if (ac) r.style.setProperty('--sel', ac[2] + '33'); else r.style.removeProperty('--sel');
  $('#vGlass').textContent = ap.glass + '%'; $('#vGlow').textContent = ap.glow + '%'; $('#rGlass').value = ap.glass; $('#rGlow').value = ap.glow;
  $('#swSystem').classList.toggle('on', ap.system);
  $$('#themeGrid .tile').forEach(x => x.classList.toggle('on', !ap.system && x.dataset.k === ap.theme));
  $$('#accentRow .sw').forEach(x => x.classList.toggle('on', x.dataset.k === ap.accent));
  if (save) { clearTimeout(saveT); saveT = setTimeout(() => call('set_settings', { settings: { ...S.settings, appearance: ap } }).catch(() => { }), 400); }
}
function buildAppearance() {
  $('#themeGrid').innerHTML = Object.entries(THEMES).map(([k, v]) => `<div class="tile" data-k="${k}"><div class="pv" style="background:radial-gradient(70% 90% at 15% 20%,${v.o[0]}cc,transparent 70%),radial-gradient(60% 80% at 90% 30%,${v.o[1]}cc,transparent 70%),radial-gradient(70% 90% at 50% 110%,${v.o[2]}cc,transparent 70%),${v.bg}"><b></b><i style="background:linear-gradient(90deg,${v.a[0]},${v.a[1]})"></i></div><span>${v.n}</span></div>`).join('');
  $('#accentRow').innerHTML = Object.entries(ACCENTS).map(([k, v]) => `<div class="sw ${k === 'default' ? 'auto' : ''}" data-k="${k}" title="${k === 'default' ? 'Theme default' : k[0].toUpperCase() + k.slice(1)}" ${v ? `style="background:linear-gradient(135deg,${v[0]},${v[2]})"` : ''}>${k === 'default' ? 'A' : ''}</div>`).join('');
  $$('#themeGrid .tile').forEach(x => x.onclick = () => { ap.theme = x.dataset.k; ap.system = false; applyAppearance(); });
  $$('#accentRow .sw').forEach(x => x.onclick = () => { ap.accent = x.dataset.k; applyAppearance(); });
}
$('#rGlass').oninput = e => { ap.glass = +e.target.value; applyAppearance(); }; $('#rGlow').oninput = e => { ap.glow = +e.target.value; applyAppearance(); };
const syncIdle = () => { document.documentElement.dataset.idle = document.hidden || !document.hasFocus() ? '1' : '0'; };
['focus', 'blur', 'visibilitychange'].forEach(e => addEventListener(e, syncIdle)); syncIdle();
$('#swSystem').onclick = () => { ap.system = !ap.system; applyAppearance(); };
/* Quick access options live in the settings file next to the appearance (all on by default) */
const quickOpts = () => ({ on: true, cloud: true, folders: true, ...(S.settings.quick || {}) });
function syncQuickSwitches() { const q = quickOpts(); $('#swQuick').classList.toggle('on', q.on); $('#swQCloud').classList.toggle('on', q.cloud); $('#swQFolders').classList.toggle('on', q.folders); }
[['#swQuick', 'on'], ['#swQCloud', 'cloud'], ['#swQFolders', 'folders']].forEach(([sel, k]) => $(sel).onclick = () => {
  S.settings = { ...S.settings, quick: { ...quickOpts(), [k]: !quickOpts()[k] } };
  call('set_settings', { settings: S.settings }).catch(() => { });
  syncQuickSwitches(); renderTree();
});
/* Search index options: `settings.index = { pc_drives: ['C:'], exclude: [...], include_hidden: true, ntfs: true }` (pc_drives unset = every fixed drive) */
const ixOpts = () => ({ include_hidden: true, ntfs: true, exclude: [], ...(S.settings.index || {}) });
const pcDriveLocs = () => S.locs.filter(l => l.kind === 'pc');
const ixOn = l => { const d = ixOpts().pc_drives; return d ? d.includes(l.id.slice(3)) : !l.removable; };
const ixText = st => !st ? 'not indexed' : st.state === 'building' ? `indexing… ${(st.count || 0).toLocaleString()} files` : st.state === 'stale' ? `updating… ${(st.count || 0).toLocaleString()} files` : st.state === 'ready' ? `${(st.count || 0).toLocaleString()} files` : st.state === 'error' ? 'failed: ' + st.message : '';
function renderIxDrives() {
  const box = $('#ixDrives'); if (!box) return;
  box.innerHTML = pcDriveLocs().map(l => `<div class="arow"><label>${esc(l.label)}<br><span class="val" style="width:auto;font-size:11.5px" data-st="${esc(l.id)}">${esc(ixText(S.idx.get(l.id)))}</span></label><button class="btn sm" data-rs="${esc(l.id)}" title="Scan this drive again">Rescan</button><div class="sw2 ${ixOn(l) ? 'on' : ''}" data-d="${esc(l.id.slice(3))}"></div></div>`).join('');
  $$('#ixDrives .sw2').forEach(sw => sw.onclick = () => {
    const cur = new Set(pcDriveLocs().filter(ixOn).map(l => l.id.slice(3))); cur.has(sw.dataset.d) ? cur.delete(sw.dataset.d) : cur.add(sw.dataset.d);
    saveIndexSettings({ pc_drives: [...cur] }); sw.classList.toggle('on');
  });
  $$('#ixDrives [data-rs]').forEach(b => b.onclick = () => call('rebuild_index', { location: b.dataset.rs }).catch(fail));
}
function syncIxControls() { renderIxDrives(); $('#swHidden').classList.toggle('on', ixOpts().include_hidden); $('#swNtfs').classList.toggle('on', ixOpts().ntfs !== false); $('#ixExclude').value = ixOpts().exclude.join('\n'); }
async function saveIndexSettings(patch, rescan = false) {
  S.settings = { ...S.settings, index: { ...ixOpts(), ...patch } };
  try { await call('set_settings', { settings: S.settings }); await call('sync_pc_indexes'); if (rescan) for (const l of pcDriveLocs().filter(ixOn)) call('rebuild_index', { location: l.id }).catch(() => { }); } catch (e) { fail(e); }
}
$('#swHidden').onclick = () => $('#swHidden').classList.toggle('on');
$('#swNtfs').onclick = () => $('#swNtfs').classList.toggle('on');
$('#ixApply').onclick = () => saveIndexSettings({ include_hidden: $('#swHidden').classList.contains('on'), ntfs: $('#swNtfs').classList.contains('on'), exclude: $('#ixExclude').value.split('\n').map(x => x.trim()).filter(Boolean) }, true).then(() => toast('Rescanning with the new options'));
$('#apReset').onclick = () => { ap = Object.assign({}, DEF); S.settings = { ...S.settings, quick: undefined }; syncQuickSwitches(); renderTree(); applyAppearance(); }; $('#apDone').onclick = () => $('#ovSettings').classList.remove('show');
document.addEventListener('keydown', e => { if (e.key === 'Escape') $$('.overlay').forEach(o => o.classList.remove('show')); });
if (window.matchMedia) matchMedia('(prefers-color-scheme: light)').addEventListener('change', () => { if (ap.system) applyAppearance(false); });

/* When running as Administrator, open physical Mac disks automatically (read-only, whatever the Read / write
   switch says: writing always needs the explicit switch). At startup the first one is also shown. */
const autoTried = new Set();
async function autoOpenDisks(show) {
  if (!S.info.admin) return;
  let first = null;
  for (const l of S.locs.filter(l => l.kind === 'apfs' && l.id.startsWith('disk:') && !l.connected && !autoTried.has(l.id))) {
    autoTried.add(l.id);
    try { const m = await call('connect', { location: l.id, writable: S.rw === 'rw' }); if (m) toast(m); first = first || l.id; }
    catch (e) { toast(l.label + ': ' + errText(e)); }
  }
  S.locs = await call('list_locations');
  if (first && (show || S.view.loc.startsWith('pc:'))) { await go(first, []); } else renderTree();
}

/* ---------- boot ---------- */
(async function boot() {
  buildAppearance(); applyAppearance(false);
  try { S.settings = await call('get_settings'); if (S.settings.appearance) { ap = Object.assign({}, DEF, S.settings.appearance); applyAppearance(false); } } catch (e) { }
  syncQuickSwitches();
  { const sr = S.settings.search || {}; if (sr.limit) RES_LIMIT = sr.limit; if (!QUICK && sr.default_scope) S.sMode = sr.default_scope; }
  if (S.settings.view) { S.grid = !!S.settings.view.grid; S.previews = S.settings.view.previews !== false; }
  try { S.info = await call('app_info'); } catch (e) { }
  $('#adminPill').style.display = S.info.admin ? '' : 'none'; mountUi();
  $$('#rwToggle button').forEach(b => b.classList.toggle('on', b.dataset.v === S.rw));
  await T.event.listen('cloud:listing', e => {
    const d = e.payload || {};
    if (S.view.loc === d.location && pstr(S.view.path) === (d.path || '')) loadDir().then(renderAll);
  });
  await T.event.listen('job:update', e => {
    const j = e.payload; drawJob(j);
    if (finishedPhase(j.phase)) { if (j.phase === 'done') toast('Done: ' + j.title); else if (j.phase === 'failed') toast(j.message); }
  });
  /* matches of a content: search arrive while the files are being read */
  await T.event.listen('search:content', e => {
    const p = e.payload; if (p.job !== S.contentJob) return;
    S.contentProg = { scanned: p.scanned, total: p.total, matches: p.matches, done: !!p.done };
    if (p.hits && p.hits.length) { S.results = (S.results || []).concat(p.hits); S.total = S.results.length; if (!S.rs.size) S.rs = new Set([0]); }
    if (p.done) S.contentJob = null;
    renderResults(false);
  });
  await T.event.listen('index:update', e => {
    const st = e.payload;
    if (st.state === 'off') S.idx.delete(st.location); else S.idx.set(st.location, st);
    renderIndexChip(); syncScope();
    const ixs = document.querySelector(`#ixDrives [data-st="${CSS.escape(st.location)}"]`); if (ixs) ixs.textContent = ixText(S.idx.get(st.location));
    if (S.q && st.state === 'ready') runSearch(); else if (S.results && !S.results.length) renderResults();
  });
  try { (await call('index_status')).forEach(s => S.idx.set(s.location, s)); } catch (e) { }
  let t = null;
  await T.event.listen('locations:changed', () => { clearTimeout(t); t = setTimeout(async () => { try { call('sync_pc_indexes').catch(() => { }); S.locs = await call('list_locations'); await loadDir(); renderAll(); await autoOpenDisks(false); } catch (e) { } }, 200); });
  await refreshLocations();
  renderAll(); summarize();
  if (!QUICK) await autoOpenDisks(true);
})();
/* the Mac-disk read/write switch means nothing for a vault, which is opened read-only or read / write in its own dialog */
{ const rs = renderStatus; renderStatus = function () { const v = isVeraLoc(S.view.loc); $('#rwToggle').style.display = v ? 'none' : ''; $('#rwLbl').style.display = v ? 'none' : ''; return rs.apply(this, arguments); }; }
