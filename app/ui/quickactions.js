/* The quick window's action list (→, Shift+Enter or a right-click on a result): which actions a result has, how typing
   filters them, and what each key means while the list is open or closed. Plain logic with no page and no calls, so
   it is tested on its own: `tools/test-ui.ps1`. appshell.js draws the list and runs the actions. */
(function (root) {
  /* files Windows can start elevated (a .ps1 through PowerShell); kept the same as totality-win's actions.rs */
  const ADMIN_EXT = ['exe', 'msi', 'bat', 'cmd', 'lnk', 'msc', 'cpl', 'ps1'];
  /* text files "Edit" opens (the file viewer shows the same ones as text) */
  const TEXT_EXT = 'txt md log json csv tsv xml yml yaml toml ini cfg conf rs js mjs ts tsx jsx py c h cpp hpp cs java go rb php sh bat cmd ps1 html htm css scss sql lua kt swift gitignore env reg'.split(' ');

  /* one key per action, the same everywhere: in the results, in the list, and shown beside the action */
  const KB = { open: 'Enter', block: 'Ctrl+Enter', props: 'Alt+Enter', admin: 'Ctrl+Shift+Enter', copypath: 'Ctrl+C', copyfile: 'Ctrl+Shift+C', rename: 'F2' };

  const extOf = name => { const i = String(name).lastIndexOf('.'); return i > 0 ? name.slice(i + 1).toLowerCase() : ''; };
  const a = (id, label, group, danger) => ({ id, label, group, kb: KB[id] || '', ...(danger ? { danger: true } : {}) });
  /* what changes an item on this PC; Delete last, and it asks first */
  const changeActions = () => [a('rename', 'Rename', 'change'), a('moveto', 'Move to…', 'change'), a('copyto', 'Copy to…', 'change'), a('delete', 'Delete', 'change', true)];

  /* The actions of result `h`, in order. `env`: { pc (the item is on this PC), canPreview (the file viewer shows it),
     folderPath (a launcher folder's real path, '' for This PC and the Recycle Bin), pinned (the folder is in Totality's
     sidebar) }. Actions that cannot apply are left out rather than shown greyed. */
  function actionsFor(h, env = {}) {
    if (!h) return [];
    if (h.launch) return launchActions(h, env);
    const pc = !!env.pc, ext = extOf(h.name), out = [];
    if (h.is_dir) {
      out.push(a('totality', 'Open in Totality', 'open'));
      if (pc) out.push(a('explorer', 'Open in Explorer', 'open'), a('terminal', 'Open terminal here', 'open'), a('terminaladmin', 'Open terminal here as administrator', 'open'));
      out.push(a('search', 'Search in this folder', 'look'));
      out.push(a('copypath', 'Copy path', 'copy'), a('copyname', 'Copy name', 'copy'));
      if (pc) out.push(...changeActions());
      out.push(env.pinned ? a('unpin', "Remove from Totality's sidebar", 'more') : a('pin', "Add to Totality's sidebar", 'more'));
      if (pc) out.push(a('winmenu', 'Windows menu…', 'more'));
      out.push(a('props', 'Properties', 'more'));
      out[0].kb = 'Enter'; // a folder's Enter opens it in Totality
      return out;
    }
    out.push(a('open', 'Open', 'open'));
    if (pc && ADMIN_EXT.includes(ext)) out.push(a('admin', 'Run as administrator', 'open'));
    if (pc) out.push(a('openwith', 'Open with…', 'open'));
    if (pc && TEXT_EXT.includes(ext)) out.push(a('edit', 'Edit', 'open'));
    if (env.canPreview) out.push(a('preview', 'Preview', 'look'));
    out.push(a('totality', 'Show in Totality', 'look'));
    if (pc) out.push(a('explorer', 'Show in Explorer', 'look'));
    if (pc && ext === 'lnk') out.push(a('target', "Open target's folder", 'look'));
    out.push(a('copypath', 'Copy path', 'copy'), a('copyname', 'Copy name', 'copy'), a('copydir', 'Copy folder path', 'copy'));
    if (pc) out.push(a('copyfile', 'Copy file', 'copy'), ...changeActions(), a('winmenu', 'Windows menu…', 'more'));
    out.push(a('props', 'Properties', 'more'));
    return out;
  }

  function launchActions(h, env) {
    const out = [];
    switch (h.kind) {
      case 'app':
        out.push(a('open', 'Open', 'open'), a('admin', 'Run as administrator', 'open'));
        if (h.has_file) out.push(a('location', 'Open file location', 'look'));
        out.push(a('uninstall', 'Uninstall…', 'more'));
        break;
      case 'tool':
        out.push(a('open', 'Open', 'open'), a('admin', 'Run as administrator', 'open'));
        break;
      case 'control':
        out.push(a('open', 'Open', 'open'), a('admin', 'Run as administrator', 'open'), a('copylink', 'Copy link', 'copy'));
        break;
      case 'setting':
        out.push(a('open', 'Open', 'open'), a('copylink', 'Copy link', 'copy'));
        break;
      case 'folder':
        out.push(a('open', 'Open in Totality', 'open'), a('explorer', 'Open in Explorer', 'open'));
        if (env.folderPath) out.push(a('copypath', 'Copy path', 'copy'));
        break;
      case 'disk': // a drive or a Mac disk: it opens in Totality; Explorer and the path only exist for a Windows drive
        out.push(a('open', 'Open in Totality', 'open'));
        if (env.folderPath) out.push(a('explorer', 'Open in Explorer', 'open'), a('copypath', 'Copy path', 'copy'));
        out.push(a('copyname', 'Copy name', 'copy'));
        break;
      case 'run':
        if (!h.runText) break;
        out.push(a('open', 'Run', 'open'), a('admin', 'Run as administrator', 'open'));
        break;
      default: // Totality's own commands
        out.push(a('open', 'Run', 'open'));
    }
    return out;
  }

  /* Typing in the list narrows it: the label starts with the text, then a word of it does, then it contains it
     anywhere. Case and accents do not matter. */
  const fold = s => String(s).normalize('NFD').replace(/[̀-ͯ]/g, '').toLowerCase();
  function filterActions(list, text) {
    const t = fold(text).trim();
    if (!t) return list.slice();
    const rank = label => {
      const l = fold(label);
      if (l.startsWith(t)) return 0;
      if (l.split(/[^a-z0-9]+/).some(w => w.startsWith(t))) return 1;
      return l.includes(t) ? 2 : -1;
    };
    return list.map((x, i) => ({ x, i, r: rank(x.label) })).filter(o => o.r >= 0).sort((p, q) => p.r - q.r || p.i - q.i).map(o => o.x);
  }

  /* The action a shortcut runs for this list. Enter and Ctrl+Enter fall back to the first action (an app's Ctrl+Enter
     opens it, as before); any other shortcut does nothing where its action does not apply. */
  function resolveShortcut(list, id) {
    const hit = list.find(x => x.id === id);
    if (hit) return hit;
    return (id === 'open' || id === 'totality') && list.length ? list[0] : null;
  }

  /* Which shortcut a key press is, if any. */
  function shortcutOf(k) {
    const key = String(k.key || '');
    if (key === 'F2' && !k.ctrl && !k.alt && !k.shift) return 'rename';
    if (key === 'Enter' && !k.alt) return k.ctrl && k.shift ? 'admin' : k.ctrl ? 'totality' : k.shift ? null : 'open';
    if (key === 'Enter' && k.alt && !k.ctrl && !k.shift) return 'props';
    if (key.toLowerCase() === 'c' && k.ctrl && !k.alt) return k.shift ? 'copyfile' : 'copypath';
    return null;
  }

  /* What a key does. `s`: { panel (the list is open), mode (with the list open: 'list', 'rename' while the box holds the
     new name, 'confirm' while a Delete waits for a yes), caretAtEnd / caretAtStart (in the search box), filter (the
     text typed in the list), hasHit (a result is selected), hasSelection (text is selected in the box) }. Returns
     { type: 'open' | 'back' | 'hide' | 'up' | 'down' | 'run' | 'shortcut' | 'commit' | 'confirm' | 'cancel' | 'ignore',
     id? } ('ignore': swallow the key), or null: leave the key alone. */
  function keyEffect(k, s) {
    const key = k.key, plain = !k.ctrl && !k.alt && !k.shift;
    if (s.panel && s.mode === 'rename') { // the box is the name being edited: every other key edits it
      if (key === 'Enter' && plain) return { type: 'commit' };
      if (key === 'Escape') return { type: 'cancel' };
      return null;
    }
    if (s.panel && s.mode === 'confirm') { // only yes or no
      if (key === 'Enter' && plain) return { type: 'confirm' };
      if (key === 'Escape' || (key === 'ArrowLeft' && plain)) return { type: 'cancel' };
      return { type: 'ignore' };
    }
    if (!s.panel) {
      if (key === 'Escape') return { type: 'hide' };
      if (!s.hasHit) return null;
      if (key === 'ArrowRight' && plain && s.caretAtEnd) return { type: 'open' };
      if (key === 'Enter' && k.shift && !k.ctrl && !k.alt) return { type: 'open' };
      const id = shortcutOf(k);
      if (id === 'copypath' || id === 'copyfile') return s.hasSelection ? null : { type: 'shortcut', id }; // Ctrl+C on selected text copies the text
      return id ? { type: 'shortcut', id } : null;
    }
    if (key === 'Escape') return { type: 'back' };
    if (key === 'ArrowLeft' && plain && (!s.filter || s.caretAtStart)) return { type: 'back' };
    if (key === 'ArrowUp' && plain) return { type: 'up' };
    if (key === 'ArrowDown' && plain) return { type: 'down' };
    if (key === 'Enter' && plain) return { type: 'run' };
    const id = shortcutOf(k);
    if (id && id !== 'open' && !((id === 'copypath' || id === 'copyfile') && s.hasSelection)) return { type: 'shortcut', id };
    return null;
  }

  /* the next highlighted row, wrapping around */
  const moveIndex = (i, n, d) => (n ? (i + d + n) % n : 0);

  /* "Search in this folder": the query that searches below `full` (a Windows path), ready for more words */
  const folderQuery = full => `infolder:"${String(full).replace(/"/g, '')}" `;

  /* Rename selects the name without its extension, as Explorer does (all of a folder's name, or of `.gitignore`) */
  function renameSelection(name, isDir) {
    const dot = String(name).lastIndexOf('.');
    return [0, !isDir && dot > 0 ? dot : String(name).length];
  }

  /* The entries of an item's Windows menu (shell_menu_items / shell_menu_expand) as actions: `sh:<id>` runs one, a
     submenu opens with `shsub:<n>` (its entries listed) or `shx:<idx>` (read from Windows when opened). Greyed-out
     entries are left out; Windows' separators become the gaps between groups. */
  function shellActions(items) {
    const out = []; let g = 0;
    for (const [n, i] of (items || []).entries()) {
      if (i.sep) { g++; continue; }
      if (i.disabled || !i.label) continue;
      const group = 'shell' + g;
      if (i.sub && i.sub.length) out.push({ id: `shsub:${n}`, label: i.label + ' ›', group, kb: '', sub: i.sub });
      else if (i.expand) out.push({ id: `shx:${i.expand}`, label: i.label + ' ›', group, kb: '' });
      else out.push({ id: `sh:${i.id}`, label: i.label, group, kb: '' });
    }
    return out;
  }

  /* Which kind of item an action was used on, for remembering habits: a file by its type (.exe and .txt are used
     differently), a folder, or a launcher entry by its kind (app, setting...) */
  const usageKey = h => (h.launch ? h.kind : h.is_dir ? 'folder' : 'file:' + (extOf(h.name) || '-'));

  /* The action the list starts on: the one used most on this kind of item (`counts`: id -> times), once it has been
     used at least twice; else the first. The order of the list never changes, only where the highlight starts. */
  function preferredIndex(list, counts) {
    let best = 0, top = 1;
    (list || []).forEach((x, i) => { const n = (counts && counts[x.id]) || 0; if (n > top) { top = n; best = i; } });
    return best;
  }

  const api = { usageKey, preferredIndex, actionsFor, filterActions, resolveShortcut, shortcutOf, keyEffect, moveIndex, folderQuery, renameSelection, shellActions, KB, ADMIN_EXT, TEXT_EXT };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else root.QA = api;
})(typeof window !== 'undefined' ? window : globalThis);
