// The logic of the recover screen: modes, group tags, select all, windowing, health, destination. Run: tools/test-ui.ps1
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const RV = createRequire(import.meta.url)('../recoveryview.js');
const RO = createRequire(import.meta.url)('../recoveropts.js');

test('every combination of the two scan options is one mode, both ways', () => {
  assert.equal(RV.MODES.length, 4);
  for (const deep of [false, true]) for (const carve of [false, true]) {
    const i = RV.modeIndex(deep, carve);
    assert.ok(i >= 0);
    assert.deepEqual([RV.MODES[i].deep, RV.MODES[i].carve], [deep, carve]);
  }
  assert.equal(RV.modeIndex(undefined, undefined), 0);
  assert.equal(new Set(RV.MODES.map(m => m.name)).size, 4);
});

test('the groups are the five words of the Rust side, once each', () => {
  assert.deepEqual(RV.GROUPS.map(g => g.word), ['whole', 'likely', 'partly', 'overwritten', 'nameonly']);
  assert.equal(RV.groupOf('partly').label, 'Partly');
  assert.equal(RV.groupOf('something else').word, 'nameonly', 'an unknown word is not shown as better than it is');
});

test('tags carry the count and the full name as their tooltip', () => {
  const t = RV.tags({ whole: 184, nameonly: 143 });
  assert.equal(t.length, 5);
  assert.equal(t[0].count, 184);
  assert.equal(t[1].count, 0, 'a group the scan did not report counts 0');
  assert.ok(t[4].title.startsWith('Name only'));
  assert.ok(t.every(x => x.on), 'all on when no filter');
  const only = RV.tags({}, new Set(['whole']));
  assert.deepEqual(only.map(x => x.on), [true, false, false, false, false]);
});

test('the filter sent to the service is empty when everything or nothing is on', () => {
  assert.deepEqual(RV.groupFilter(new Set()), []);
  assert.deepEqual(RV.groupFilter(new Set(RV.GROUPS.map(g => g.word))), []);
  assert.deepEqual(RV.groupFilter(new Set(['nameonly', 'whole'])), ['whole', 'nameonly'], 'in the order of the groups');
  assert.deepEqual(RV.groupFilter(null), []);
});

test('the header checkbox: none, some, all, and an empty list', () => {
  const shown = [3, 5, 8];
  assert.deepEqual(RV.selectState(shown, new Set()), { checked: false, indeterminate: false, disabled: false, count: 0 });
  assert.deepEqual(RV.selectState(shown, new Set([5])), { checked: false, indeterminate: true, disabled: false, count: 1 });
  assert.deepEqual(RV.selectState(shown, new Set([3, 5, 8, 99])), { checked: true, indeterminate: false, disabled: false, count: 3 });
  const none = RV.selectState([], new Set([1]));
  assert.equal(none.disabled, true);
  assert.equal(none.checked, false);
});

test('clicking the header chooses all that match, or lets exactly those go', () => {
  const shown = [3, 5, 8];
  assert.deepEqual([...RV.toggleAll(shown, new Set())].sort((a, b) => a - b), [3, 5, 8]);
  assert.deepEqual([...RV.toggleAll(shown, new Set([5]))].sort((a, b) => a - b), [3, 5, 8], 'partly chosen: choose the rest');
  assert.deepEqual([...RV.toggleAll(shown, new Set([3, 5, 8, 99]))], [99], 'all chosen: others stay chosen');
  const before = new Set([1]);
  RV.toggleAll(shown, before);
  assert.deepEqual([...before], [1], 'the old set is not changed');
});

