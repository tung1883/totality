// Which actions a quick-window result has, and in what order. Run: tools/test-ui.ps1
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const QA = createRequire(import.meta.url)('../quickactions.js');

const file = (name, extra = {}) => ({ location: 'pc:D:', path: `work/${name}`, name, is_dir: false, size: 1, mtime: 0, ...extra });
const ids = (h, env) => QA.actionsFor(h, env).map(a => a.id);
const PC = { pc: true, canPreview: true };

test('a text file on this PC', () => {
  assert.deepEqual(ids(file('notes.txt'), PC), ['open', 'openwith', 'edit', 'preview', 'totality', 'explorer', 'copypath', 'copyname', 'copydir', 'copyfile', 'rename', 'moveto', 'copyto', 'delete', 'winmenu', 'props']);
});

test('run as administrator only for what can run elevated', () => {
  for (const n of ['setup.exe', 'SETUP.EXE', 'a.msi', 'a.bat', 'a.cmd', 'app.lnk', 'compmgmt.msc', 'ncpa.cpl', 'fix.ps1']) {
    assert.ok(ids(file(n), PC).includes('admin'), n);
  }
  for (const n of ['photo.jpg', 'a.zip', 'notes.txt', 'noext']) assert.ok(!ids(file(n), PC).includes('admin'), n);
  // the list matches the Rust side (totality-win actions.rs ADMIN_EXT)
  assert.deepEqual(QA.ADMIN_EXT, ['exe', 'msi', 'bat', 'cmd', 'lnk', 'msc', 'cpl', 'ps1']);
});

test('edit only for text files, preview only where the viewer can show it', () => {
  assert.ok(!ids(file('a.zip'), PC).includes('edit'));
  assert.ok(ids(file('run.ps1'), PC).includes('edit'));
  assert.ok(!ids(file('a.zip'), { pc: true, canPreview: false }).includes('preview'));
});

test('a file that is not on this PC has no Windows-only actions', () => {
  const got = ids(file('report.pdf', { location: 'cloud:1' }), { pc: false, canPreview: true });
  assert.deepEqual(got, ['open', 'preview', 'totality', 'copypath', 'copyname', 'copydir', 'props']);
  assert.ok(!ids(file('setup.exe', { location: 'cloud:1' }), { pc: false }).includes('admin'));
});

test('a folder', () => {
  const h = { location: 'pc:D:', path: 'manhwa', name: 'manhwa', is_dir: true };
  assert.deepEqual(ids(h, PC), ['totality', 'explorer', 'terminal', 'terminaladmin', 'search', 'copypath', 'copyname', 'rename', 'moveto', 'copyto', 'delete', 'pin', 'winmenu', 'props']);
  assert.equal(QA.actionsFor(h, PC)[0].kb, 'Enter'); // a folder's Enter opens it in Totality
  assert.deepEqual(ids({ ...h, location: 'disk:1:2' }, { pc: false }), ['totality', 'search', 'copypath', 'copyname', 'pin', 'props']); // pins work on any disk
});

test('apps, tools, Control Panel items, settings, folders, Totality and the run row', () => {
  const L = (kind, extra = {}) => ({ launch: true, kind, id: `${kind}:x`, name: 'X', ...extra });
  assert.deepEqual(ids(L('app', { has_file: true })), ['open', 'admin', 'location', 'uninstall']);
  assert.deepEqual(ids(L('app', { has_file: false })), ['open', 'admin', 'uninstall']); // a Store app has no file to show
  assert.deepEqual(ids(L('tool')), ['open', 'admin']);
  assert.deepEqual(ids(L('control')), ['open', 'admin', 'copylink']);
  assert.deepEqual(ids(L('setting')), ['open', 'copylink']);
  assert.deepEqual(ids(L('folder'), { folderPath: 'C:\\Users\\me\\Downloads' }), ['open', 'explorer', 'copypath']);
  assert.deepEqual(ids(L('folder'), { folderPath: '' }), ['open', 'explorer']); // This PC, Recycle Bin
  assert.deepEqual(ids(L('totality')), ['open']);
  assert.deepEqual(ids(L('run', { runText: 'notepad' })), ['open', 'admin']);
  assert.deepEqual(ids(L('run', { runText: '' })), []);
});

test('shortcuts are the existing ones and never repeat within a list', () => {
  assert.deepEqual(QA.KB, { open: 'Enter', block: 'Ctrl+Enter', props: 'Alt+Enter', admin: 'Ctrl+Shift+Enter', copypath: 'Ctrl+C', copyfile: 'Ctrl+Shift+C', rename: 'F2' });
  const lists = [QA.actionsFor(file('setup.exe'), PC), QA.actionsFor({ location: 'pc:D:', path: 'x', name: 'x', is_dir: true }, PC), QA.actionsFor({ launch: true, kind: 'app', has_file: true })];
  for (const list of lists) {
    const kbs = list.map(x => x.kb).filter(Boolean);
    assert.equal(new Set(kbs).size, kbs.length, JSON.stringify(kbs));
  }
});

test('actions of one group stay together', () => {
  for (const list of [QA.actionsFor(file('setup.exe'), PC), QA.actionsFor({ location: 'pc:D:', path: 'x', name: 'x', is_dir: true }, PC)]) {
    const groups = list.map(x => x.group).filter((g, i, all) => i === 0 || all[i - 1] !== g);
    assert.equal(new Set(groups).size, groups.length, groups.join(','));
  }
});

