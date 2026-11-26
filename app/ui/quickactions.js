/* The quick window's action list (→, Shift+Enter or a right-click on a result): which actions a result has, how typing
   filters them, and what each key means while the list is open or closed. Plain logic with no page and no calls, so
   it is tested on its own: `tools/test-ui.ps1`. appshell.js draws the list and runs the actions. */
(function (root) {
  /* files Windows can start elevated (a .ps1 through PowerShell); kept the same as block-win's actions.rs */
  const ADMIN_EXT = ['exe', 'msi', 'bat', 'cmd', 'lnk', 'msc', 'cpl', 'ps1'];
  /* text files "Edit" opens (the file viewer shows the same ones as text) */
  const TEXT_EXT = 'txt md log json csv tsv xml yml yaml toml ini cfg conf rs js mjs ts tsx jsx py c h cpp hpp cs java go rb php sh bat cmd ps1 html htm css scss sql lua kt swift gitignore env reg'.split(' ');

  /* one key per action, the same everywhere: in the results, in the list, and shown beside the action */
  const KB = { open: 'Enter', block: 'Ctrl+Enter', props: 'Alt+Enter', admin: 'Ctrl+Shift+Enter', copypath: 'Ctrl+C', copyfile: 'Ctrl+Shift+C' };

  const extOf = name => { const i = String(name).lastIndexOf('.'); return i > 0 ? name.slice(i + 1).toLowerCase() : ''; };
  const a = (id, label, group) => ({ id, label, group, kb: KB[id] || '' });

  /* The actions of result `h`, in order. `env`: { pc (the item is on this PC), canPreview (the file viewer shows it),
     folderPath (a launcher folder's real path, '' for This PC and the Recycle Bin) }. Actions that cannot apply are
     left out rather than shown greyed. */
  function actionsFor(h, env = {}) {
    if (!h) return [];
    if (h.launch) return launchActions(h, env);
    const pc = !!env.pc, ext = extOf(h.name), out = [];
    if (h.is_dir) {
      out.push(a('block', 'Open in Block', 'open'));
      if (pc) out.push(a('explorer', 'Open in Explorer', 'open'), a('terminal', 'Open terminal here', 'open'), a('terminaladmin', 'Open terminal here as administrator', 'open'));
      out.push(a('search', 'Search in this folder', 'look'));
      out.push(a('copypath', 'Copy path', 'copy'), a('copyname', 'Copy name', 'copy'));
      out.push(a('props', 'Properties', 'more'));
      out[0].kb = 'Enter'; // a folder's Enter opens it in Block
      return out;
    }
    out.push(a('open', 'Open', 'open'));
    if (pc && ADMIN_EXT.includes(ext)) out.push(a('admin', 'Run as administrator', 'open'));
    if (pc) out.push(a('openwith', 'Open with…', 'open'));
    if (pc && TEXT_EXT.includes(ext)) out.push(a('edit', 'Edit', 'open'));
    if (env.canPreview) out.push(a('preview', 'Preview', 'look'));
    out.push(a('block', 'Show in Block', 'look'));
    if (pc) out.push(a('explorer', 'Show in Explorer', 'look'));
    out.push(a('copypath', 'Copy path', 'copy'), a('copyname', 'Copy name', 'copy'), a('copydir', 'Copy folder path', 'copy'));
    if (pc) out.push(a('copyfile', 'Copy file', 'copy'));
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
        out.push(a('open', 'Open in Block', 'open'), a('explorer', 'Open in Explorer', 'open'));
        if (env.folderPath) out.push(a('copypath', 'Copy path', 'copy'));
        break;
      case 'run':
        if (!h.runText) break;
        out.push(a('open', 'Run', 'open'), a('admin', 'Run as administrator', 'open'));
        break;
      default: // Block's own commands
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
    return (id === 'open' || id === 'block') && list.length ? list[0] : null;
  }

  /* Which shortcut a key press is, if any. */
  function shortcutOf(k) {
    const key = String(k.key || '');
    if (key === 'Enter' && !k.alt) return k.ctrl && k.shift ? 'admin' : k.ctrl ? 'block' : k.shift ? null : 'open';
    if (key === 'Enter' && k.alt && !k.ctrl && !k.shift) return 'props';
    if (key.toLowerCase() === 'c' && k.ctrl && !k.alt) return k.shift ? 'copyfile' : 'copypath';
    return null;
  }

  /* What a key does. `s`: { panel (the list is open), caretAtEnd / caretAtStart (in the search box), filter (the text
     typed in the list), hasHit (a result is selected), hasSelection (text is selected in the box) }. Returns
     { type: 'open' | 'back' | 'hide' | 'up' | 'down' | 'run' | 'shortcut', id? }, or null: leave the key alone. */
  function keyEffect(k, s) {
    const key = k.key, plain = !k.ctrl && !k.alt && !k.shift;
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

  const api = { actionsFor, filterActions, resolveShortcut, shortcutOf, keyEffect, moveIndex, folderQuery, KB, ADMIN_EXT, TEXT_EXT };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else root.QA = api;
})(typeof window !== 'undefined' ? window : globalThis);
