// Folder sort and grouping, delete from search results, path folding. Run: tools/test-ui.ps1
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const LO = createRequire(import.meta.url)('../listops.js');

const now = new Date(2026, 11, 18, 12).getTime();
const at = (y, m, d) => new Date(y, m - 1, d, 9).getTime() / 1000;
const kindOf = e => e.is_dir ? 'File folder' : e.name.split('.').pop().toUpperCase() + ' file';
const file = (name, size, mtime) => ({ name, size, mtime, is_dir: false });
const dir = (name, mtime) => ({ name, size: 0, mtime, is_dir: true });
const items = [file('b.txt', 10, at(2026, 12, 18)), dir('zed', at(2025, 1, 1)), file('A.png', 200 * 1048576, at(2026, 12, 14)), file('c.txt', 5 * 1048576, at(2026, 3, 2))];
const sort = (key, desc = false, foldersFirst = true) => ({ key, desc, foldersFirst });
const names = s => [...items].sort(LO.comparator(s, kindOf)).map(e => e.name);

test('sorting keeps folders first in both directions, unless turned off', () => {
  assert.deepEqual(names(sort('name')), ['zed', 'A.png', 'b.txt', 'c.txt']);
  assert.deepEqual(names(sort('name', true)), ['zed', 'c.txt', 'b.txt', 'A.png']);
  assert.deepEqual(names(sort('name', false, false)), ['A.png', 'b.txt', 'c.txt', 'zed']);
  assert.deepEqual(names(sort('size', true)), ['zed', 'A.png', 'c.txt', 'b.txt']);
  assert.deepEqual(names(sort('date')), ['zed', 'c.txt', 'A.png', 'b.txt']);
  assert.deepEqual(names(sort('type')), ['zed', 'A.png', 'b.txt', 'c.txt']);
});

const groups = (group, s = sort('name')) => LO.groupEntries([...items].sort(LO.comparator(s, kindOf)), group, s, now, kindOf)
  .map(g => [g.title, g.items.map(e => e.name)]);

test('grouping', () => {
  assert.deepEqual(groups(''), [[null, ['zed', 'A.png', 'b.txt', 'c.txt']]]);
  assert.deepEqual(groups('type'), [['File folder', ['zed']], ['PNG file', ['A.png']], ['TXT file', ['b.txt', 'c.txt']]]);
  assert.deepEqual(groups('size').map(g => g[0]), ['Folders', 'Small (under 1 MB)', 'Medium (1–100 MB)', 'Large (over 100 MB)']);
  assert.deepEqual(groups('date').map(g => g[0]), ['Today', 'Last 7 days', 'Earlier this year', 'Last year or older']);
  assert.deepEqual(groups('date', sort('date')).map(g => g[0]), ['Last year or older', 'Earlier this year', 'Last 7 days', 'Today']);
  assert.deepEqual(groups('letter').map(g => g[0]), ['A', 'B', 'C', 'Z']);
});

test('search hits become one delete per folder, deepest first', () => {
  const hit = path => ({ location: 'pc:C:', path, name: path.split('/').pop() });
  const g = LO.groupByFolder([hit('a/one'), hit('a/sub/two'), hit('a/three'), { launch: true, path: '', name: 'Notepad' }]);
  assert.deepEqual(g.map(x => [x.path.join('/'), x.names]), [['a/sub', ['two']], ['a', ['one', 'three']]]);
});

test('folding a path keeps the disk and the current folder', () => {
  const parts = ['Disks', 'C:', 'Users', 'me', 'Documents'].map(label => ({ label }));
  assert.deepEqual(LO.foldPath(parts, 0), parts);
  assert.deepEqual(LO.foldPath(parts, 1).map(p => p.label), ['Disks', 'C:', '…', 'me', 'Documents']);
  assert.deepEqual(LO.foldPath(parts, 9).map(p => p.label), ['Disks', 'C:', '…', 'Documents']);
});