test('changing an item: only on this PC, Delete last in its group and marked dangerous', () => {
  for (const h of [file('notes.txt'), { location: 'pc:D:', path: 'x', name: 'x', is_dir: true }]) {
    const list = QA.actionsFor(h, PC), change = list.filter(x => x.group === 'change');
    assert.deepEqual(change.map(x => x.id), ['rename', 'moveto', 'copyto', 'delete']);
    assert.equal(change.at(-1).danger, true);
    assert.equal(list.filter(x => x.danger).length, 1); // nothing else is
    assert.equal(list.find(x => x.id === 'rename').kb, 'F2');
  }
  const cloud = ids(file('a.txt', { location: 'cloud:1' }), { pc: false });
  for (const id of ['rename', 'moveto', 'copyto', 'delete', 'winmenu']) assert.ok(!cloud.includes(id), id);
  assert.ok(!ids({ launch: true, kind: 'app', has_file: true }).includes('delete'));
});

test('rename selects the name without its extension', () => {
  assert.deepEqual(QA.renameSelection('report 2026.final.pdf', false), [0, 17]);
  assert.deepEqual(QA.renameSelection('notes', false), [0, 5]);
  assert.deepEqual(QA.renameSelection('.gitignore', false), [0, 10]);
  assert.deepEqual(QA.renameSelection('photos.2026', true), [0, 11]); // a folder: all of it
});

test('the Windows menu as actions', () => {
  const items = [
    { id: 1, label: 'Scan with Microsoft Defender' }, { sep: true },
    { id: 2, label: 'Give access to', sub: [{ id: 3, label: 'Specific people…' }] },
    { id: 0, label: 'Send to', expand: 7 },
    { id: 4, label: 'Greyed out', disabled: true },
    { sep: true }, { id: 5, label: 'Create shortcut' },
  ];
  const acts = QA.shellActions(items);
  assert.deepEqual(acts.map(a => [a.id, a.label, a.group]), [
    ['sh:1', 'Scan with Microsoft Defender', 'shell0'],
    ['shsub:2', 'Give access to ›', 'shell1'],
    ['shx:7', 'Send to ›', 'shell1'],
    ['sh:5', 'Create shortcut', 'shell2'],
  ]);
  assert.deepEqual(acts[1].sub, [{ id: 3, label: 'Specific people…' }]);
  assert.deepEqual(QA.shellActions(null), []);
});

test('a folder in the sidebar can be taken off it, one that is not can be added', () => {
  const h = { location: 'pc:D:', path: 'manhwa', name: 'manhwa', is_dir: true };
  assert.ok(ids(h, PC).includes('pin') && !ids(h, PC).includes('unpin'));
  assert.ok(ids(h, { ...PC, pinned: true }).includes('unpin') && !ids(h, { ...PC, pinned: true }).includes('pin'));
  assert.ok(!ids(file('notes.txt'), PC).includes('pin')); // files are not pinned
});

test("a shortcut's target folder, for shortcuts on this PC only", () => {
  assert.ok(ids(file('App.LNK'), PC).includes('target'));
  assert.ok(!ids(file('notes.txt'), PC).includes('target'));
  assert.ok(!ids(file('App.lnk', { location: 'cloud:1' }), { pc: false }).includes('target'));
});

test('habits are remembered per kind of item', () => {
  assert.equal(QA.usageKey(file('Setup.EXE')), 'file:exe');
  assert.equal(QA.usageKey(file('noext')), 'file:-');
  assert.equal(QA.usageKey({ location: 'pc:D:', path: 'x', name: 'x.y', is_dir: true }), 'folder');
  assert.equal(QA.usageKey({ launch: true, kind: 'app' }), 'app');
});

test('the list starts on the action used most for this kind of item, from the second use on', () => {
  const list = QA.actionsFor(file('setup.exe'), PC), at = id => list.findIndex(x => x.id === id);
  assert.equal(QA.preferredIndex(list, undefined), 0);
  assert.equal(QA.preferredIndex(list, { admin: 1 }), 0); // once is not a habit
  assert.equal(QA.preferredIndex(list, { admin: 2 }), at('admin'));
  assert.equal(QA.preferredIndex(list, { admin: 3, explorer: 5 }), at('explorer'));
  assert.equal(QA.preferredIndex(list, { admin: 4, explorer: 4 }), at('admin')); // a tie: the earlier one
  assert.equal(QA.preferredIndex(list, { gone: 9 }), 0); // an action this item does not have
});

test('a disk opens in Totality; Explorer and the path only for a Windows drive', () => {
  const drive = { launch: true, kind: 'disk', id: 'disk:pc:D:', diskLoc: 'pc:D:', name: 'D:' };
  assert.deepEqual(ids(drive, { folderPath: 'D:\\' }), ['open', 'explorer', 'copypath', 'copyname']);
  const mac = { launch: true, kind: 'disk', id: 'disk:disk:2:2', diskLoc: 'disk:2:2', name: 'SanDisk' };
  assert.deepEqual(ids(mac, { folderPath: '' }), ['open', 'copyname']);
  assert.equal(QA.usageKey(drive), 'disk');
});
