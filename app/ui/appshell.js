/* The app shell: the quick search window (?mode=quick, summoned by the global hotkey) and the settings for living in
   the background (hotkey, close to tray, start with Windows). Loaded after app.js and shares its globals. */

/* ---------- quick search window ---------- */
const hitFull = h => isPc(h.location) ? h.location.slice(3) + '\\' + h.path.replace(/\//g, '\\') : (loc(h.location)?.label || h.location) + ':/' + h.path;
/* an app, a Settings page, a tool, a Totality command or the run row (`> text`) */
/* the folder shortcuts of the launcher (Downloads, Documents, Desktop, AppData, Startup, This PC, Recycle Bin) as a place in Totality */
/* 'C:\\Users\\x' as a place in Totality's list (the shape reveal() takes), or null when it is not on a drive letter */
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
  if (h.kind === 'disk') { try { await call('show_in_main', { hit: { location: h.diskLoc, path: '', name: h.name, is_dir: true } }); } catch (e) { fail(e); } return; }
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
  if (h.is_dir && how === 'open') how = 'totality'; // a folder opens in Totality (Windows would hand it to Explorer)
  const dir = pstr(hitDir(h));
  try {
    if (how === 'totality') { await call('show_in_main', { hit: h }); return; }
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
/* a right-click on a result opens the same action list as → */
function quickMenu(e, h) {
  e.preventDefault();
  openPanel(h);
}

/* ---------- the action list: → or Shift+Enter on a result, or a right-click (the actions themselves: quickactions.js) ---------- */
/* { hit, all, shown, idx, filter, query, placeholder, scroll,
     mode: 'list' | 'rename' (the box holds the new name) | 'confirm' (a Delete waits for a yes),
     levels: the lists under the one shown (the Windows menu and its submenus; ← goes back up), title, session } */
let QP = null;
const quickPanelOpen = () => !!QP;
/* what quickactions.js needs to know about a result */
function qaEnv(h) {
  const fh = h.launch && h.kind === 'folder' ? folderHit(h.id) : null;
  return {
    pc: !h.launch && isPc(h.location),
    canPreview: !h.launch && !h.is_dir && !!(window.quickLookCan && window.quickLookCan(h.name)),
    folderPath: h.launch && h.kind === 'disk' ? (isPc(h.diskLoc) ? h.diskLoc.slice(3) + '\\' : '') : fh && !fh.special ? hitFull(fh) : '',
    pinned: !h.launch && h.is_dir && (S.quick || []).some(q => q.kind === 'pin' && q.location === h.location && pstr(q.path).toLowerCase() === String(h.path).toLowerCase()),
  };
}
/* how often each action was used on each kind of item (this PC only: kept in the page's storage, shared by both windows) */
const USE_KEY = 'totality.qa.use';
try { // saved under the old name (Block), where "open in Block" was the action 'block'
  const old = localStorage.getItem('block.qa.use');
  if (old && !localStorage.getItem(USE_KEY)) localStorage.setItem(USE_KEY, old.split('"block"').join('"totality"'));
  localStorage.removeItem('block.qa.use');
} catch (e) { }
function actionUse() { try { return JSON.parse(localStorage.getItem(USE_KEY) || '{}') || {}; } catch (e) { return {}; } }
function noteActionUse(h, id) {
  if (id.startsWith('sh')) return; // the Windows menu's own entries change from item to item
  try {
    const all = actionUse(), k = QA.usageKey(h), m = all[k] || (all[k] = {});
    m[id] = (m[id] || 0) + 1;
    localStorage.setItem(USE_KEY, JSON.stringify(all));
  } catch (e) { /* storage unavailable: no habits remembered */ }
}
function openPanel(h) {
  if (!h) return;
  const all = QA.actionsFor(h, qaEnv(h)), input = $('#search');
  if (!all.length) return;
  QP = { hit: h, all, shown: all, idx: QA.preferredIndex(all, actionUse()[QA.usageKey(h)]), filter: '', query: input.value, placeholder: input.placeholder, scroll: $('#list').scrollTop, mode: 'list', levels: [], title: '', session: null };
  input.value = ''; input.placeholder = `Actions for ${h.name}`;
  drawPanel(); input.focus();
}
/* back to the results: the same query, the same row selected (or the one now in its place), the same scroll position */
function closePanel(keepQuery = true) {
  if (!QP) return;
  const p = QP, input = $('#search'); QP = null;
  input.placeholder = p.placeholder; input.readOnly = false;
  if (!keepQuery) return;
  input.value = p.query; input.setSelectionRange(input.value.length, input.value.length);
  const i = S.results ? S.results.indexOf(p.hit) : -1; // the results may have been replaced while the list was open
  const n = S.results ? S.results.length : 0;
  S.rs = new Set(i >= 0 ? [i] : n ? [Math.min(p.at ?? 0, n - 1)] : []);
  if (!S.results) { renderList(); return; }
  renderResults(false); $('#list').scrollTop = p.scroll; drawResults(); updateResultsStatus();
}
/* a list under the current one (a submenu of the Windows menu); ← comes back */
function pushLevel(title, list) {
  if (!list.length) { toast('Nothing in this menu'); return; }
  const { all, shown, idx, filter, title: t } = QP;
  QP.levels.push({ all, shown, idx, filter, title: t });
  Object.assign(QP, { all: list, shown: list, idx: 0, filter: '', title: t ? `${t} › ${title}` : title });
  $('#search').value = ''; drawPanel();
}
function backLevel() {
  if (!QP.levels.length) return closePanel();
  Object.assign(QP, QP.levels.pop());
  const input = $('#search'); input.value = QP.filter; drawPanel();
}
/* out of renaming or of a Delete's question, back to the list as it was */
function listMode() {
  const input = $('#search');
  QP.mode = 'list'; input.readOnly = false; input.value = QP.filter; input.setSelectionRange(input.value.length, input.value.length);
  drawPanel();
}
function drawPanel() {
  const h = QP.hit, L = $('#list');
  let rows = '', group = null;
  if (QP.mode === 'rename') rows = '<div class="none">Type the new name, then Enter. Esc to cancel.</div>';
  else if (QP.mode === 'confirm') {
    const what = h.is_dir ? `“${esc(h.name)}” and everything in it` : `“${esc(h.name)}”`;
    rows = `<div class="qai sel danger" data-confirm="1"><span>Delete ${what}? Enter moves it to the Recycle Bin.</span><span class="kb">Esc to cancel</span></div>`;
  } else {
    QP.shown.forEach((x, i) => {
      if (!QP.filter && group !== null && x.group !== group) rows += '<hr>';
      group = x.group;
      rows += `<div class="qai${i === QP.idx ? ' sel' : ''}${x.danger ? ' danger' : ''}" data-i="${i}"><span>${esc(x.label)}</span><span class="kb">${esc(x.kb)}</span></div>`;
    });
    if (!QP.shown.length) rows = '<div class="none">No action matches</div>';
  }
  const icon = h.launch ? launchIcon(h) : thumbSpan('th', h, h.location, hitDir(h));
  const where = QP.title || (h.launch ? h.label : hitFull(h));
  $('#lhead').style.display = 'none';
  L.innerHTML = `<div class="qact"><div class="qah">${icon}<div><b>${esc(h.name)}</b><small>${esc(where)}</small></div></div>${rows}</div>`;
  L.querySelector('.qai.sel')?.scrollIntoView({ block: 'nearest' });
  if (h.launch) loadLaunchIcons(); else watchThumbs();
}
async function commitRename() {
  const h = QP.hit, input = $('#search'), name = input.value.trim(), dir = pstr(hitDir(h));
  if (!name || name === h.name) return listMode();
  if (/[\\/:*?"<>|]/.test(name)) return toast('A name cannot contain \\ / : * ? " < > |');
  try { await call('rename_item', { location: h.location, path: dir, old: h.name, new: name }); } catch (e) { return fail(e); }
  h.name = name; h.path = dir ? `${dir}/${name}` : name; h.ranges = null; // the result shows the new name from now on
  QP.all = QP.shown = QA.actionsFor(h, qaEnv(h)); QP.filter = ''; QP.idx = 0;
  listMode(); toast('Renamed');
}
async function confirmDelete() {
  const h = QP.hit;
  try { await call('delete', { location: h.location, path: pstr(hitDir(h)), names: [h.name] }); } catch (e) { listMode(); return fail(e); }
  const i = S.results ? S.results.indexOf(h) : -1;
  if (i >= 0) { S.results.splice(i, 1); S.total = Math.max(0, (S.total || 1) - 1); QP.at = i; } // the next result takes its place
  closePanel(); toast(`Moved “${h.name}” to the Recycle Bin`);
}
async function copyText(text, msg) {
  try { await navigator.clipboard.writeText(text); toast(msg); } catch (e) { toast(text); }
}
/* run one action of result `h` (ids: quickactions.js) */
async function runAction(id, h) {
  const dir = h.launch ? '' : pstr(hitDir(h)), hide = () => call('hide_quick_window').catch(() => { });
  // these happen inside the list (F2 from the results opens it first)
  if (['rename', 'delete', 'winmenu'].includes(id) && (!QP || QP.hit !== h)) openPanel(h);
  noteActionUse(h, id);
  try {
    if (id.startsWith('sh:')) { // an entry of the Windows menu: Windows runs it (it may open its own window)
      await call('shell_menu_invoke', { session: QP.session, id: +id.slice(3) }); return hide();
    }
    if (id.startsWith('shsub:') || id.startsWith('shx:')) { // a submenu: listed already, or read from Windows now
      const a = QP.all.find(x => x.id === id), title = a ? a.label.replace(/ ›$/, '') : '';
      const items = id.startsWith('shsub:') ? (a && a.sub) || [] : await call('shell_menu_expand', { session: QP.session, idx: +id.slice(4) });
      return pushLevel(title, QA.shellActions(items));
    }
    switch (id) {
      case 'rename': {
        QP.mode = 'rename';
        const input = $('#search'), [from, to] = QA.renameSelection(h.name, h.is_dir);
        input.value = h.name; drawPanel(); input.focus(); input.setSelectionRange(from, to);
        return;
      }
      case 'delete': QP.mode = 'confirm'; $('#search').readOnly = true; return drawPanel();
      case 'pin': case 'unpin': {
        const added = id === 'pin' ? await call('add_pin', { location: h.location, path: h.path }) : (await call('remove_pin', { location: h.location, path: h.path }), false);
        S.quick = await call('quick_access').catch(() => S.quick);
        if (QP) { QP.all = QP.shown = QA.actionsFor(h, qaEnv(h)); QP.filter = ''; QP.idx = 0; $('#search').value = ''; drawPanel(); }
        return toast(id === 'unpin' ? `“${h.name}” is off Totality's sidebar` : added ? `“${h.name}” is in Totality's sidebar` : `“${h.name}” was already in Totality's sidebar`);
      }
      case 'target': await call('show_shortcut_target', { location: h.location, path: dir, name: h.name }); return hide();
      case 'moveto': case 'copyto': // the main window's destination picker (this window hides when it loses focus)
        return call('act_in_main', { hit: h, action: id });
      case 'winmenu': {
        const r = await call('shell_menu_items', { location: h.location, path: dir, names: [h.name] });
        if (!r || !r.items || !r.items.length) return toast('Windows has no menu for this item');
        QP.session = r.session;
        return pushLevel('Windows menu', QA.shellActions(r.items));
      }
      case 'open': return h.launch ? quickLaunch(h, false) : quickOpen(h, 'open');
      case 'totality': return h.launch ? quickLaunch(h, false) : quickOpen(h, 'totality');
      case 'admin':
        if (h.launch) return quickLaunch(h, true);
        await call('run_item_as_admin', { location: h.location, path: dir, name: h.name }); return hide();
      case 'openwith': await call('open_item', { location: h.location, path: dir, name: h.name, with: true }); return hide();
      case 'edit': await call('edit_item', { location: h.location, path: dir, name: h.name }); return hide();
      case 'preview': return window.quickLookItem && window.quickLookItem(h);
      case 'explorer':
        if (h.kind === 'disk') await call('show_in_explorer', { location: h.diskLoc, path: '', name: null });
        else if (h.launch) await call('launcher_run', { id: h.id, admin: false }); // a folder shortcut (shell:Downloads) opens in Explorer
        else if (h.is_dir) await call('show_in_explorer', { location: h.location, path: h.path, name: null });
        else await call('show_in_explorer', { location: h.location, path: dir, name: h.name });
        return hide();
      case 'terminal': case 'terminaladmin':
        await call('open_terminal', { location: h.location, path: h.path, admin: id === 'terminaladmin' }); return hide();
      case 'search': { // keep typing to search inside the folder
        closePanel(false);
        const input = $('#search'); input.value = QA.folderQuery(hitFull(h)); input.focus(); input.setSelectionRange(input.value.length, input.value.length);
        return onSearchInput();
      }
      case 'copypath': return h.launch ? copyText(qaEnv(h).folderPath, 'Path copied') : quickCopyPath(h);
      case 'copyname': return copyText(h.name, 'Name copied');
      case 'copydir': return copyText(hitFull(h).slice(0, -h.name.length).replace(/[\\/]$/, ''), 'Folder path copied');
      case 'copyfile':
        await call('copy_files_to_clipboard', { location: h.location, path: dir, names: [h.name] });
        return toast('File copied: paste it in Explorer, a mail or a chat');
      case 'copylink': return copyText(await call('launcher_target', { id: h.id }), 'Link copied');
      case 'props': return quickProps(h);
      case 'location': await call('launcher_show_location', { id: h.id }); return hide();
      case 'uninstall': await call('launcher_run_text', { text: 'ms-settings:appsfeatures', admin: false }); return hide();
    }
  } catch (e) { fail(e); }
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
  // shown again: start from the results, not from an action list left open last time
  T.event.listen('quick:shown', e => { if (QP) closePanel(); focusSearch(e.payload && e.payload.query); });
  T.event.listen('sidebar:changed', async () => { S.quick = await call('quick_access').catch(() => S.quick); }); // for "Add to / Remove from Totality's sidebar"
  const current = () => S.results && S.results[S.rs.size ? Math.min(...S.rs) : 0];
  /* capture phase: these keys belong to the quick window, not to the page's own handlers. What each one does is decided
     by quickactions.js (keyEffect); this only carries it out. */
  document.addEventListener('keydown', e => {
    if (window.quickLookOpen && window.quickLookOpen()) return; // the file viewer has its own keys (Esc closes it)
    if (e.key === 'Escape' && $('.overlay.show')) {
      e.preventDefault(); e.stopImmediatePropagation(); $$('.overlay').forEach(o => o.classList.remove('show')); return;
    }
    const input = $('#search'), inBox = document.activeElement === input, len = input.value.length;
    const fx = QA.keyEffect({ key: e.key, ctrl: e.ctrlKey || e.metaKey, shift: e.shiftKey, alt: e.altKey }, {
      panel: !!QP, mode: QP ? QP.mode : undefined,
      caretAtEnd: !inBox || (input.selectionStart === len && input.selectionEnd === len),
      caretAtStart: !inBox || (input.selectionStart === 0 && input.selectionEnd === 0),
      filter: QP ? input.value : '',
      hasHit: !!current(),
      hasSelection: !!String(getSelection()).length || (inBox && input.selectionStart !== input.selectionEnd),
    });
    if (!fx) return;
    e.preventDefault(); e.stopImmediatePropagation();
    switch (fx.type) {
      case 'hide': call('hide_quick_window').catch(() => { }); break;
      case 'open': openPanel(current()); break;
      case 'back': backLevel(); break;
      case 'commit': commitRename(); break;
      case 'confirm': confirmDelete(); break;
      case 'cancel': listMode(); break;
      case 'ignore': break;
      case 'up': case 'down':
        if (QP.shown.length) { QP.idx = QA.moveIndex(QP.idx, QP.shown.length, fx.type === 'up' ? -1 : 1); drawPanel(); }
        break;
      case 'run': if (QP.shown[QP.idx]) runAction(QP.shown[QP.idx].id, QP.hit); break;
      case 'shortcut': {
        const h = QP ? QP.hit : current(), act = QA.resolveShortcut(QP ? QP.all : QA.actionsFor(h, qaEnv(h)), fx.id);
        if (act) runAction(act.id, h);
        break;
      }
    }
  }, true);
  /* with the action list open, the search box filters the actions instead of searching */
  document.addEventListener('input', e => {
    if (!QP || e.target.id !== 'search') return;
    e.stopImmediatePropagation(); // never a search while the list is open
    if (QP.mode !== 'list') return; // the box holds the new name
    QP.filter = e.target.value; QP.shown = QA.filterActions(QP.all, QP.filter); QP.idx = 0; drawPanel();
  }, true);
  $('#list').addEventListener('click', e => {
    const r = QP && e.target.closest('.qai'); if (!r) return;
    if (r.dataset.confirm) return confirmDelete();
    if (QP.mode === 'list' && QP.shown[+r.dataset.i]) runAction(QP.shown[+r.dataset.i].id, QP.hit);
  });
  $('#list').addEventListener('mousemove', e => {
    const r = QP && QP.mode === 'list' && e.target.closest('.qai[data-i]'); if (!r || +r.dataset.i === QP.idx) return;
    QP.idx = +r.dataset.i; $$('#list .qai').forEach(x => x.classList.toggle('sel', +x.dataset.i === QP.idx));
  });
  /* keep the search box focused so the arrow keys always work */
  document.addEventListener('click', e => { if (!e.target.closest('input,textarea,.overlay,#ctx')) $('#search').focus(); });
  $('#prOk').addEventListener('click', () => $('#search').focus());
  window.addEventListener('focus', () => $('#search').focus());
} else {
  /* the quick window asked for an item to be opened in this window */
  T.event.listen('main:reveal', e => { if (e.payload) reveal(e.payload); });
  /* a folder was pinned or unpinned (here or in the search window): the sidebar shows it */
  T.event.listen('sidebar:changed', async () => { S.quick = await call('quick_access').catch(() => S.quick); renderTree(); });
  /* the quick window handed over an action that needs this window: Move to / Copy to pick their destination here */
  T.event.listen('main:act', async e => {
    const p = e.payload || {}; if (!p.hit) return;
    await reveal(p.hit);
    if (p.action === 'copyto' || p.action === 'moveto') openCopyTo(p.action === 'moveto');
  });
  T.event.listen('main:settings', () => openSettings());
  /* closed to the tray: the next time it opens it starts over (home folder, no viewer, no playing media) */
  T.event.listen('main:hidden', () => { resetToStart().catch(() => { }); });
}

/* ---------- background settings (main window) ---------- */
const appPrefs = {};
const appOpts = () => ({ ...(S.settings.app || {}) });
function saveAppSettings(patch) {
  S.settings = { ...S.settings, app: { ...appOpts(), ...patch } };
  return call('set_settings', { settings: S.settings }).catch(fail);
}
/* the terminal "Open terminal here" starts. Windows Terminal is offered only when installed; Automatic stays short in the
   list, and the line under the label says what it uses on this PC */
function syncTermNote() {
  const wt = !!(S.info && S.info.windows_terminal), term = $('#termSel');
  term.querySelector('[value=wt]').hidden = !wt;
  const saved = appOpts().terminal || 'auto';
  term.value = saved === 'wt' && !wt ? 'auto' : saved; // a Windows Terminal since uninstalled: what runs is Automatic's choice
  $('#termNote').textContent = term.value === 'auto' ? `Automatic uses ${wt ? 'Windows Terminal' : 'PowerShell'}` : '';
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
  syncTermNote();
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
  $('#termSel').onchange = async () => { await saveAppSettings({ terminal: $('#termSel').value }); syncTermNote(); };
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
  $('#abVersion').textContent = `Totality ${d.version}` + (d.admin ? ' · running as Administrator' : '');
  $('#abAdmin').style.display = d.admin ? 'none' : '';
  $('#abDir').textContent = d.data_dir;
  $('#abMem').textContent = `Totality is using ${fmtMB(d.working_set_bytes)} of memory`;
  $('#abIdx').innerHTML = d.indexes.length ? `<div class="itiles">${d.indexes.map(idxTile).join('')}</div>` : '<div style="color:var(--muted)">No search index is running.</div>';
  $$('#abIdx [data-live]').forEach(el => {
    const toggle = async () => { try { await call('set_index_live', { location: el.dataset.live, on: el.dataset.on !== '1' }); setTimeout(loadAbout, 400); } catch (e) { fail(e); } };
    el.onclick = toggle; el.onkeydown = e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); toggle(); } };
  });
}
$('#abAdmin').onclick = () => call('relaunch_admin').catch(fail);
$('#abOpen').onclick = async () => { // Totality's own folder, shown in Totality
  try { const hit = pcPlace(await call('data_folder')); if (!hit) return; $('#ovSettings').classList.remove('show'); await reveal(hit); } catch (e) { fail(e); }
};
$('#abCopy').onclick = async () => {
  await loadAbout();
  const d = S.diag; if (!d) return;
  const lines = [
    `Totality ${d.version}, administrator: ${d.admin ? 'yes' : 'no'}, memory ${fmtMB(d.working_set_bytes)}`,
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

/* ---------- the page check ---------- */
/* each time a window is shown the app asks its page whether it still works (webguard.rs); no answer and the page is loaded
   again. Last in this file, so a page that answers has everything above in place. */
T.event.listen('page:ping', e => { call('page_alive', { n: e.payload }).catch(() => { }); });
