// Which actions a quick-window result has, and in what order. Run: tools/test-ui.ps1
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const QA = createRequire(import.meta.url)('../quickactions.js');

const file = (name, extra = {}) => ({ location: 'pc:D:', path: `work/${name}`, name, is_dir: false, size: 1, mtime: 0, ...extra });
const ids = (h, env) => QA.actionsFor(h, env).map(a => a.id);
const PC = { pc: true, canPreview: true };

test('a text file on this PC', () => {
  assert.deepEqual(ids(file('notes.txt'), PC), ['open', 'openwith', 'edit', 'preview', 'block', 'explorer', 'copypath', 'copyname', 'copydir', 'copyfile', 'props']);
});

test('run as administrator only for what can run elevated', () => {
  for (const n of ['setup.exe', 'SETUP.EXE', 'a.msi', 'a.bat', 'a.cmd', 'app.lnk', 'compmgmt.msc', 'ncpa.cpl', 'fix.ps1']) {
    assert.ok(ids(file(n), PC).includes('admin'), n);
  }
  for (const n of ['photo.jpg', 'a.zip', 'notes.txt', 'noext']) assert.ok(!ids(file(n), PC).includes('admin'), n);
  // the list matches the Rust side (block-win actions.rs ADMIN_EXT)
  assert.deepEqual(QA.ADMIN_EXT, ['exe', 'msi', 'bat', 'cmd', 'lnk', 'msc', 'cpl', 'ps1']);
});

test('edit only for text files, preview only where the viewer can show it', () => {
  assert.ok(!ids(file('a.zip'), PC).includes('edit'));
  assert.ok(ids(file('run.ps1'), PC).includes('edit'));
  assert.ok(!ids(file('a.zip'), { pc: true, canPreview: false }).includes('preview'));
});

test('a file that is not on this PC has no Windows-only actions', () => {
  const got = ids(file('report.pdf', { location: 'cloud:1' }), { pc: false, canPreview: true });
  assert.deepEqual(got, ['open', 'preview', 'block', 'copypath', 'copyname', 'copydir', 'props']);
  assert.ok(!ids(file('setup.exe', { location: 'cloud:1' }), { pc: false }).includes('admin'));
});

test('a folder', () => {
  const h = { location: 'pc:D:', path: 'manhwa', name: 'manhwa', is_dir: true };
  assert.deepEqual(ids(h, PC), ['block', 'explorer', 'terminal', 'terminaladmin', 'search', 'copypath', 'copyname', 'props']);
  assert.equal(QA.actionsFor(h, PC)[0].kb, 'Enter'); // a folder's Enter opens it in Block
  assert.deepEqual(ids({ ...h, location: 'disk:1:2' }, { pc: false }), ['block', 'search', 'copypath', 'copyname', 'props']);
});

test('apps, tools, Control Panel items, settings, folders, Block and the run row', () => {
  const L = (kind, extra = {}) => ({ launch: true, kind, id: `${kind}:x`, name: 'X', ...extra });
  assert.deepEqual(ids(L('app', { has_file: true })), ['open', 'admin', 'location', 'uninstall']);
  assert.deepEqual(ids(L('app', { has_file: false })), ['open', 'admin', 'uninstall']); // a Store app has no file to show
  assert.deepEqual(ids(L('tool')), ['open', 'admin']);
  assert.deepEqual(ids(L('control')), ['open', 'admin', 'copylink']);
  assert.deepEqual(ids(L('setting')), ['open', 'copylink']);
  assert.deepEqual(ids(L('folder'), { folderPath: 'C:\\Users\\me\\Downloads' }), ['open', 'explorer', 'copypath']);
  assert.deepEqual(ids(L('folder'), { folderPath: '' }), ['open', 'explorer']); // This PC, Recycle Bin
  assert.deepEqual(ids(L('block')), ['open']);
  assert.deepEqual(ids(L('run', { runText: 'notepad' })), ['open', 'admin']);
  assert.deepEqual(ids(L('run', { runText: '' })), []);
});

test('shortcuts are the existing ones and never repeat within a list', () => {
  assert.deepEqual(QA.KB, { open: 'Enter', block: 'Ctrl+Enter', props: 'Alt+Enter', admin: 'Ctrl+Shift+Enter', copypath: 'Ctrl+C', copyfile: 'Ctrl+Shift+C' });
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