test('which rows are on screen, at the top, in the middle and at the end', () => {
  assert.deepEqual(RV.windowRows(0, 300, 30, 1000, 0), { first: 0, last: 10, top: 0, bottom: 990 * 30 });
  const mid = RV.windowRows(3000, 300, 30, 1000, 2);
  assert.deepEqual([mid.first, mid.last], [98, 112]);
  assert.equal(mid.top, 98 * 30);
  assert.equal(mid.bottom, (1000 - 112) * 30);
  const end = RV.windowRows(29700, 300, 30, 1000, 4);
  assert.equal(end.last, 1000);
  assert.equal(end.bottom, 0);
  const few = RV.windowRows(0, 300, 30, 3, 4);
  assert.deepEqual([few.first, few.last, few.bottom], [0, 3, 0]);
  assert.deepEqual(RV.windowRows(0, 300, 30, 0), { first: 0, last: 0, top: 0, bottom: 0 });
});

test('the pages still to be fetched for the rows on screen', () => {
  assert.deepEqual(RV.pagesNeeded(0, 10, 200, new Set()), [0]);
  assert.deepEqual(RV.pagesNeeded(190, 210, 200, new Set()), [0, 1]);
  assert.deepEqual(RV.pagesNeeded(190, 210, 200, new Set([0])), [1]);
  assert.deepEqual(RV.pagesNeeded(200, 200, 200, new Set()), [], 'no rows, no pages');
  assert.deepEqual(RV.pagesNeeded(399, 401, 200, new Set()), [1, 2]);
});

test('names written in capitals get normal case, codes and short words stay', () => {
  assert.equal(RV.niceName('SAMSUNG MZVLB512HBJQ-000H1'), 'Samsung MZVLB512HBJQ-000H1');
  assert.equal(RV.niceName('KINGSTON (D:)'), 'Kingston (D:)');
  assert.equal(RV.niceName('USB SanDisk 3.2Gen1'), 'USB SanDisk 3.2Gen1');
  assert.equal(RV.niceName('Windows (C:)'), 'Windows (C:)');
  assert.equal(RV.niceName('WD My Passport'), 'WD My Passport');
  assert.equal(RV.niceName(''), '');
  assert.equal(RV.niceName(null), '');
});

test('a long name is cut in the middle: its last characters are kept apart', () => {
  const n = 'Western Digital My Passport Ultra Metal Edition for Mac 5TB';
  const s = RV.splitName(n);
  assert.equal(s.head + s.tail, n);
  assert.equal(s.tail.length, 10);
  assert.ok(s.tail.endsWith('5TB'));
  const short = RV.splitName('Kingston XS1000');
  assert.equal(short.tail.length, 5, 'a third of a short name');
  assert.equal(RV.splitName('ab').tail, '', 'too short to cut');
  assert.deepEqual(RV.splitName(''), { head: '', tail: '' });
});

test('the size line of a disk', () => {
  assert.equal(RV.diskMeta({ size: 512110190592, usb: false }), '477 GB');
  assert.equal(RV.diskMeta({ size: 2000398934016, usb: true }), '1863 GB · USB');
});

test('the health line counts fine, damaged and unchecked files apart', () => {
  const line = (sampled, verified, badFiles) => RV.healthLine({ opened: true, sampled, verified, badFiles });
  assert.deepEqual(line(16, 16, 0), { kind: 'ok', text: '16 files fine', full: 'No damage found in the 16 files that were looked at' });
  assert.equal(line(1, 1, 0).text, '1 file fine');
  const mixed = line(16, 5, 0);
  assert.deepEqual([mixed.kind, mixed.text], ['none', '5 files fine · 11 can’t be checked']);
  assert.match(mixed.full, /No damage found in the 5 files that can be checked; the other 11/);
  assert.deepEqual([line(16, 0, 0).kind, line(16, 0, 0).text], ['none', '16 files can’t be checked']);
  const bad = line(16, 5, 6);
  assert.deepEqual([bad.kind, bad.text], ['bad', '6 of 16 files damaged']);
  assert.equal(line(16, 0, 1).kind, 'bad', 'one damaged file is damage, whatever else cannot be checked');
  assert.deepEqual([line(0, 0, 0).kind, line(0, 0, 0).text], ['none', 'Not checked']);
  assert.deepEqual([RV.healthLine({ opened: false }).kind, RV.healthLine({ opened: false }).text], ['none', 'Does not open']);
  assert.equal(RV.healthLine(null).text, 'Does not open');
  for (const t of [line(16, 5, 0).text, line(16, 0, 0).text, line(16, 5, 6).text]) assert.ok(t.length <= 40, `${t} must fit one line of the pane`);
});

