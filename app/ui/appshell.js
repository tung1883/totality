/* The app shell: the quick search window (?mode=quick, summoned by the global hotkey) and the settings for living in
   the background (hotkey, close to tray, start with Windows). Loaded after app.js and shares its globals. */

/* ---------- quick search window ---------- */
const hitFull = h => isPc(h.location) ? h.location.slice(3) + '\\' + h.path.replace(/\//g, '\\') : (loc(h.location)?.label || h.location) + ':/' + h.path;
async function quickOpen(h, how = 'open') {
  const dir = pstr(hitDir(h));
  try {
    if (how === 'block') { await call('show_in_main', { hit: h }); return; }
    if (how === 'explorer') await call('reveal_item', { location: h.location, path: dir, name: h.name });
    else await call('open_item', { location: h.location, path: dir, name: h.name, with: false });
  } catch (e) { return fail(e); }
  call('hide_quick_window').catch(() => { });
}
async function quickCopyPath(h) {
  try { await navigator.clipboard.writeText(hitFull(h)); toast('Path copied'); } catch (e) { toast(hitFull(h)); }
}
async function quickProps(h) {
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
  m.innerHTML = '<div data-a="open"><span><b>Open</b></span><span class="kb">Enter</span></div><div data-a="block"><span>Open folder in Block</span><span class="kb">Ctrl+Enter</span></div><div data-a="explorer"><span>Show in Explorer</span><span class="kb">Shift+Enter</span></div><hr><div data-a="copy"><span>Copy path</span><span class="kb">Ctrl+C</span></div><div data-a="props"><span>Properties</span><span class="kb">Alt+Enter</span></div>';
  m.style.display = 'block'; m.style.left = Math.min(e.clientX, innerWidth - 270) + 'px'; m.style.top = Math.min(e.clientY, innerHeight - m.offsetHeight - 6) + 'px';
  m.onclick = ev => {
    const a = ev.target.closest('div[data-a]')?.dataset.a; m.style.display = 'none';
    if (a === 'copy') quickCopyPath(h); else if (a === 'props') quickProps(h); else if (a) quickOpen(h, a);
  };
}

if (QUICK) {
  document.documentElement.dataset.mode = 'quick';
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
      if (e.altKey) quickProps(h); else if (e.ctrlKey) quickOpen(h, 'block'); else if (e.shiftKey) quickOpen(h, 'explorer'); else quickOpen(h, 'open');
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'c' && !String(getSelection()).length && current()) {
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
}
if (!QUICK) {
  /* turn a key press into the text the shell plugin understands (`Ctrl+Alt+Space`) */
  const accelOf = e => {
    const k = e.code.startsWith('Key') ? e.code.slice(3) : e.code.startsWith('Digit') ? e.code.slice(5) : e.code.startsWith('Numpad') && e.code.length === 7 ? 'Num' + e.code.slice(6) : /^(F\d{1,2}|Space|Enter|Tab|Backspace|Delete|Insert|Home|End|PageUp|PageDown|ArrowUp|ArrowDown|ArrowLeft|ArrowRight|Escape)$/.test(e.code) ? e.code : null;
    if (!k || ['Control', 'Alt', 'Shift', 'Meta'].includes(e.key)) return null;
    const mods = [e.ctrlKey && 'Ctrl', e.altKey && 'Alt', e.shiftKey && 'Shift', e.metaKey && 'Super'].filter(Boolean);
    return mods.length ? [...mods, k].join('+') : '';
  };
  $('#hkBtn').onclick = () => {
    const b = $('#hkBtn'), old = b.textContent; b.textContent = 'Press the new shortcut…'; b.classList.add('primary');
    const stop = () => { document.removeEventListener('keydown', onKey, true); b.classList.remove('primary'); };
    const onKey = async e => {
      if (['Control', 'Alt', 'Shift', 'Meta'].includes(e.key)) return;
      e.preventDefault(); e.stopPropagation();
      if (e.key === 'Escape') { stop(); b.textContent = old; return; }
      const a = accelOf(e);
      if (a === null) return;
      if (a === '') { $('#hkStatus').textContent = 'Use Ctrl, Alt, Shift or Win together with a key'; return; }
      stop();
      try {
        await call('set_hotkey', { accel: a });
        await saveAppSettings({ hotkey: a });
        toast('Search hotkey: ' + a);
      } catch (err) { toast(errText(err)); }
      syncAppControls();
    };
    document.addEventListener('keydown', onKey, true);
  };
  $('#swTray').onclick = async () => { const on = !$('#swTray').classList.contains('on'); $('#swTray').classList.toggle('on', on); await saveAppSettings({ close_to_tray: on }); };
  $('#swAuto').onclick = async () => {
    const on = !$('#swAuto').classList.contains('on');
    try { await call('set_autostart', { enabled: on }); $('#swAuto').classList.toggle('on', on); } catch (e) { fail(e); }
  };
  $('#btnAppear').addEventListener('click', () => syncAppControls());
}
