/* Plain logic of the "Recover deleted files" options (no DOM): what the form says becomes the options of a scan, a RAID set's disks and
   order are read from text, and the answers of the Rust side get a label. Loaded before app.js (window.RO) and by the tests. */
(function (root) {
  const SIZE = { '': 1, B: 1, K: 1024, M: 1048576, G: 1073741824 };

  /* "64K", "1M", "4096" -> bytes, or null when it is not a size */
  function sizeBytes(text) {
    const m = /^\s*(\d+)\s*([KMG]?)B?\s*$/i.exec(String(text));
    return m ? Number(m[1]) * SIZE[m[2].toUpperCase()] : null;
  }

  function fmtSize(n) {
    if (n >= 1073741824) return (n / 1073741824).toFixed(n >= 10737418240 ? 0 : 1) + ' GB';
    if (n >= 1048576) return Math.round(n / 1048576) + ' MB';
    if (n >= 1024) return Math.round(n / 1024) + ' KB';
    return n + ' B';
  }

  /* One disk per line, "-" for one that is gone. Two disks at least, one missing at most. */
  function parseDisks(text) {
    const disks = String(text).split(/\r?\n/).map(s => s.trim()).filter(Boolean).map(s => s === '-' ? null : s);
    if (disks.length < 2) return { error: 'A RAID set needs two disks or more: one path per line.' };
    if (disks.filter(d => d === null).length > 1) return { error: 'Only one disk can be missing.' };
    return { disks };
  }

  /* "2,0,1": the disk of each position of the array, every disk once. Empty means the order given. */
  function parseOrder(text, n) {
    const t = String(text).trim();
    if (!t) return { order: null };
    const order = t.split(/[\s,]+/).map(Number);
    if (order.length !== n || order.some(x => !Number.isInteger(x) || x < 0 || x >= n) || new Set(order).size !== n)
      return { error: `The order must name each of the ${n} disks once, by number from 0 (for example ${[...Array(n).keys()].reverse().join(',')}).` };
    return { order };
  }

  /* The form -> the `options` of recover_scan_start_with: only what was set, so a plain scan sends {} */
  function buildOptions(f) {
    const o = {};
    if (f.volume) o.volume = { offset: f.volume.offset, len: f.volume.len };
    if (f.version != null && f.version !== '') o.version = Number(f.version);
    if (f.fat && f.fat !== 'auto') o.fat = f.fat;
    if (f.types && f.types.trim()) o.types = f.types;
    if (f.streams) o.streams = true;
    if (f.raid && f.raid.on) {
      const d = parseDisks(f.raid.disksText);
      if (d.error) return { error: d.error };
      const ord = parseOrder(f.raid.orderText, d.disks.length);
      if (ord.error) return { error: ord.error };
      const stripe = sizeBytes(f.raid.stripe);
      if (!stripe || stripe < 512 || (stripe & (stripe - 1))) return { error: 'The stripe is a power of two of 512 bytes or more, such as 64K.' };
      const off = f.raid.dataOffset ? sizeBytes(f.raid.dataOffset) : 0;
      if (off == null) return { error: 'The data offset is a size such as 1M, or empty.' };
      const delay = f.raid.delay ? Number(f.raid.delay) : 1;
      if (!Number.isInteger(delay) || delay < 1) return { error: 'The parity delay is a whole number of rows, 1 or more.' };
      o.raid = { disks: d.disks, layout: f.raid.layout, stripe };
      if (ord.order) o.raid.order = ord.order;
      if (off) o.raid.data_offset = off;
      if (delay > 1) o.raid.delay = delay;
    }
    return { options: o };
  }

  /* "NTFS · 128 MB · at 64 KB · 99 items, 9 of 16 checked" for the volume list */
  function volumeLabel(v) {
    if (!v.opened) return `${v.kind === 'unknown' ? 'A volume that does not open' : v.kind} · ${fmtSize(v.len)} · at ${fmtSize(v.offset)}`;
    return `${v.kind} · ${fmtSize(v.len)} · at ${fmtSize(v.offset)} · ${v.items} items${v.sampled ? `, ${v.verified} of ${v.sampled} sampled files check out` : ''}`;
  }

  function versionLabel(v) { return `After transaction ${v.xid}: ${v.files} file${v.files === 1 ? '' : 's'}, ${v.folders} folder${v.folders === 1 ? '' : 's'}`; }

  /* one setting found by the RAID detection, as the text of the option, and the values to put in the form */
  function raidLabel(s) {
    return `${s.layout}, ${fmtSize(s.stripe)} stripe, disk order ${s.order.join(',')}${s.data_offset ? `, data at ${fmtSize(s.data_offset)}` : ''} (score ${s.score})`;
  }
  function raidFields(s) {
    return { layout: s.layout, stripe: s.stripe % 1048576 === 0 ? s.stripe / 1048576 + 'M' : s.stripe / 1024 + 'K', orderText: s.order.join(','), dataOffset: s.data_offset ? (s.data_offset / 1024) + 'K' : '', delay: s.delay > 1 ? String(s.delay) : '' };
  }

  /* what the type test said, as one sentence per type */
  function typeTestText(r) {
    return r.results.map(t => !t.matched ? `${t.ext}: does not match the start of the file` : t.length == null ? `${t.ext}: the start matches, but no end was found` : t.length === r.size ? `${t.ext}: matches, and ends where the file does (${t.length} bytes)` : `${t.ext}: matches; it would end the file at byte ${t.length} of ${r.size}`).join('\n');
  }

  const LAYOUTS = [
    ['left-symmetric', 'RAID 5, left-symmetric (most common)'], ['left-asymmetric', 'RAID 5, left-asymmetric'], ['right-symmetric', 'RAID 5, right-symmetric'], ['right-asymmetric', 'RAID 5, right-asymmetric'],
    ['raid6-left-symmetric', 'RAID 6, left-symmetric'], ['raid6-left-asymmetric', 'RAID 6, left-asymmetric'], ['raid6-right-symmetric', 'RAID 6, right-symmetric'], ['raid6-right-asymmetric', 'RAID 6, right-asymmetric'],
    ['raid4', 'RAID 4'], ['raid0', 'RAID 0'], ['raid1', 'RAID 1 (mirror)'], ['jbod', 'Disks one after another (JBOD)'],
  ];

  const api = { sizeBytes, fmtSize, parseDisks, parseOrder, buildOptions, volumeLabel, versionLabel, raidLabel, raidFields, typeTestText, LAYOUTS };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else root.RO = api;
})(typeof window !== 'undefined' ? window : globalThis);