test('reserved partitions that do not open are not listed, unless nothing else is', () => {
  const list = [{ opened: true, len: 5e11 }, { opened: false, len: 16 * 1048576 }, { opened: false, len: 600 * 1048576 }, { opened: true, len: 100 * 1048576 }];
  assert.deepEqual(RV.visibleVolumes(list).map(x => x.index), [0, 2, 3], 'the places in the full list are kept');
  assert.deepEqual(RV.visibleVolumes([{ opened: false, len: 1048576 }]).map(x => x.index), [0]);
  assert.deepEqual(RV.visibleVolumes([]), []);
  assert.deepEqual(RV.visibleVolumes(null), []);
});

test('a volume is named with its drive letter when the disk says which it is', () => {
  const disk = { volumes: [{ letter: 'D:', label: 'KINGSTON', offset: 1048576 }, { letter: 'E:', label: '', offset: 5e9 }] };
  assert.deepEqual(RV.volumeName(disk, { opened: true, kind: 'NTFS', len: 2e12, offset: 1048576 }, 2), { name: 'Kingston (D:)', meta: 'NTFS · 1863 GB' });
  assert.equal(RV.volumeName(disk, { opened: true, kind: 'exFAT', len: 5e9, offset: 5e9 }, 2).name, 'Local disk (E:)');
  assert.deepEqual(RV.volumeName(disk, { opened: true, kind: 'APFS', len: 124e9, offset: 99 }, 2), { name: 'APFS · 115 GB', meta: 'No drive letter' });
  const one = { volumes: [{ letter: 'D:', label: 'KINGSTON', offset: null }] };
  assert.equal(RV.volumeName(one, { opened: true, kind: 'NTFS', len: 2e12, offset: 4096 }, 1).name, 'Kingston (D:)', 'one letter and one volume: they go together');
  assert.equal(RV.volumeName(one, { opened: true, kind: 'NTFS', len: 2e12, offset: 4096 }, 2).name, 'NTFS · 1863 GB', 'with several volumes a letter without a place is not guessed');
  assert.equal(RV.volumeName({}, { opened: false, len: 600 * 1048576 }, 1).name, 'Does not open');
  assert.match(RV.volumeName(disk, { opened: false, len: 600 * 1048576, offset: 1048576 }, 2).meta, /D:/);
});

test('the destination line says what is wrong, or how much room there is', () => {
  assert.equal(RV.destLine('', null, 0, 0).state, 'none');
  assert.equal(RV.destLine('', null, 0, 0).text, '', 'the field already says that nothing is chosen');
  assert.equal(RV.destLine('E:\\R', null, 0, 0).state, 'wait');
  const no = RV.destLine('D:\\x', { ok: false, why: 'D: is the disk being read' }, 5, 1);
  assert.deepEqual([no.state, no.text], ['refused', 'D: is the disk being read']);
  const ok = RV.destLine('E:\\R', { ok: true, free: 400e9, total: 1000e9 }, 24 * 1048576, 3);
  assert.equal(ok.state, 'ok');
  assert.match(ok.room, /3 files selected, 24 MB/);
  assert.ok(ok.bar >= 2 && ok.bar < 5);
  assert.equal(RV.destLine('E:\\R', { ok: true, free: 400e9, total: 1000e9 }, 0, 0).bar, 0);
  const full = RV.destLine('E:\\R', { ok: true, free: 1e6, total: 1000e9 }, 5e6, 1);
  assert.equal(full.state, 'full');
  assert.match(full.text, /Not enough room/);
  const unknown = RV.destLine('\\\\nas\\r', { ok: true, free: 0, total: 0 }, 5e6, 1);
  assert.equal(unknown.state, 'ok', 'room of a network folder is not known: not refused');
  assert.equal(RV.destLine('E:\\R', { ok: true, free: 9e9, total: 9e9 }, 1, 1).room.includes('1 file selected'), true);
});

