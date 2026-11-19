/* The app shell: the quick search window (?mode=quick, summoned by the global hotkey) and the settings for living in
   the background (hotkey, close to tray, start with Windows). Loaded after app.js and shares its globals. */

/* ---------- quick search window ---------- */
const hitFull = h => isPc(h.location) ? h.location.slice(3) + '\\' + h.path.replace(/\//g, '\\') : (loc(h.location)?.label || h.location) + ':/' + h.path;
/* an app, a Settings page, a tool, a Block command or the run row (`> text`) */
/* the folder shortcuts of the launcher (Downloads, Documents, Desktop, AppData, Startup, This PC, Recycle Bin) as a place in Block */
/* 'C:\\Users\\x' as a place in Block's list (the shape reveal() takes), or null when it is not on a drive letter */
function pcPlace(p) {
  const m = /^([A-Za-z]):[\\/]?(.*)$/.exec(String(p || '')); if (!m) return null;
  const parts = m[2].split(/[\\/]/).filter(Boolean);
  return { location: 'pc:' + m[1].toUpperCase() + ':', path: parts.join('/'), name: parts[parts.length - 1] || (m[1].toUpperCase() + ':'), is_dir: true };
}
function folderHit(id) {
  const key = id.replace(/^folder:/, ''), home = (S.info && S.info.home) || '';
  const quick = label => { const x = (S.quick || []).find(q => q.label === label && isPc(q.location)); return x ? { location: x.location, path: x.path.join('/'), name: x.label, is_dir: true } : null; };
  switch (key.toLowerCase()) {
    case 'shell:downloads': return quick('Downloads') || pcPlace(home + '\\Downloads');
    case 'shell:personal': return quick('Documents') || pcPlace(home + '\\Documents');
    case 'shell:desktop': return quick('Desktop') || pcPlace(home + '\\Desktop');
    case 'shell:appdata': return pcPlace(home + '\\AppData\\Roaming');
    case 'shell:startup': return pcPlace(home + '\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Startup');
    case 'shell:mycomputerfolder': return { special: 'thispc' };
    case 'shell:recyclebinfolder': return { special: 'recycle' };
  }
  return null;
}
async function quickLaunch(h, admin = false) {
  if (h.kind === 'folder' && !admin) { const hit = folderHit(h.id); if (hit) { try { await call('show_in_main', { hit }); } catch (e) { fail(e); } return; } }
  if (h.kind === 'run' && /^shell:/i.test(h.runText || '')) { const hit = folderHit('folder:' + h.runText.trim()); if (hit) { try { await call('show_in_main', { hit }); } catch (e) { fail(e); } return; } } // run mode: `> shell:startup`
  try {
    if (h.kind === 'run') { if (!h.runText) return; await call('launcher_run_text', { text: h.runText, admin }); }
    else await call('launcher_run', { id: h.id, admin });
  } catch (e) { return fail(e); }
  call('hide_quick_window').catch(() => { });
}
async function quickOpen(h, how = 'open') {
  if (h.launch) return quickLaunch(h, how === 'admin');
  if (h.is_dir && how === 'open') how = 'block'; // a folder opens in Block (Windows would hand it to Explorer)
  const dir = pstr(hitDir(h));
  try {
    if (how === 'block') { await call('show_in_main', { hit: h }); return; }
    await call('open_item', { location: h.location, path: dir, name: h.name, with: false });
  } catch (e) { return fail(e); }
  call('hide_quick_window').catch(() => { });
}
async function quickCopyPath(h) {
  try { await navigator.clipboard.writeText(hitFull(h)); toast('Path copied'); } catch (e) { toast(hitFull(h)); }
}
async function quickProps(h) {
  PR.tok++; PR.one = null; $('#prIcon').innerHTML = ''; // only the General tab here
  document.querySelectorAll('#prTabs button').forEach(b => b.hidden = b.dataset.t !== 'prGen'); prTab('prGen');
  $('#prTitle').textContent = h.name;
  const row = (k, v, id) => `<tr><td>${k}</td><td${id ? ` id="${id}"` : ''}>${v}</td></tr>`;
  $('#prBody').innerHTML = row('Type', esc(kindOf(h))) + row('Location', esc(hitFull(h).slice(0, -h.name.length).replace(/[\\/]$/, '') || '')) + row('Size', h.is_dir ? 'Calculating…' : esc(`${fmt(h.size)} (${h.size.toLocaleString()} bytes)`), 'prSize') + row('Modified', esc(h.mtime ? new Date(h.mtime * 1000).toLocaleString() : '—'));
  $('#ovProps').classList.add('show');
  if (!h.is_dir) return;
  try {
    const st = await call('item_stats', { location: h.location, path: pstr(hitDir(h)), names: [h.name] });
    const el = $('#prSize'); if (el) el.textContent = `${fmt(st.bytes)} (${st.bytes.toLocaleString()} bytes) · ${st.files.toLocaleString()} files`;
  } catch (e) { const el = $('#prSize'); if (el) el.textContent = errText(e); }
}
function quickMenu(e, h) {
  e.preventDefault();
  const m = $('#ctx');
  if (h.launch) {
    const admin = ['app', 'tool', 'control', 'run'].includes(h.kind) && (h.kind !== 'run' || h.runText);
    m.innerHTML = '<div data-a="open"><span><b>Open</b></span><span class="kb">Enter</span></div>' + (admin ? '<div data-a="admin"><span>Run as administrator</span><span class="kb">Ctrl+Shift+Enter</span></div>' : '');
    m.style.display = 'block'; m.style.left = Math.min(e.clientX, innerWidth - 270) + 'px'; m.style.top = Math.min(e.clientY, innerHeight - m.offsetHeight - 6) + 'px';
    m.onclick = ev => { const a = ev.target.closest('div[data-a]')?.dataset.a; m.style.display = 'none'; if (a) quickLaunch(h, a === 'admin'); };
    return;
  }
  m.innerHTML = '<div data-a="open"><span><b>Open</b></span><span class="kb">Enter</span></div><div data-a="block"><span>Open folder in Block</span><span class="kb">Ctrl+Enter</span></div><hr><div data-a="copy"><span>Copy path</span><span class="kb">Ctrl+C</span></div><div data-a="props"><span>Properties</span><span class="kb">Alt+Enter</span></div>';
  m.style.display = 'block'; m.style.left = Math.min(e.clientX, innerWidth - 270) + 'px'; m.style.top = Math.min(e.clientY, innerHeight - m.offsetHeight - 6) + 'px';
  m.onclick = ev => {
    const a = ev.target.closest('div[data-a]')?.dataset.a; m.style.display = 'none';
    if (a === 'copy') quickCopyPath(h); else if (a === 'props') quickProps(h); else if (a) quickOpen(h, a);
  };
}

if (QUICK) {
  document.documentElement.dataset.mode = 'quick';
  /* one rounded box: the glass (a button that runs the search), the text, and the where-to-search button inside it */
  {
    const input = $('#search'), scope = $('#scope'), box = document.createElement('div'), glass = document.createElement('button');
    box.className = 'qbox'; glass.className = 'qglass'; glass.type = 'button'; glass.title = 'Search'; glass.innerHTML = ic('search');
    glass.onclick = () => { input.focus(); if (input.value.trim()) onSearchInput(); };
    input.before(box); box.append(glass, input, scope);
  }
  const focusSearch = q => { const s = $('#search'); if (q) { s.value = q; onSearchInput(); } s.focus(); s.select(); };
  T.event.listen('quick:shown', e => focusSearch(e.payload && e.payload.query));
  const current = () => S.results && S.results[S.rs.size ? Math.min(...S.rs) : 0];
  /* capture phase: these keys belong to the quick window, not to the page's own handlers */
  document.addEventListener('keydown', e => {
    if (e.key === 'Escape') {
      e.preventDefault(); e.stopImmediatePropagation();
      if ($('.overlay.show')) $$('.overlay').forEach(o => o.classList.remove('show')); else call('hide_quick_window').catch(() => { });
    } else if (e.key === 'Enter' && current()) {
      e.preventDefault(); e.stopImmediatePropagation();
      const h = current();
      if (h.launch) quickLaunch(h, e.ctrlKey && e.shiftKey); // Ctrl+Shift+Enter = run as administrator, like Windows
      else if (e.altKey) quickProps(h); else if (e.ctrlKey) quickOpen(h, 'block'); else quickOpen(h, 'open');
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'c' && !String(getSelection()).length && current() && !current().launch) {
      e.preventDefault(); e.stopImmediatePropagation(); quickCopyPath(current());
    }
  }, true);
  /* keep the search box focused so the arrow keys always work */
  document.addEventListener('click', e => { if (!e.target.closest('input,textarea,.overlay,#ctx')) $('#search').focus(); });
  $('#prOk').addEventListener('click', () => $('#search').focus());
  window.addEventListener('focus', () => $('#search').focus());
} else {
  /* the quick window asked for an item to be opened in this window */
  T.event.listen('main:reveal', e => { if (e.payload) reveal(e.payload); });
  T.event.listen('main:settings', () => openSettings());
}

/* ---------- background settings (main window) ---------- */
const appPrefs = {};
const appOpts = () => ({ ...(S.settings.app || {}) });
function saveAppSettings(patch) {
  S.settings = { ...S.settings, app: { ...appOpts(), ...patch } };
  return call('set_settings', { settings: S.settings }).catch(fail);
}
async function syncAppControls() {
  if (QUICK) return;
  try { Object.assign(appPrefs, await call('app_prefs')); } catch (e) { return; }
  $('#hkBtn').textContent = appPrefs.hotkey || 'Not set';
  $('#hkStatus').textContent = appPrefs.hotkey_error || (appPrefs.hotkey ? 'Press it anywhere to search' : '');
  $('#hkStatus').style.color = appPrefs.hotkey_error ? 'var(--bad, #e66)' : '';
  $('#swTray').classList.toggle('on', !!appPrefs.close_to_tray);
  $('#swAuto').classList.toggle('on', !!appPrefs.autostart);
  $('#swSound').classList.toggle('on', appPrefs.sound !== false);
  $('#soundVol').value = appPrefs.sound_volume ?? 50;
}
if (!QUICK) {
  /* the keys are read by a keyboard hook in the app (Windows hands some, like Alt+Space, to itself before the page) */
  let hkWaiting = false;
  /* the keys pressed for the shortcut also reach this button (it has focus): releasing Space or Enter would "click" it and
     start a second capture, so the keyboard never activates it; only the mouse does */
  $('#hkBtn').addEventListener('keydown', e => { if (e.key === ' ' || e.key === 'Enter') e.preventDefault(); });
  $('#hkBtn').addEventListener('keyup', e => { if (e.key === ' ' || e.key === 'Enter') e.preventDefault(); });
  $('#hkBtn').onclick = async e => {
    if (hkWaiting || (e && e.detail === 0)) return; // a second click, or a click made by the keyboard, must not start a capture
    hkWaiting = true;
    const b = $('#hkBtn'), old = b.textContent; b.textContent = 'Press the new shortcut…'; b.classList.add('primary'); b.blur();
    let a = null;
    try { a = await call('capture_hotkey'); } catch (err) { toast(errText(err)); }
    hkWaiting = false;
    b.classList.remove('primary');
    if (!a) { b.textContent = old; return; } // Escape or nothing pressed
    try {
      await call('set_hotkey', { accel: a });
      await saveAppSettings({ hotkey: a });
      toast('Search hotkey: ' + a);
    } catch (err) { toast(errText(err)); }
    syncAppControls();
  };
  $('#swTray').onclick = async () => { const on = !$('#swTray').classList.contains('on'); $('#swTray').classList.toggle('on', on); await saveAppSettings({ close_to_tray: on }); };
  $('#soundVol').onchange = async () => { await saveAppSettings({ sound_volume: +$('#soundVol').value }); call('preview_sound').catch(() => { }); }; // the sound plays once at the new level
  $('#swSound').onclick = async () => { const on = !$('#swSound').classList.contains('on'); $('#swSound').classList.toggle('on', on); await saveAppSettings({ sound: on }); };
  $('#swAuto').onclick = async () => {
    const on = !$('#swAuto').classList.contains('on');
    try { await call('set_autostart', { enabled: on }); $('#swAuto').classList.toggle('on', on); } catch (e) { fail(e); }
  };
}

/* ---------- the Settings dialog: tabs, General defaults, About / diagnostics ---------- */
const setTabs = ['general', 'cloud', 'app', 'about'];
function showTab(t) {
  S.setTab = setTabs.includes(t) ? t : 'general';
  $$('#setTabs button').forEach(b => b.classList.toggle('on', b.dataset.t === S.setTab));
  $$('.setbody section').forEach(s => s.classList.toggle('on', s.dataset.p === S.setTab));
  if (S.setTab === 'about') loadAbout();
  if (S.setTab === 'cloud') { loadCloud(); loadPng(); loadSwarm(); }
}
$$('#setTabs button').forEach(b => b.onclick = () => showTab(b.dataset.t));
function openSettings(tab) {
  syncIxControls(); syncQuickSwitches(); syncAppControls();
  showTab(tab || S.setTab || 'general');
  $('#ovSettings').classList.add('show');
  clearInterval(openSettings.t); // the About page follows the scans while it is open
  openSettings.t = setInterval(() => { if (!$('#ovSettings').classList.contains('show')) clearInterval(openSettings.t); else if (S.setTab === 'about') loadAbout(); }, 2000);
}
if (!QUICK) $('#btnAppear').onclick = e => { e.stopPropagation(); openSettings(); };

function saveSearchSettings(patch) {
  S.settings = { ...S.settings, search: { ...(S.settings.search || {}), ...patch } };
  return call('set_settings', { settings: S.settings }).catch(fail);
}

/* About: versions, memory, one line per search index, and the same as text for a bug report */
const fmtMB = b => b >= 1073741824 ? (b / 1073741824).toFixed(2) + ' GB' : Math.round(b / 1048576).toLocaleString() + ' MB';
const fmtWhen = s => s ? new Date(s * 1000).toLocaleString() : 'not yet';
const fmtSecs = ms => ms ? (ms / 1000).toFixed(ms < 10000 ? 1 : 0) + ' s' : '—';
const fmtAgo = s => {
  if (!s) return 'not yet';
  const d = Math.max(0, Date.now() / 1000 - s);
  if (d < 60) return 'just now';
  const u = d < 3600 ? [Math.floor(d / 60), 'min'] : d < 86400 ? [Math.floor(d / 3600), 'h'] : [Math.floor(d / 86400), 'd'];
  return `${u[0]} ${u[1]} ago`;
};
const IDX_ICONS = {
  mem: '<rect x="4" y="7" width="16" height="10" rx="2"/><path d="M8 7V4M12 7V4M16 7V4M8 20v-3M12 20v-3M16 20v-3"/>',
  scan: '<path d="M13 3L5 14h6l-1 7 8-11h-6z"/>',
  time: '<circle cx="12" cy="12" r="8"/><path d="M12 8v4l3 2"/>',
  live: '<path d="M4 12a8 8 0 0 1 14-5M20 12a8 8 0 0 1-14 5M18 3v4h-4M6 21v-4h4"/>',
};
const idxIcon = k => `<svg viewBox="0 0 24 24">${IDX_ICONS[k]}</svg>`;
function idxTile(i) {
  const st = i.state === 'ready' ? 'ok' : i.state === 'error' ? 'bad' : i.state === 'building' ? 'warn' : '';
  const kv = (ic, label, val, cls = '') => `<div>${idxIcon(ic)}<span>${label}</span><b class="${cls}" title="${esc(val)}">${esc(val)}</b></div>`;
  return `<div class="itile"><div class="ihead"><span class="idot ${st}"></span><b class="inm" title="${esc(i.label)}">${esc(i.label)}</b><span class="ipill ${st}">${esc(i.state.charAt(0).toUpperCase() + i.state.slice(1))}</span></div>
    <div class="ibig">${i.items.toLocaleString()}<small>items</small></div>
    <div class="ikv">${kv('mem', 'Memory', fmtMB(i.memory_bytes))}${kv('scan', 'Last scan', fmtSecs(i.scan_ms), '')}${kv('time', 'Updated', fmtAgo(i.scanned_at))}<div class="ilive${i.live_updates ? ' on' : ''}" data-live="${esc(i.location)}" data-on="${i.live_wanted ? 1 : 0}" role="button" tabindex="0" title="${i.live_wanted ? 'Click to turn live updates off' : 'Click to turn live updates on (rescans the drive)'}">${idxIcon('live')}<span>Live updates</span><b>${i.live_updates ? 'On' : i.live_wanted && i.state === 'ready' ? 'Starting…' : 'Off'}</b></div></div>
    ${i.scan_method === 'ntfs-mft' || i.dead_items ? `<div class="inote">${i.scan_method === 'ntfs-mft' ? 'NTFS fast scan' : ''}${i.scan_method === 'ntfs-mft' && i.dead_items ? ' · ' : ''}${i.dead_items ? `${i.dead_items.toLocaleString()} removed items pending cleanup` : ''}</div>` : ''}
    ${i.scan_note ? `<div class="inote">${esc(i.scan_note)}</div>` : ''}${i.last_error ? `<div class="inote bad">${esc(i.last_error)}</div>` : ''}</div>`;
}
async function loadAbout() {
  let d;
  try { d = S.diag = await call('diagnostics'); } catch (e) { return; }
  $('#abVersion').textContent = `Block ${d.version}` + (d.admin ? ' · running as Administrator' : '');
  $('#abAdmin').style.display = d.admin ? 'none' : '';
  $('#abDir').textContent = d.data_dir;
  $('#abMem').textContent = `Block is using ${fmtMB(d.working_set_bytes)} of memory`;
  $('#abIdx').innerHTML = d.indexes.length ? `<div class="itiles">${d.indexes.map(idxTile).join('')}</div>` : '<div style="color:var(--muted)">No search index is running.</div>';
  $$('#abIdx [data-live]').forEach(el => {
    const toggle = async () => { try { await call('set_index_live', { location: el.dataset.live, on: el.dataset.on !== '1' }); setTimeout(loadAbout, 400); } catch (e) { fail(e); } };
    el.onclick = toggle; el.onkeydown = e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); toggle(); } };
  });
}
$('#abAdmin').onclick = () => call('relaunch_admin').catch(fail);
$('#abOpen').onclick = async () => { // Block's own folder, shown in Block
  try { const hit = pcPlace(await call('data_folder')); if (!hit) return; $('#ovSettings').classList.remove('show'); await reveal(hit); } catch (e) { fail(e); }
};
$('#abCopy').onclick = async () => {
  await loadAbout();
  const d = S.diag; if (!d) return;
  const lines = [
    `Block ${d.version}, administrator: ${d.admin ? 'yes' : 'no'}, memory ${fmtMB(d.working_set_bytes)}`,
    `data folder: ${d.data_dir}`,
    `indexing enabled: ${d.index_enabled}`,
    ...d.indexes.map(i => `index ${i.label} [${i.location}]: ${i.state}, ${i.items} items, ${fmtMB(i.memory_bytes)} in memory, file ${fmtMB(i.file_bytes)}, last scan ${fmtSecs(i.scan_ms)} (${i.scan_method || 'none yet'}) at ${fmtWhen(i.scanned_at)}, live updates ${i.live_updates ? 'on' : 'off'}, ${i.dead_items} dead` + (i.scan_note ? `, NOTE: ${i.scan_note}` : '') + (i.last_error ? `, ERROR: ${i.last_error}` : '')),
    ...S.locs.map(l => `location ${l.id}: ${l.label}, ${l.kind}${l.connected ? ', connected' : ''}${l.free != null ? ', free ' + fmtMB(l.free) : ''}`),
    `settings: ${JSON.stringify({ index: S.settings.index, search: S.settings.search, app: S.settings.app, quick: S.settings.quick })}`,
    `hotkey: ${appPrefs.hotkey || 'none'}${appPrefs.hotkey_error ? ' (' + appPrefs.hotkey_error + ')' : ''}, close to tray: ${appPrefs.close_to_tray}, start with Windows: ${appPrefs.autostart}`,
  ];
  try { await navigator.clipboard.writeText(lines.join('\n')); toast('Diagnostics copied'); } catch (e) { toast('Could not copy: ' + errText(e)); }
};

