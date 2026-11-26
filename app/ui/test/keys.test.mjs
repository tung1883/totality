// What each key does in the quick window, with the action list closed and open. Run: tools/test-ui.ps1
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const QA = createRequire(import.meta.url)('../quickactions.js');

const k = (key, mods = '') => ({ key, ctrl: mods.includes('c'), shift: mods.includes('s'), alt: mods.includes('a') });
const results = (extra = {}) => ({ panel: false, caretAtEnd: true, caretAtStart: false, filter: '', hasHit: true, hasSelection: false, ...extra });
const panel = (extra = {}) => ({ panel: true, caretAtEnd: true, caretAtStart: true, filter: '', hasHit: true, hasSelection: false, ...extra });
const fx = (key, mods, s) => QA.keyEffect(k(key, mods), s);

test('→ opens the list only with the caret at the end of the text', () => {
  assert.deepEqual(fx('ArrowRight', '', results()), { type: 'open' });
  assert.equal(fx('ArrowRight', '', results({ caretAtEnd: false })), null); // the caret just moves
  assert.equal(fx('ArrowRight', 's', results()), null); // Shift+→ selects text
  assert.equal(fx('ArrowRight', '', results({ hasHit: false })), null);
});

test('Shift+Enter opens the list too', () => {
  assert.deepEqual(fx('Enter', 's', results()), { type: 'open' });
});

test('the existing shortcuts work in the results, as before', () => {
  assert.deepEqual(fx('Enter', '', results()), { type: 'shortcut', id: 'open' });
  assert.deepEqual(fx('Enter', 'c', results()), { type: 'shortcut', id: 'totality' });
  assert.deepEqual(fx('Enter', 'a', results()), { type: 'shortcut', id: 'props' });
  assert.deepEqual(fx('Enter', 'cs', results()), { type: 'shortcut', id: 'admin' });
  assert.deepEqual(fx('c', 'c', results()), { type: 'shortcut', id: 'copypath' });
  assert.deepEqual(fx('C', 'cs', results()), { type: 'shortcut', id: 'copyfile' });
  assert.equal(fx('c', 'c', results({ hasSelection: true })), null); // copying selected text copies the text
  assert.deepEqual(fx('Escape', '', results()), { type: 'hide' });
  assert.equal(fx('a', '', results()), null); // typing searches
});

test('in the list: move, run, go back', () => {
  assert.deepEqual(fx('ArrowDown', '', panel()), { type: 'down' });
  assert.deepEqual(fx('ArrowUp', '', panel()), { type: 'up' });
  assert.deepEqual(fx('Enter', '', panel()), { type: 'run' });
  assert.deepEqual(fx('Escape', '', panel()), { type: 'back' });
  assert.deepEqual(fx('ArrowLeft', '', panel()), { type: 'back' });
  // ← inside typed filter text moves the caret; at its start it goes back
  assert.equal(fx('ArrowLeft', '', panel({ filter: 'cop', caretAtStart: false })), null);
  assert.deepEqual(fx('ArrowLeft', '', panel({ filter: 'cop', caretAtStart: true })), { type: 'back' });
  assert.equal(fx('x', '', panel()), null); // typing filters
});

test('shortcuts still run their action with the list open', () => {
  assert.deepEqual(fx('c', 'c', panel()), { type: 'shortcut', id: 'copypath' });
  assert.deepEqual(fx('Enter', 'cs', panel()), { type: 'shortcut', id: 'admin' });
  assert.deepEqual(fx('Enter', 'a', panel()), { type: 'shortcut', id: 'props' });
  assert.equal(fx('c', 'c', panel({ hasSelection: true })), null);
});

test('a shortcut whose action does not apply: Enter and Ctrl+Enter fall back to the first action, others do nothing', () => {
  const folder = QA.actionsFor({ location: 'pc:D:', path: 'x', name: 'x', is_dir: true }, { pc: true });
  assert.equal(QA.resolveShortcut(folder, 'open').id, 'totality');
  const app = QA.actionsFor({ launch: true, kind: 'setting', id: 's' });
  assert.equal(QA.resolveShortcut(app, 'totality').id, 'open'); // Ctrl+Enter on a setting opens it, as before
  assert.equal(QA.resolveShortcut(app, 'admin'), null);
  assert.equal(QA.resolveShortcut(app, 'copyfile'), null);
});

test('moving wraps around', () => {
  assert.equal(QA.moveIndex(0, 5, -1), 4);
  assert.equal(QA.moveIndex(4, 5, 1), 0);
  assert.equal(QA.moveIndex(2, 5, 1), 3);
  assert.equal(QA.moveIndex(0, 0, 1), 0);
});

test('search in this folder', () => {
  assert.equal(QA.folderQuery('D:\\a b\\c'), 'infolder:"D:\\a b\\c" ');
  assert.equal(QA.folderQuery('D:\\'), 'infolder:"D:\\" ');
});

test('F2 renames, from the results or the list', () => {
  assert.deepEqual(fx('F2', '', results()), { type: 'shortcut', id: 'rename' });
  assert.deepEqual(fx('F2', '', panel()), { type: 'shortcut', id: 'rename' });
  assert.equal(fx('F2', 's', results()), null);
});

test('while renaming, the box is the name: Enter renames, Esc cancels, everything else edits it', () => {
  const s = panel({ mode: 'rename', caretAtStart: false });
  assert.deepEqual(fx('Enter', '', s), { type: 'commit' });
  assert.deepEqual(fx('Escape', '', s), { type: 'cancel' });
  for (const [key, mods] of [['ArrowLeft', ''], ['ArrowRight', ''], ['ArrowUp', ''], ['a', ''], ['c', 'c'], ['F2', ''], ['Enter', 's']]) {
    assert.equal(fx(key, mods, s), null, `${mods}${key}`);
  }
});

test('a Delete waits for a yes: Enter deletes, Esc or left cancels, other keys do nothing', () => {
  const s = panel({ mode: 'confirm' });
  assert.deepEqual(fx('Enter', '', s), { type: 'confirm' });
  assert.deepEqual(fx('Escape', '', s), { type: 'cancel' });
  assert.deepEqual(fx('ArrowLeft', '', s), { type: 'cancel' });
  for (const [key, mods] of [['ArrowDown', ''], ['x', ''], ['Enter', 'c'], ['c', 'c']]) assert.deepEqual(fx(key, mods, s), { type: 'ignore' }, `${mods}${key}`);
});