test('sectors are listed as the sector list of the command line is', () => {
  assert.equal(RV.sectorsText([[90376 * 512, 21 * 512]]), 'Sectors 90376–90396 (21)');
  assert.equal(RV.sectorsText([[512, 100]]), 'Sector 1');
  assert.match(RV.sectorsText([]), /No clusters of its own/);
  const many = RV.sectorsText(Array.from({ length: 9 }, (_, i) => [i * 4096, 4096]));
  assert.equal(many.split('\n').length, 7);
  assert.match(many, /3 more pieces/);
});

test('the inspector rows while an answer is still coming and when it is whole', () => {
  assert.equal(RV.probeRows(null).place, 'Looking…');
  const part = RV.probeRows({ n: 4 });
  assert.equal(part.place, 'Looking…');
  assert.equal(part.preview, null);
  const whole = RV.probeRows({ sectors: [[0, 1024]], verdict: 'Checked: PNG structure is complete', preview: 'data:image/png;base64,AA' });
  assert.equal(whole.place, 'Sectors 0–1 (2)');
  assert.match(whole.verdict, /PNG/);
  assert.ok(whole.preview.startsWith('data:'));
  assert.equal(RV.probeRows({ sectors: [], verdictSkipped: true }).verdict, 'Not checked: the file is large');
});

test('sizes are written the way the rest of the screen writes them', () => {
  assert.equal(RV.fmtSize(900), '900 B');
  assert.equal(RV.fmtSize(2048), '2 KB');
  assert.equal(RV.fmtSize(24e6), '23 MB');
  assert.equal(RV.fmtSize(5 * 1048576), '5.0 MB');
  assert.equal(RV.fmtSize(412e9), '384 GB');
});

test('clicking a tag: one alone from all, then add and remove, and never an empty list', () => {
  const all = new Set(RV.GROUPS.map(g => g.word));
  assert.deepEqual([...RV.toggleGroup(all, 'partly')], ['partly']);
  assert.deepEqual([...RV.toggleGroup(new Set(['partly']), 'whole')].sort(), ['partly', 'whole']);
  assert.deepEqual([...RV.toggleGroup(new Set(['partly', 'whole']), 'whole')], ['partly']);
  assert.deepEqual([...RV.toggleGroup(new Set(['partly']), 'partly')].sort(), [...all].sort(), 'the last one off puts all back on');
  assert.deepEqual([...RV.toggleGroup(null, 'likely')], ['likely']);
  const before = new Set(['whole']);
  RV.toggleGroup(before, 'likely');
  assert.deepEqual([...before], ['whole'], 'the old set is not changed');
});

test('a name-only file and a failed probe have their own words', () => {
  const n = RV.probeRows({ nameOnly: true, sectors: [] });
  assert.deepEqual([n.place, n.verdict, n.preview], ['Not on the disk', 'Only the name is known', null]);
  const bad = RV.probeRows({ ok: false, error: 'Windows refused to open it for reading: run Totality as administrator' });
  assert.equal(bad.place, 'Could not be read');
  assert.match(bad.verdict, /administrator/);
});

test('a stretch of the strip: colour of the largest group, strength of all of them, grey when none', () => {
  assert.deepEqual(RV.stripCell([0.5, 0, 0, 0, 0]), { used: 0.5, cov: 0, color: null });
  assert.deepEqual(RV.stripCell([0.2, 0.3, 0.1, 0, 0]), { used: 0.2, cov: 0.4, color: 'ok' });
  assert.equal(RV.stripCell([0, 0.1, 0.5, 0.2, 0.9]).color, 'err');
  assert.equal(RV.stripCell([0, 0.6, 0.6, 0.5, 0]).cov, 1, 'shares of overlapping files never exceed all of the stretch');
  assert.equal(RV.stripCell([0, 0.01, 0, 0, 0]).color, null, 'a speck is not a colour');
});

