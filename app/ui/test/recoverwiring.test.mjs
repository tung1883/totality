// The recover screen's script and page must agree: every element it looks up exists, every service call it makes is a registered Tauri
// command, every event it listens for is one the Rust side sends. A typo here would only show as a dead button. Run: tools/test-ui.ps1
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
const read = p => readFileSync(new URL(p, import.meta.url), 'utf8');
const js = read('../recover.js'), html = read('../index.html'), main = read('../../src-tauri/src/main.rs'), svc = read('../../../crates/totality-service/src/recover.rs');

test('every element id the script uses is in the page or made by the script', () => {
  const used = new Set([...js.matchAll(/['"]#([A-Za-z][\w-]*)/g)].map(m => m[1]));
  const have = new Set([...html.matchAll(/\bid="([^"]+)"/g), ...js.matchAll(/\bid="([^"$]+)"/g)].map(m => m[1]));
  const missing = [...used].filter(i => !have.has(i));
  assert.deepEqual(missing, [], 'ids used but not present');
  assert.ok(used.size > 40);
});

test('every id in the page is unique', () => {
  const ids = [...html.matchAll(/\bid="([^"]+)"/g)].map(m => m[1]);
  const dup = ids.filter((x, i) => ids.indexOf(x) !== i);
  assert.deepEqual(dup, []);
});

test('every service call is a Tauri command that is registered', () => {
  const calls = new Set([...js.matchAll(/\bcall\('([a-z_]+)'/g)].map(m => m[1]));
  const registered = new Set([...main.slice(main.indexOf('generate_handler')).matchAll(/\b([a-z_]+),/g)].map(m => m[1]));
  const defined = new Set([...main.matchAll(/#\[tauri::command[^\]]*\]\s*fn ([a-z_]+)/g)].map(m => m[1]));
  for (const c of calls) { assert.ok(defined.has(c), `${c} has no #[tauri::command]`); assert.ok(registered.has(c), `${c} is not in the handler list`); }
  assert.ok(calls.size >= 12, [...calls].join());
});

test('every event the script listens for is one the service sends', () => {
  const heard = new Set([...js.matchAll(/listen\('(recover:[a-z]+)'/g)].map(m => m[1]));
  const sent = new Set([...svc.matchAll(/emit\("(recover:[a-z]+)"/g)].map(m => m[1]));
  for (const h of heard) assert.ok(sent.has(h), `${h} is never sent`);
  assert.ok(heard.size >= 8);
});

test('the scripts load in the order they need each other', () => {
  const order = [...html.matchAll(/<script src="([^"]+)"/g)].map(m => m[1]);
  const at = n => order.indexOf(n);
  assert.ok(at('recoveropts.js') >= 0 && at('recoveropts.js') < at('app.js'));
  assert.ok(at('recoveryview.js') >= 0 && at('recoveryview.js') < at('recover.js'));
  assert.ok(at('app.js') < at('recover.js'), 'recover.js uses the helpers of app.js');
});
