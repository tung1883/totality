// The options of "Recover deleted files": form -> scan options, RAID disks and order, labels. Run: tools/test-ui.ps1
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const RO = createRequire(import.meta.url)('../recoveropts.js');

test('sizes are read with K, M and G, and refused when they are not sizes', () => {
  assert.equal(RO.sizeBytes('64K'), 65536);
  assert.equal(RO.sizeBytes(' 1m '), 1048576);
  assert.equal(RO.sizeBytes('4096'), 4096);
  assert.equal(RO.sizeBytes('2GB'), 2147483648);
  for (const bad of ['', 'x', '1.5M', '-4', '64 kilobytes']) assert.equal(RO.sizeBytes(bad), null, bad);
});

test('a plain scan sends no options', () => {
  assert.deepEqual(RO.buildOptions({ volume: null, version: '', fat: 'auto', raid: { on: false }, types: '  ' }), { options: {} });
  assert.deepEqual(RO.buildOptions({}), { options: {} });
});

test('only what was set is sent', () => {
  const r = RO.buildOptions({ volume: { offset: 65536, len: 1000, kind: 'NTFS' }, version: '12', fat: '2', types: 'ext=a magic=00112233 size=4' });
  assert.deepEqual(r.options, { volume: { offset: 65536, len: 1000 }, version: 12, fat: '2', types: 'ext=a magic=00112233 size=4' });
});

test('a RAID set becomes disks, layout, stripe and the rest', () => {
  const r = RO.buildOptions({ raid: { on: true, disksText: 'D:\\a.img\n  D:\\b.img \n-\n', layout: 'raid6-left-symmetric', stripe: '64K', orderText: '2, 0 ,1', dataOffset: '1M', delay: '3' } });
  assert.deepEqual(r.options.raid, { disks: ['D:\\a.img', 'D:\\b.img', null], layout: 'raid6-left-symmetric', stripe: 65536, order: [2, 0, 1], data_offset: 1048576, delay: 3 });
  const plain = RO.buildOptions({ raid: { on: true, disksText: 'a\nb\nc', layout: 'left-symmetric', stripe: '16K', orderText: '', dataOffset: '', delay: '' } });
  assert.deepEqual(plain.options.raid, { disks: ['a', 'b', 'c'], layout: 'left-symmetric', stripe: 16384 }, 'defaults are left out');
});

test('a RAID set that makes no sense is explained, not sent', () => {
  const base = { on: true, disksText: 'a\nb\nc', layout: 'left-symmetric', stripe: '64K', orderText: '', dataOffset: '', delay: '' };
  const err = patch => RO.buildOptions({ raid: { ...base, ...patch } }).error;
  assert.match(err({ disksText: 'a' }), /two disks/);
  assert.match(err({ disksText: 'a\n-\n-' }), /one disk can be missing/);
  assert.match(err({ orderText: '0,1' }), /each of the 3 disks once/);
  assert.match(err({ orderText: '0,1,1' }), /each of the 3 disks once/);
  assert.match(err({ orderText: '0,1,3' }), /each of the 3 disks once/);
  assert.match(err({ stripe: '3000' }), /power of two/);
  assert.match(err({ stripe: '256' }), /512/);
  assert.match(err({ dataOffset: 'lots' }), /data offset/);
  assert.match(err({ delay: '0' }), /delay/);
  assert.match(err({ delay: '1.5' }), /delay/);
  assert.equal(err({}), undefined);
});

test('the order text accepts commas and spaces and may be empty', () => {
  assert.deepEqual(RO.parseOrder('', 4), { order: null });
  assert.deepEqual(RO.parseOrder('3 2 1 0', 4), { order: [3, 2, 1, 0] });
  assert.ok(RO.parseOrder('a,b', 2).error);
});

test('the volume list reads well, for volumes that open and ones that do not', () => {
  assert.equal(RO.volumeLabel({ kind: 'NTFS', len: 134086656, offset: 65536, opened: true, items: 99, sampled: 16, verified: 9 }), 'NTFS · 128 MB · at 64 KB · 99 items, 9 of 16 sampled files check out');
  assert.equal(RO.volumeLabel({ kind: 'ext4', len: 1048576, offset: 4194304, opened: true, items: 2, sampled: 0, verified: 0 }), 'ext4 · 1 MB · at 4 MB · 2 items');
  assert.match(RO.volumeLabel({ kind: 'unknown', len: 5000000, offset: 8388608, opened: false }), /does not open/);
});

test('versions and RAID settings are labelled, and fill the form', () => {
  assert.equal(RO.versionLabel({ xid: 7, files: 1, folders: 2 }), 'After transaction 7: 1 file, 2 folders');
  const s = { layout: 'left-symmetric', stripe: 65536, order: [2, 0, 1], data_offset: 0, delay: 1, score: 182 };
  assert.equal(RO.raidLabel(s), 'left-symmetric, 64 KB stripe, disk order 2,0,1 (score 182)');
  assert.deepEqual(RO.raidFields(s), { layout: 'left-symmetric', stripe: '64K', orderText: '2,0,1', dataOffset: '', delay: '' });
  const big = { layout: 'raid4', stripe: 1048576, order: [0, 1, 2], data_offset: 2097152, delay: 2 };
  assert.deepEqual(RO.raidFields(big), { layout: 'raid4', stripe: '1M', orderText: '0,1,2', dataOffset: '2048K', delay: '2' });
  // the form's own text must read back to the setting the detection found
  const back = RO.buildOptions({ raid: { on: true, disksText: 'a\nb\nc', ...RO.raidFields(big) } }).options.raid;
  assert.deepEqual([back.stripe, back.order, back.data_offset, back.delay], [1048576, [0, 1, 2], 2097152, 2]);
});

test('every layout the Rust side knows is offered', () => {
  const names = RO.LAYOUTS.map(l => l[0]);
  for (const n of ['raid0', 'raid1', 'jbod', 'raid4', 'left-symmetric', 'left-asymmetric', 'right-symmetric', 'right-asymmetric', 'raid6-left-symmetric', 'raid6-left-asymmetric', 'raid6-right-symmetric', 'raid6-right-asymmetric']) assert.ok(names.includes(n), n);
  assert.equal(new Set(names).size, names.length);
});

test('the answer of a type test is a sentence per type', () => {
  const text = RO.typeTestText({ size: 100, results: [{ ext: 'a', matched: true, length: 100 }, { ext: 'b', matched: true, length: 40 }, { ext: 'c', matched: true, length: null }, { ext: 'd', matched: false, length: null }] });
  assert.equal(text.split('\n').length, 4);
  assert.match(text, /a: matches, and ends where the file does \(100 bytes\)/);
  assert.match(text, /b: matches; it would end the file at byte 40 of 100/);
  assert.match(text, /c: the start matches, but no end was found/);
  assert.match(text, /d: does not match/);
});

test('alternate data streams are asked for only when ticked', () => {
  assert.deepEqual(RO.buildOptions({}).options, {});
  assert.deepEqual(RO.buildOptions({ streams: false }).options, {});
  assert.deepEqual(RO.buildOptions({ streams: true }).options, { streams: true });
});