/* ---------- search helpers: syntax help, "in files" toggle, saved and recent searches ---------- */
const FILTER_WORD = /^(ext|size|date|dm|len|attrib|parent|infolder|folder|file|path|case|nocase|ww|noww|regex|noregex|nopath|diacritics|nodiacritics):/i;
/* With "In files" on, the plain words become the text to look for inside the files; filters stay filters. */
function effQuery(raw) {
  if (!S.contentOn || /(^|\s)content:\S/i.test(raw)) return raw;
  const toks = raw.match(/(?:[^\s"]+|"[^"]*")+/g) || [], keep = [], words = [];
  for (const t of toks) (t.startsWith('"') || !FILTER_WORD.test(t) ? words : keep).push(t.replace(/"/g, ''));
  return (keep.join(' ') + ` content:"${words.join(' ').replace(/"/g, '')}"`).trim();
}
function placePop(el, anchor) {
  const r = anchor.getBoundingClientRect();
  el.style.left = Math.max(8, Math.min(r.right - el.offsetWidth, innerWidth - el.offsetWidth - 8)) + 'px';
  el.style.top = (r.bottom + 6) + 'px';
}
function togglePop(id, anchor, build) {
  const el = $('#' + id), open = el.classList.contains('show');
  $$('.spop').forEach(p => p.classList.remove('show'));
  if (open) return;
  if (build) build(el);
  el.classList.add('show'); placePop(el, anchor);
}
$('#btnHelp').onclick = e => { e.stopPropagation(); togglePop('helpPop', $('#btnHelp')); };
$('#btnContent').onclick = () => { S.contentOn = !S.contentOn; $('#btnContent').classList.toggle('on', S.contentOn); if (S.q) runSearch(); };
document.addEventListener('mousedown', e => { if (!e.target.closest('.spop, #btnHelp, #btnStar')) $$('.spop').forEach(p => p.classList.remove('show')); });

const savedList = () => (S.settings.search && S.settings.search.saved) || [];
const recentList = () => (S.settings.search && S.settings.search.recent) || [];
function applySaved(s) {
  $$('.spop').forEach(p => p.classList.remove('show'));
  $('#search').value = s.query;
  if (s.scope) S.sMode = s.scope;
  if (s.sort) S.sort = s.sort;
  syncScope(); onSearchInput(); $('#search').focus();
}
function buildSaved(el) {
  const row = (kind, i, name, query) => `<div class="sr" data-k="${kind}" data-i="${i}"><span class="t">${esc(name)}</span>${name !== query ? `<span class="d">${esc(query)}</span>` : ''}<span class="x" data-x title="Remove">×</span></div>`;
  const saved = savedList(), recent = recentList();
  el.innerHTML = `<h5>Saved searches</h5>${saved.length ? saved.map((s, i) => row('s', i, s.name, s.query)).join('') : '<div class="none">Nothing saved yet.</div>'}
    <div class="act" id="spSave">★ Save the current search</div>
    <h5 style="margin-top:10px">Recent</h5>${recent.length ? recent.map((q, i) => row('r', i, q, q)).join('') : '<div class="none">Searches you make show up here.</div>'}
    ${recent.length ? '<div class="act" id="spClear">Clear recent searches</div>' : ''}`;
  el.onclick = e => {
    e.stopPropagation();
    if (e.target.id === 'spSave') {
      const q = S.q.trim(); if (!q) { toast('Type a search first'); return; }
      const so = sortOf(), s = { name: q.length > 40 ? q.slice(0, 40) + '…' : q, query: S.q, scope: S.sMode, sort: { key: so.key, desc: so.desc } };
      saveSearchSettings({ saved: [s, ...savedList().filter(x => !(x.query === s.query && x.scope === s.scope))] }).then(() => { buildSaved(el); placePop(el, $('#btnStar')); toast('Search saved'); });
      return;
    }
    if (e.target.id === 'spClear') { saveSearchSettings({ recent: [] }).then(() => { buildSaved(el); placePop(el, $('#btnStar')); }); return; }
    const r = e.target.closest('.sr'); if (!r) return;
    const i = +r.dataset.i, saved = r.dataset.k === 's';
    if (e.target.dataset.x !== undefined) {
      const list = (saved ? savedList() : recentList()).filter((_, j) => j !== i);
      saveSearchSettings(saved ? { saved: list } : { recent: list }).then(() => { buildSaved(el); placePop(el, $('#btnStar')); });
    } else if (saved) applySaved(savedList()[i]);
    else applySaved({ query: recentList()[i] });
  };
}
$('#btnStar').onclick = e => { e.stopPropagation(); togglePop('savedPop', $('#btnStar'), buildSaved); };
/* a search is remembered once it has settled for a moment (and has an answer): the last 20, newest first */
function noteRecent(q) {
  clearTimeout(noteRecent.t);
  noteRecent.t = setTimeout(() => {
    q = q.trim();
    if (q.length < 2 || q !== S.q.trim() || S.err || !(S.results && S.results.length || S.contentProg)) return;
    const list = [q, ...recentList().filter(x => x !== q)].slice(0, 20);
    if (list[0] === recentList()[0] && list.length === recentList().length) return;
    saveSearchSettings({ recent: list });
  }, 1500);
}
