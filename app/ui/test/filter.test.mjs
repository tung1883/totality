// Typing in the action list narrows it. Run: tools/test-ui.ps1
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const QA = createRequire(import.meta.url)('../quickactions.js');

const list = QA.actionsFor({ location: 'pc:D:', path: 'w/setup.exe', name: 'setup.exe', is_dir: false }, { pc: true, canPreview: false });
const labels = t => QA.filterActions(list, t).map(a => a.label);

test('the start of the label first, then the start of a word, then anywhere', () => {
  assert.deepEqual(labels('cop'), ['Copy path', 'Copy name', 'Copy folder path', 'Copy file', 'Copy to…']);
  assert.deepEqual(labels('pa'), ['Copy path', 'Copy folder path']); // "path" is a word start in both
  assert.deepEqual(labels('admin').slice(0, 1), ['Run as administrator']);
  assert.deepEqual(labels('ope'), ['Open', 'Open with…', 'Properties']); // "Properties" contains "ope"
});

test('case and accents do not matter, nothing typed keeps everything', () => {
  assert.deepEqual(labels('COPY'), labels('copy'));
  assert.deepEqual(labels('éxplorer'), ['Show in Explorer']);
  assert.equal(labels('').length, list.length);
  assert.equal(labels('   ').length, list.length);
});

test('no match is an empty list', () => {
  assert.deepEqual(labels('zzzz'), []);
});