test('the text of a stretch and the range a click picks', () => {
  const t = RV.stripTitle([0.5, 0.2, 0, 0.1, 0], 0, 1048576, 3);
  assert.match(t, /3\.0 MB – 4\.0 MB/);
  assert.match(t, /50% in use/);
  assert.match(t, /whole 20%, partly 10%/);
  assert.doesNotMatch(RV.stripTitle([1, 0, 0, 0, 0], 0, 4096, 0), /whole/);
  assert.deepEqual(RV.stripRange(1000, 100, 2, null), [1200, 1300]);
  assert.equal(RV.stripRange(1000, 100, 2, [1200, 1300]), null, 'the same stretch again clears it');
  assert.deepEqual(RV.stripRange(1000, 100, 3, [1200, 1300]), [1300, 1400]);
});

test('extensions are read from any way of writing a list', () => {
  assert.deepEqual(RV.parseExts('jpg, .PNG ; docx  *.pdf jpg'), ['jpg', 'png', 'docx', 'pdf']);
  assert.deepEqual(RV.parseExts(''), []);
  assert.deepEqual(RV.parseExts(null), []);
  assert.deepEqual(RV.parseExts(' , ;; '), []);
  for (const list of Object.values(RV.CATEGORIES)) assert.ok(list.every(e => e === e.toLowerCase() && !e.startsWith('.')));
});

test('dates are local days; the last day is included', () => {
  const a = RV.dayStart('2024-05-17', 0), b = RV.dayStart('2024-05-17', 1);
  assert.ok(a > 0 && b > a && b - a >= 23 * 3600 && b - a <= 25 * 3600, 'a day (23 to 25 hours around a clock change)');
  assert.equal(RV.dayStart('2024-12-31', 1), RV.dayStart('2025-01-01', 0), 'the day after the last of a year');
  for (const bad of ['', null, '17/05/2024', '2024-5-1', 'x', '2024-02-30', '2024-00-10']) assert.equal(RV.dayStart(bad, 0), null, String(bad));
});

test('the screen state becomes the filter of the service, or says what is wrong', () => {
  const base = { text: 'a', groupsOn: new Set(RV.GROUPS.map(g => g.word)), deletedOnly: true };
  assert.deepEqual(RV.buildFilter(base, RO.sizeBytes).filter, { text: 'a', groups: [], deletedOnly: true });
  const f = RV.buildFilter({ ...base, groupsOn: new Set(['whole']), cat: 'pictures', exts: 'webp, XYZ', min: '10K', max: '5M', after: '2024-01-01', before: '2024-01-31', range: [5, 9], sort: { key: 'size', desc: true } }, RO.sizeBytes).filter;
  assert.deepEqual(f.groups, ['whole']);
  assert.ok(f.exts.includes('jpg') && f.exts.includes('xyz') && f.exts.filter(e => e === 'webp').length === 1, 'category and typed ones together, once each');
  assert.deepEqual([f.minSize, f.maxSize], [10240, 5242880]);
  const days = (f.before - f.after) / 86400;
  assert.ok(days > 30.9 && days < 31.1, 'the first to the last of january, the last included: 31 days');
  assert.deepEqual(f.range, [5, 9]);
  assert.deepEqual([f.sort, f.desc], ['size', true]);
  assert.equal('desc' in RV.buildFilter({ ...base, sort: { key: 'name', desc: false } }, RO.sizeBytes).filter, false, 'ascending sends nothing extra');
  for (const [bad, text] of [[{ min: 'big' }, /smallest size/], [{ max: '1.5M' }, /largest size/], [{ min: '2M', max: '1M' }, /larger than/], [{ after: 'x' }, /first date is not/], [{ before: '2024-13-45' }, /last date/], [{ after: '2024-02-01', before: '2024-01-01' }, /after the last/]]) {
    const r = RV.buildFilter({ ...base, ...bad }, RO.sizeBytes);
    assert.match(r.error, text, JSON.stringify(bad));
    assert.equal(r.filter, undefined);
  }
});

