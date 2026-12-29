/* Plain logic of the recover screen (no DOM): the scan modes, the groups and their tags, what "select all" means, which rows of a long
   list are on screen, the health of a volume, the destination line and the texts of the inspector. Loaded before recover.js (window.RV)
   and by the tests (tools/test-ui.ps1). */
(function (root) {
  /* The four ways to scan are the two options of the engine, in every combination. */
  const MODES = [
    { name: 'Quick', deep: false, carve: false, hint: 'Reads the file table and lists the files marked deleted. Minutes.' },
    { name: 'Deep', deep: true, carve: false, hint: 'Also searches the whole volume for records the file system no longer lists.' },
    { name: 'Quick + by type', deep: false, carve: true, hint: 'Quick, then searches free space by file signature (after a format). Names are made up.' },
    { name: 'Deep + by type', deep: true, carve: true, hint: 'Everything: the slowest, finds the most.' },
  ];
  const modeIndex = (deep, carve) => MODES.findIndex(m => m.deep === !!deep && m.carve === !!carve);

  /* The words of the groups are the Rust side's (`Group::word`); the rest is what the screen shows. */
  const GROUPS = [
    { word: 'whole', label: 'Whole', color: 'ok', tip: 'All of it is there and unchanged' },
    { word: 'likely', label: 'Likely', color: 'blue', tip: 'Rebuilt from leftovers or a damaged record: probably right' },
    { word: 'partly', label: 'Partly', color: 'amber', tip: 'Part of the data now belongs to another file' },
    { word: 'overwritten', label: 'Overwritten', color: 'err', tip: 'The space was used again: the data is gone' },
    { word: 'nameonly', label: 'Name only', color: 'gray', tip: 'Only the name is known, or the data cannot be read' },
  ];
  const groupOf = w => GROUPS.find(g => g.word === w) || GROUPS[4];

  /* Tag of one group: the count, and the full name as the tooltip. A group the scan did not report counts 0. */
  function tags(counts, on) {
    return GROUPS.map(g => ({ word: g.word, color: g.color, count: (counts && counts[g.word]) || 0, on: !on || on.has(g.word), title: `${g.label}: ${g.tip}` }));
  }

  /* The groups switched on, as the list of words the service takes; everything on (or nothing on) means no filter. */
  function groupFilter(on) {
    return !on || on.size === 0 || on.size === GROUPS.length ? [] : GROUPS.map(g => g.word).filter(w => on.has(w));
  }

  /* Clicking a tag. With every group on, the click picks that group alone; after that it adds or removes one; when none is left, all are on
     again (an empty list is never what a click on a tag should give). Returns a new set. */
  function toggleGroup(on, word) {
    const all = new Set(GROUPS.map(g => g.word));
    if (!on || on.size === 0 || on.size === all.size) return new Set([word]);
    const next = new Set(on);
    if (next.has(word)) next.delete(word); else next.add(word);
    return next.size ? next : all;
  }

  /* Checkbox of the table header: `shown` are the item numbers the filters match (all of them), `picked` the chosen set. */
  function selectState(shown, picked) {
    const n = shown.reduce((a, i) => a + (picked.has(i) ? 1 : 0), 0);
    return { checked: shown.length > 0 && n === shown.length, indeterminate: n > 0 && n < shown.length, disabled: shown.length === 0, count: n };
  }
  /* Clicking it: everything matching is chosen unless everything matching already is, then those are let go (others stay chosen). */
  function toggleAll(shown, picked) {
    const s = selectState(shown, picked), next = new Set(picked);
    if (s.checked) shown.forEach(i => next.delete(i)); else shown.forEach(i => next.add(i));
    return next;
  }

  /* The rows of a long list that are on screen: fixed row height, a few rows more on each side. */
  function windowRows(scrollTop, height, rowH, total, extra) {
    const e = extra == null ? 4 : extra;
    const first = Math.max(0, Math.floor(scrollTop / rowH) - e);
    const last = Math.min(total, Math.ceil((scrollTop + height) / rowH) + e);
    return { first, last: Math.max(first, last), top: first * rowH, bottom: Math.max(0, (total - Math.max(first, last)) * rowH) };
  }
  /* The pages (of `size` rows) that cover rows first..last-1, those not loaded yet: */
  function pagesNeeded(first, last, size, have) {
    const out = [];
    if (last <= first) return out;
    for (let p = Math.floor(first / size); p <= Math.floor((last - 1) / size); p++) if (!have.has(p)) out.push(p);
    return out;
  }

  /* ---- the sources pane ---- */
  /* Names that Windows or the maker wrote in capitals ("SAMSUNG", "KINGSTON (D:)") in normal case; short words (USB), and anything with a digit
     (a model code such as MZVLB512HBJQ-000H1) stay as they are. */
  function niceName(s) {
    return String(s || '').split(' ').map(w => (/^[A-Z]{4,}$/.test(w) ? w[0] + w.slice(1).toLowerCase() : w)).join(' ');
  }
  /* A name too long for its line is cut in the middle: the start gives way (with an ellipsis), the last characters always show. */
  function splitName(name) {
    const n = String(name || ''), k = Math.min(10, Math.floor(n.length / 3));
    return { head: n.slice(0, n.length - k), tail: n.slice(n.length - k) };
  }
  const diskMeta = d => `${fmtSize(d.size)}${d.usb ? ' · USB' : ''}`;

  /* The health line of a volume, from the sample of its files: fine, damaged, or of a kind that has no check. Red only when damage was found;
     grey when some files cannot be checked; green when every file looked at was checked and is fine. `full` is the whole sentence for a tooltip. */
  function healthLine(v) {
    if (!v || !v.opened) return { kind: 'none', text: 'Does not open', full: 'No file system could be read here' };
    const s = v.sampled || 0, ok = v.verified || 0, bad = v.badFiles || 0, un = Math.max(0, s - ok - bad);
    const files = n => `${n} file${n === 1 ? '' : 's'}`;
    if (v.skipped === 'tempOnSource') return { kind: 'none', text: 'Not checked', full: 'This PC’s temp folder is on the disk being read, and nothing is copied there' };
    if (!s) return v.checked ? { kind: 'none', text: 'No files to check', full: 'No files that can be looked at were found' } : { kind: 'none', text: 'Not checked', full: 'The check has not been run for this volume' };
    if (bad) return { kind: 'bad', text: `${bad} of ${s} files damaged`, full: `Damage found in ${bad} of the ${s} files that were looked at` };
    if (!ok) return { kind: 'none', text: `${files(un)} can’t be checked`, full: `None of the ${s} files that were looked at has a format with a check` };
    if (!un) return { kind: 'ok', text: `${files(ok)} fine`, full: `No damage found in the ${s} files that were looked at` };
    return { kind: 'none', text: `${files(ok)} fine · ${un} can’t be checked`, full: `No damage found in the ${ok} files that can be checked; the other ${un} have no check` };
  }

  /* The volumes of a disk worth listing: tiny ones that do not open (reserved partitions) are left out, unless that would leave nothing.
     Each keeps its place in the full list, which is what choosing one refers to. */
  function visibleVolumes(list) {
    const all = (list || []).map((cand, index) => ({ cand, index }));
    const keep = all.filter(x => x.cand.opened || x.cand.len >= 128 * 1048576);
    return keep.length ? keep : all;
  }
  /* Name and second line of a volume found on `disk` (from recover_disks): with the drive letter when the disk says which one it is. */
  function volumeName(disk, cand, shown) {
    const vols = (disk && disk.volumes) || [];
    const m = vols.find(v => v.offset != null && v.offset === cand.offset) || (vols.length === 1 && shown === 1 ? vols[0] : null);
    if (!cand.opened) return { name: 'Does not open', meta: `${fmtSize(cand.len)}${m ? ` · ${m.letter}` : ' · No drive letter'}` };
    const kind = `${cand.kind} · ${fmtSize(cand.len)}`;
    return m ? { name: `${niceName(m.label) || 'Local disk'} (${m.letter})`, meta: kind } : { name: kind, meta: 'No drive letter' };
  }

  /* ---- the health check of a disk's volumes, one after the other ---- */
  /* Share of the whole check that is done, 0..1: the volumes finished plus the share of the one being looked at. While its file list is read
     (the length of that is not known) the current volume counts for nothing, so the figure never claims more than it knows. `cur` is the last
     {stage: 'list' | 'file', n, total} the service sent for the volume in hand, or null. */
  function checkShare(done, count, cur) {
    if (!count) return 0;
    const within = cur && cur.stage === 'file' && cur.total ? (cur.n - 1) / cur.total : 0;
    return Math.min(1, (done + within) / count);
  }
  const pct = x => Math.round(100 * x);
  /* What the volume in hand is doing, in words: for the line under the bar, and a shorter one for the volume's own row. */
  function checkNow(cur, name) {
    if (!cur || cur.stage !== 'file') return { long: `Reading the file list of ${name}…`, short: 'Reading the file list…', pct: null };
    const p = cur.total ? pct((cur.n - 1) / cur.total) : 0;
    return { long: `Looking at file ${cur.n} of ${cur.total} in ${name} · ${p} %`, short: `File ${cur.n} of ${cur.total} · ${p} %`, pct: p };
  }

  function fmtSize(n) {
    if (n >= 1073741824) return (n / 1073741824).toFixed(n >= 10737418240 ? 0 : 1) + ' GB';
    if (n >= 1048576) return (n / 1048576).toFixed(n >= 10485760 ? 0 : 1) + ' MB';
    if (n >= 1024) return Math.round(n / 1024) + ' KB';
    return n + ' B';
  }

  /* The block "Save to": what the check of the service said, and what the chosen files need. `check` is the answer of recover_dest_check
     (null before a folder was chosen), `need` the bytes of the chosen files, `count` how many. */
  function destLine(dest, check, need, count) {
    if (!dest) return { state: 'none', text: '', bar: 0, room: '' };
    if (!check) return { state: 'wait', text: 'Checking…', bar: 0, room: '' };
    if (!check.ok) return { state: 'refused', text: check.why || 'This folder cannot be used', bar: 0, room: '' };
    const sel = count ? `${count} file${count === 1 ? '' : 's'} selected, ${fmtSize(need)}` : 'nothing selected yet';
    if (!check.total) return { state: 'ok', text: '✓ A different disk', bar: 0, room: sel };
    const short = need > check.free;
    return {
      state: short ? 'full' : 'ok',
      text: short ? `Not enough room: ${fmtSize(need)} needed, ${fmtSize(check.free)} free` : '✓ A different disk',
      bar: Math.min(100, Math.max(count ? 2 : 0, Math.round(100 * need / check.total))),
      room: `${fmtSize(check.free)} free · ${sel}`,
    };
  }

  /* The sectors of a probe as lines: "sectors 90376–90396 (21)", at most 6 shown. */
  function sectorsText(ranges, sectorSize) {
    const ss = sectorSize || 512;
    if (!ranges || !ranges.length) return 'No clusters of its own (the data is inside the file’s record, or empty)';
    const line = r => { const a = Math.floor(r[0] / ss), n = Math.ceil(r[1] / ss); return n <= 1 ? `Sector ${a}` : `Sectors ${a}–${a + n - 1} (${n})`; };
    const shown = ranges.slice(0, 6).map(line);
    if (ranges.length > 6) shown.push(`… and ${ranges.length - 6} more pieces`);
    return shown.join('\n');
  }

  /* Rows of the inspector for a probe answer {sectors, verdict, preview} (any part may be missing while it is still coming). */
  function probeRows(p) {
    if (!p) return { place: 'Looking…', verdict: 'Looking…', preview: null };
    if (p.nameOnly) return { place: 'Not on the disk', verdict: 'Only the name is known', preview: null };
    if (p.ok === false) return { place: 'Could not be read', verdict: p.error || 'Could not be read', preview: null };
    return {
      place: p.sectors === undefined ? 'Looking…' : sectorsText(p.sectors, p.sectorSize),
      verdict: p.verdict || (p.verdictSkipped ? 'Not checked: the file is large' : 'Not checked'),
      preview: p.preview || null,
    };
  }

  /* One stretch of the usage strip: `c` = [in use, whole, likely, partly, overwritten] as shares 0..1. Found files colour it (the largest
     share decides the colour, all of them together how strong); a stretch with none shows only how much of it is in use. */
  function stripCell(c) {
    const g = [['ok', c[1]], ['blue', c[2]], ['amber', c[3]], ['err', c[4]]];
    let best = g[0];
    for (const x of g) if (x[1] > best[1]) best = x;
    const cov = Math.min(1, c[1] + c[2] + c[3] + c[4]);
    return { used: c[0], cov, color: cov > 0.02 ? best[0] : null };
  }
  function stripTitle(c, from, per, i) {
    const pc = x => Math.round(100 * x) + '%', a = from + i * per;
    const found = [['whole', c[1]], ['likely', c[2]], ['partly', c[3]], ['overwritten', c[4]]].filter(x => x[1] > 0.005).map(x => `${x[0]} ${pc(x[1])}`);
    return `${fmtSize(a)} – ${fmtSize(a + per)} · ${pc(c[0])} in use${found.length ? ' · ' + found.join(', ') : ''}`;
  }
  /* The byte range of stretch i (volume bytes), or null when the same one is clicked again. */
  function stripRange(from, per, i, current) {
    const r = [from + i * per, from + (i + 1) * per];
    return current && current[0] === r[0] && current[1] === r[1] ? null : r;
  }

  /* ---- limits on the list: type, size, date; and sorting ---- */
  const CATEGORIES = {
    pictures: ['jpg', 'jpeg', 'png', 'gif', 'bmp', 'tif', 'tiff', 'webp', 'heic', 'raw', 'cr2', 'nef', 'arw', 'svg', 'ico', 'psd'],
    documents: ['doc', 'docx', 'xls', 'xlsx', 'ppt', 'pptx', 'pdf', 'txt', 'rtf', 'odt', 'ods', 'odp', 'csv', 'md', 'epub'],
    video: ['mp4', 'mov', 'avi', 'mkv', 'wmv', 'flv', 'webm', 'm4v', 'mpg', 'mpeg', '3gp'],
    audio: ['mp3', 'wav', 'flac', 'm4a', 'aac', 'ogg', 'wma', 'aiff', 'opus'],
    archives: ['zip', 'rar', '7z', 'tar', 'gz', 'bz2', 'xz', 'iso', 'cab'],
  };
  /* "jpg, .PNG ; docx" -> ['jpg', 'png', 'docx'] (any separator, no dots, no repeats) */
  function parseExts(text) {
    const out = [];
    for (const w of String(text || '').toLowerCase().split(/[\s,;]+/)) {
      const e = w.replace(/^\*?\./, '').replace(/^\*/, '');
      if (e && !out.includes(e)) out.push(e);
    }
    return out;
  }
  /* local midnight of "2024-05-17" in seconds, or null when it is not a date */
  function dayStart(s, plus) {
    const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(String(s || ''));
    if (!m) return null;
    const day = new Date(+m[1], +m[2] - 1, +m[3]);
    if (day.getFullYear() !== +m[1] || day.getMonth() !== +m[2] - 1 || day.getDate() !== +m[3]) return null; // 2024-13-45 is not a day
    return Math.floor(new Date(+m[1], +m[2] - 1, +m[3] + (plus || 0)).getTime() / 1000);
  }
  /* The filter the service takes, from what the screen holds. `st`: text, groupsOn (Set), deletedOnly, cat, exts (text), min, max (sizes as text),
     after, before (dates as text), range ([from, to] or null), sort ({key, desc} or null). `sizeBytes` reads "100K". Returns {filter} or {error}. */
  function buildFilter(st, sizeBytes) {
    const f = { text: st.text || '', groups: groupFilter(st.groupsOn), deletedOnly: !!st.deletedOnly };
    const exts = [...(CATEGORIES[st.cat] || []), ...parseExts(st.exts)];
    if (exts.length) f.exts = [...new Set(exts)];
    for (const [key, field, label] of [['min', 'minSize', 'smallest size'], ['max', 'maxSize', 'largest size']]) {
      const v = String(st[key] || '').trim();
      if (!v) continue;
      const n = sizeBytes(v);
      if (n == null) return { error: `The ${label} is a size such as 100K or 5M.` };
      f[field] = n;
    }
    if (f.minSize != null && f.maxSize != null && f.minSize > f.maxSize) return { error: 'The smallest size is larger than the largest.' };
    if (st.after) { const a = dayStart(st.after, 0); if (a == null) return { error: 'The first date is not a date.' }; f.after = a; }
    if (st.before) { const b = dayStart(st.before, 1); if (b == null) return { error: 'The last date is not a date.' }; f.before = b; }
    if (f.after != null && f.before != null && f.after >= f.before) return { error: 'The first date is after the last.' };
    if (st.range) f.range = [st.range[0], st.range[1]];
    if (st.sort && st.sort.key) { f.sort = st.sort.key; if (st.sort.desc) f.desc = true; }
    return { filter: f };
  }
  /* how many of the limits in the filter popup are set (the groups and the search box show themselves) */
  function activeCount(st) {
    return (st.cat || (st.exts && parseExts(st.exts).length) ? 1 : 0) + (String(st.min || '').trim() || String(st.max || '').trim() ? 1 : 0) + (st.after || st.before ? 1 : 0);
  }
  /* Clicking a column title: first ascending, again descending, a third time back to the order of the scan; another column starts ascending. */
  function nextSort(cur, key) {
    if (!cur || cur.key !== key) return { key, desc: false };
    return cur.desc ? null : { key, desc: true };
  }
  const sortArrow = (cur, key) => (cur && cur.key === key ? (cur.desc ? '▼' : '▲') : '');

  const api = { niceName, splitName, diskMeta, healthLine, visibleVolumes, volumeName, checkShare, checkNow, CATEGORIES, parseExts, dayStart, buildFilter, activeCount, nextSort, sortArrow, stripCell, stripTitle, stripRange, MODES, modeIndex, GROUPS, groupOf, tags, groupFilter, toggleGroup, selectState, toggleAll, windowRows, pagesNeeded, fmtSize, destLine, sectorsText, probeRows };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else root.RV = api;
})(typeof window !== 'undefined' ? window : globalThis);