test('how many limits are set, for the badge on the button', () => {
  assert.equal(RV.activeCount({}), 0);
  assert.equal(RV.activeCount({ cat: 'video' }), 1);
  assert.equal(RV.activeCount({ cat: 'video', exts: 'jpg' }), 1, 'type counts once');
  assert.equal(RV.activeCount({ exts: ' , ' }), 0);
  assert.equal(RV.activeCount({ min: '1K', max: '2K' }), 1);
  assert.equal(RV.activeCount({ cat: 'audio', min: '1K', before: '2024-01-01' }), 3);
});

test('a column title: ascending, descending, back to the scan order; another column starts again', () => {
  let s = null;
  s = RV.nextSort(s, 'size'); assert.deepEqual(s, { key: 'size', desc: false });
  s = RV.nextSort(s, 'size'); assert.deepEqual(s, { key: 'size', desc: true });
  s = RV.nextSort(s, 'size'); assert.equal(s, null);
  s = RV.nextSort({ key: 'size', desc: true }, 'name'); assert.deepEqual(s, { key: 'name', desc: false });
  assert.equal(RV.sortArrow({ key: 'size', desc: false }, 'size'), '▲');
  assert.equal(RV.sortArrow({ key: 'size', desc: true }, 'size'), '▼');
  assert.equal(RV.sortArrow({ key: 'size', desc: true }, 'name'), '');
  assert.equal(RV.sortArrow(null, 'name'), '');
});

test('the share of a health check counts finished volumes and the files of the one in hand, and nothing for a file list being read', () => {
  assert.equal(RV.checkShare(0, 4, null), 0);
  assert.equal(RV.checkShare(1, 4, { stage: 'list' }), 0.25, 'reading the list: only the finished volume counts');
  assert.equal(RV.checkShare(1, 4, { stage: 'file', n: 1, total: 16 }), 0.25, 'file 1 is about to be looked at');
  assert.equal(RV.checkShare(1, 4, { stage: 'file', n: 9, total: 16 }), (1 + 8 / 16) / 4);
  assert.equal(RV.checkShare(4, 4, null), 1);
  assert.equal(RV.checkShare(3, 4, { stage: 'file', n: 99, total: 16 }) <= 1, true, 'never past the end');
  assert.equal(RV.checkShare(0, 0, null), 0, 'no volumes, no division by zero');
  assert.equal(RV.checkShare(2, 4, { stage: 'file', n: 3, total: 0 }), 0.5, 'a sample of no files adds nothing');
});

test('what the volume in hand is doing, in words', () => {
  assert.deepEqual(RV.checkNow({ stage: 'list' }, 'Photos (F:)'), { long: 'Reading the file list of Photos (F:)…', short: 'Reading the file list…', pct: null });
  assert.deepEqual(RV.checkNow(null, 'X'), { long: 'Reading the file list of X…', short: 'Reading the file list…', pct: null });
  const f = RV.checkNow({ stage: 'file', n: 7, total: 16 }, 'Photos (F:)');
  assert.equal(f.long, 'Looking at file 7 of 16 in Photos (F:) · 38 %');
  assert.equal(f.short, 'File 7 of 16 · 38 %');
  assert.equal(f.pct, 38);
  assert.equal(RV.checkNow({ stage: 'file', n: 1, total: 16 }, 'X').pct, 0);
});

test('a volume that was checked and has no files, or could not be copied from, says so; one not yet checked says that', () => {
  assert.equal(RV.healthLine({ opened: true, sampled: 0 }).text, 'Not checked');
  assert.equal(RV.healthLine({ opened: true, sampled: 0, checked: true }).text, 'No files to check');
  const t = RV.healthLine({ opened: true, sampled: 0, checked: true, skipped: 'tempOnSource' });
  assert.equal(t.text, 'Not checked');
  assert.match(t.full, /temp folder is on the disk/);
});
