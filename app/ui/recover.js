/* ---------- recover deleted files ----------
   The screen (sources | results | inspector). The Rust side reads the drive or image and sends recover:* events; what can be decided
   without the page is in recoveryview.js (RV) and recoveropts.js (RO), both tested with node. Loaded after app.js, so it can use its
   helpers: $, $$, call, esc, fmt, toast, fail, T, S. Nothing here writes to a source. */
const RC = {
  id: null, busy: false, starting: false, early: [],
  srcs: [], sel: null, vols: {}, volReq: {}, verReq: null, raidReq: null,
  mode: 0, types: '', dest: localStorage.getItem('rcDest') || '', destCheck: null,
  groupsOn: new Set(RV.GROUPS.map(g => g.word)), counts: null, total: 0,
  pages: new Map(), asked: new Set(), gen: 0, pageSize: 200, rowH: 30, allN: [],
  picks: new Set(), pickBytes: 0, cur: null, probe: null, hex: null, map: null, range: null, sort: null, copying: false, wantSectors: false,
};

/* ---- sources ---- */
const rcStore = (k, d) => { try { return JSON.parse(localStorage.getItem(k)) || d; } catch { return d; } };
function rcDrives() {
  const out = [];
  for (const l of S.locs || []) {
    if (l.kind === 'pc' && /^pc:[A-Za-z]:$/.test(l.id)) out.push({ key: '\\\\.\\' + l.id.slice(3), kind: 'drive', label: l.label || l.id.slice(3), source: '\\\\.\\' + l.id.slice(3), sub: 'drive' });
    else if (l.kind === 'apfs' && /^disk:\d+$/.test(l.id)) out.push({ key: '\\\\.\\PhysicalDrive' + l.id.split(':')[1], kind: 'drive', label: l.label, source: '\\\\.\\PhysicalDrive' + l.id.split(':')[1], sub: 'disk' });
  }
  return out;
}
function rcBuildSources() {
  const keep = RC.srcs.filter(s => s.kind !== 'drive');
  const have = new Set(keep.map(s => s.key));
  const extra = [];
  for (const p of rcStore('rcImages', [])) if (!have.has(p)) extra.push({ key: p, kind: 'image', label: p.split(/[\\/]/).pop(), source: p, sub: 'image' });
  for (const r of rcStore('rcRaids', [])) if (!have.has(r.key)) extra.push({ key: r.key, kind: 'raid', label: r.label, source: '', sub: 'RAID', raid: r.raid });
  RC.srcs = [...rcDrives(), ...keep, ...extra];
  if (RC.sel && !RC.srcs.some(s => s.key === RC.sel)) RC.sel = null;
}
const rcSrc = () => RC.srcs.find(s => s.key === RC.sel) || null;
function rcVolLabel(v) { return v.opened ? `${v.kind} · ${RV.fmtSize(v.len)}` : 'A volume that does not open'; }
function rcRenderSources() {
  const part = (title, kind) => {
    const list = RC.srcs.filter(s => s.kind === kind);
    if (!list.length) return '';
    return `<div class="rcsh">${title}</div>` + list.map(s => {
      const on = s.key === RC.sel;
      let h = `<div class="rcsrc ${on ? 'on' : ''}" data-k="${esc(s.key)}"><div class="n"><span>${esc(s.label)}</span><span class="s">${esc(s.sub)}</span></div></div>`;
      if (on && s.kind !== 'raid') {
        const v = RC.vols[s.key];
        if (!v || v.loading) h += '<div class="rcsrc sub"><span class="s">Checking volumes…</span></div>';
        else if (v.error) h += `<div class="rcsrc sub"><span class="s">${esc(v.error)}</span></div>`;
        else h += v.list.map((x, i) => {
          const p = RV.healthPct(x), cls = p == null ? '' : p >= 90 ? '' : p >= 60 ? 'warn' : 'bad';
          const chosen = v.chosen === i || (v.chosen == null && i === v.list.findIndex(y => y.opened));
          return `<div class="rcsrc sub ${chosen ? 'on' : ''}" data-v="${i}"><div class="n"><span>${esc(rcVolLabel(x))}</span></div><div class="rcbar ${cls}"><i style="width:${p == null ? 0 : p}%"></i></div><span class="s">${esc(RV.healthText(x))}</span></div>`;
        }).join('');
      }
      return h;
    }).join('');
  };
  $('#rcSrcList').innerHTML = part('Drives', 'drive') + part('Images', 'image') + part('RAID sets', 'raid') || '<div class="rcempty">No drives found. Add an image.</div>';
}
function rcSelect(key) {
  RC.sel = key;
  const s = rcSrc();
  if (s && s.kind !== 'raid' && !RC.vols[key]) {
    RC.vols[key] = { loading: true, list: [], chosen: null };
    call('recover_volumes_start', { source: s.source, deep: false }).then(id => { RC.volReq[id] = key; }).catch(e => { RC.vols[key] = { error: String(e && e.message || e), list: [] }; rcRenderSources(); });
  }
  rcRenderSources();
}
$('#rcSrcList').addEventListener('click', e => {
  const v = e.target.closest('[data-v]'), k = e.target.closest('[data-k]');
  if (v && RC.vols[RC.sel]) { RC.vols[RC.sel].chosen = +v.dataset.v; rcRenderSources(); }
  else if (k) rcSelect(k.dataset.k);
});

/* ---- popups: one open at a time ---- */
function rcClosePops(except) {
  for (const [pop, btn] of [['#rcModeMenu', '#rcMode'], ['#rcFilt', '#rcFiltBtn'], ['#rcSet', '#rcSetBtn'], ['#rcAddMenu', '#rcAddBtn']]) if (pop !== except) { $(pop).classList.remove('open'); $(btn).classList.remove('open'); }
}
function rcPop(pop, btn) { return e => { e.stopPropagation(); rcClosePops(pop); $(btn).classList.toggle('open', $(pop).classList.toggle('open')); }; }
$('#rcMode').onclick = rcPop('#rcModeMenu', '#rcMode');
$('#rcSetBtn').onclick = rcPop('#rcSet', '#rcSetBtn');
$('#rcFiltBtn').onclick = rcPop('#rcFilt', '#rcFiltBtn');
$('#rcFilt').addEventListener('click', e => e.stopPropagation());
$('#rcAddBtn').onclick = rcPop('#rcAddMenu', '#rcAddBtn');
$('#ovRecover').addEventListener('click', e => { if (!e.target.closest('.rcmenu,.rcpop')) rcClosePops(); });
$('#rcSet').addEventListener('click', e => e.stopPropagation());

/* ---- scan mode ---- */
function rcSetMode(i) {
  RC.mode = i;
  const m = RV.MODES[i];
  $('#rcMode').textContent = m.name + ' ▾'; $('#rcDeep').checked = m.deep; $('#rcCarve').checked = m.carve;
  $('#rcModeMenu').innerHTML = RV.MODES.map((x, k) => `<div class="rcmi ${k === i ? 'on' : ''}" data-k="${k}"><span class="ck">${k === i ? '✓' : ''}</span><span>${esc(x.name)}<small>${esc(x.hint)}</small></span></div>`).join('');
  if (!RC.busy) rcStatus(`Ready · ${m.name}`, null, '');
}
$('#rcModeMenu').addEventListener('click', e => { const k = e.target.closest('[data-k]'); if (k) { rcSetMode(+k.dataset.k); rcClosePops(); } });
$('#rcDeep').onchange = $('#rcCarve').onchange = () => rcSetMode(Math.max(0, RV.modeIndex($('#rcDeep').checked, $('#rcCarve').checked)));

/* ---- status bar ---- */
function rcStatus(text, pct, pctText) {
  $('#rcStat').textContent = text || '';
  $('#rcBarBox').style.visibility = pct == null ? 'hidden' : 'visible';
  if (pct != null) $('#rcBar').style.width = pct + '%';
  $('#rcPct').textContent = pctText == null ? (pct == null ? '' : pct + ' %') : pctText;
}
function rcBusy(on) {
  RC.busy = on;
  $('#rcScan').textContent = on && !RC.copying ? '■ Stop' : '▶ Scan';
  rcSelectionUi();
}

/* ---- tags, legend ---- */
function rcRenderTags() {
  $('#rcTags').innerHTML = RV.tags(RC.counts, RC.groupsOn).map(t => `<span class="rctag c-${t.color} ${t.on ? 'on' : ''}" data-w="${t.word}" title="${esc(t.title)}"><i class="rcdot"></i>${t.count}</span>`).join('');
}
$('#rcTags').addEventListener('click', e => { const t = e.target.closest('[data-w]'); if (t) { RC.groupsOn = RV.toggleGroup(RC.groupsOn, t.dataset.w); rcReload(); } });
function rcRenderLegend() {
  $('#rcLegend').innerHTML = (RC.range ? '<span style="color:var(--a2)">Only files in the chosen stretch of the disk. Click it again to show all.</span>' : '<span>Chance of getting the file back:</span>') + RV.GROUPS.map(g => `<span class="c-${g.color}"><i class="rcdot"></i>${esc(g.label)}</span>`).join('');
}
rcRenderLegend();
function rcRenderMap() {
  const box = $('#rcMap'), m = RC.map;
  box.classList.toggle('on', !!m);
  if (!m) { box.innerHTML = ''; return; }
  box.innerHTML = m.cells.map((c, i) => {
    const s = RV.stripCell(c), sel = RC.range && RC.range[0] === m.from + i * m.per;
    const bg = s.color ? `color-mix(in srgb, var(--${s.color}) ${Math.round(30 + 70 * s.cov)}%, transparent)` : `rgba(255,255,255,${(0.05 + 0.22 * s.used).toFixed(2)})`;
    return `<i data-c="${i}" title="${esc(RV.stripTitle(c, m.from, m.per, i))}" style="flex:1;background:${bg};${sel ? 'outline:2px solid var(--text);outline-offset:-2px;' : ''}cursor:pointer"></i>`;
  }).join('');
}
$('#rcMap').addEventListener('click', e => {
  const c = e.target.closest('[data-c]');
  if (!c || !RC.map) return;
  RC.range = RV.stripRange(RC.map.from, RC.map.per, +c.dataset.c, RC.range);
  rcRenderLegend(); rcRenderMap(); rcReload();
});

/* ---- the list: only the rows in view exist, pages of 200 come from the service ---- */
const rcState = () => ({ text: $('#rcFilter').value, groupsOn: RC.groupsOn, deletedOnly: $('#rcDeleted').checked, cat: $('#rcCat').value, exts: $('#rcExts').value, min: $('#rcMin').value, max: $('#rcMax').value, after: $('#rcAfter').value, before: $('#rcBefore').value, range: RC.range, sort: RC.sort });
/* The filter of the service from what the screen holds; a limit that is not written properly is said, and the list stays as it was. */
function rcQuery() {
  const r = RV.buildFilter(rcState(), RO.sizeBytes);
  $('#rcFiltErr').textContent = r.error || '';
  const n = RV.activeCount(rcState());
  $('#rcFiltBadge').textContent = n || ''; $('#rcFiltBadge').classList.toggle('on', n > 0);
  return r.filter || null;
}
const rcItem = i => { const p = RC.pages.get(Math.floor(i / RC.pageSize)); return p ? p[i % RC.pageSize] : null; };
async function rcFetch(page, gen) {
  const q = rcQuery();
  if (!q) return null;
  let r;
  try { r = await call('recover_list', { id: RC.id, filter: q, offset: page * RC.pageSize, limit: RC.pageSize }); }
  catch (e) { if (gen === RC.gen) fail(e); return null; }
  if (gen !== RC.gen) return null; // the filters changed meanwhile: this answer is for an older list
  RC.pages.set(page, r.items);
  return r;
}
async function rcReload() {
  if (RC.id == null || RC.starting) return;
  const gen = ++RC.gen;
  RC.pages.clear(); RC.asked.clear(); RC.allN = [];
  rcRenderTags();
  const r = await rcFetch(0, gen);
  if (!r) return;
  RC.total = r.total; RC.counts = r.counts;
  $('#rcRows').scrollTop = 0;
  rcRenderTags(); rcRender();
  call('recover_pick', { id: RC.id, filter: rcQuery() }).then(n => { if (gen === RC.gen) { RC.allN = n; rcSelectionUi(); } }).catch(() => { });
}
function rcRender() {
  const box = $('#rcRows');
  if (RC.id == null || !RC.total) {
    box.innerHTML = `<div class="rcempty">${RC.id == null ? 'Choose a drive or an image on the left, then press Scan.' : 'Nothing found with these filters.'}</div>`;
    rcSelectionUi();
    return;
  }
  const w = RV.windowRows(box.scrollTop, box.clientHeight || 400, RC.rowH, RC.total);
  let html = `<div style="height:${w.top}px"></div>`;
  for (let i = w.first; i < w.last; i++) {
    const f = rcItem(i);
    if (!f) { html += `<div class="rcrow"><span></span><span class="m">…</span></div>`; continue; }
    const g = RV.groupOf(f.group), dir = f.path.length > f.name.length ? f.path.slice(0, f.path.length - f.name.length - 1) : '';
    html += `<div class="rcrow ${RC.cur === f.n ? 'sel' : ''}" data-n="${f.n}" data-i="${i}"><input type="checkbox" data-n="${f.n}" ${RC.picks.has(f.n) ? 'checked' : ''}><span class="p" title="${esc(f.path)}">${esc(f.name)}</span><span class="p m">${esc(dir || '—')}</span><span class="m">${fmt(f.size)}</span><span class="m">${f.mtime ? new Date(f.mtime * 1000).toLocaleDateString() : '—'}</span><span class="rcg c-${g.color}">${esc(g.label)}</span></div>`;
  }
  html += `<div style="height:${w.bottom}px"></div>`;
  box.innerHTML = html;
  for (const p of RV.pagesNeeded(w.first, w.last, RC.pageSize, new Set([...RC.pages.keys(), ...RC.asked]))) {
    RC.asked.add(p);
    const gen = RC.gen;
    rcFetch(p, gen).then(r => { if (r && gen === RC.gen) rcRender(); });
  }
  rcSelectionUi();
}
let rcFrame = 0;
$('#rcRows').addEventListener('scroll', () => { if (!rcFrame) rcFrame = requestAnimationFrame(() => { rcFrame = 0; rcRender(); }); });
$('#rcRows').addEventListener('click', e => {
  const row = e.target.closest('.rcrow[data-n]');
  if (!row) return;
  const n = +row.dataset.n;
  if (e.target.type === 'checkbox') { if (e.target.checked) RC.picks.add(n); else RC.picks.delete(n); rcSelectionUi(); return; }
  RC.cur = n; RC.probe = null; rcRender(); rcInspect(); rcProbe(n);
});
$('#rcAll').onchange = () => { RC.picks = RV.toggleAll(RC.allN, RC.picks); rcRender(); };
let rcTimer;
$('#rcFilter').addEventListener('input', () => { clearTimeout(rcTimer); rcTimer = setTimeout(rcReload, 200); });
$('#rcDeleted').onchange = rcReload;
for (const id of ['#rcCat', '#rcExts', '#rcMin', '#rcMax', '#rcAfter', '#rcBefore']) $(id).addEventListener(id === '#rcCat' || id.includes('fter') || id.includes('efore') ? 'change' : 'input', () => { clearTimeout(rcTimer); rcTimer = setTimeout(rcReload, 250); });
$('#rcFiltClear').onclick = () => { for (const id of ['#rcCat', '#rcExts', '#rcMin', '#rcMax', '#rcAfter', '#rcBefore']) $(id).value = ''; rcReload(); };
const rcHeads = { name: 'Name', folder: 'Folder', size: 'Size', modified: 'Modified', chance: 'Chance' };
function rcRenderHeads() {
  for (const h of $$('#ovRecover .rcrow.h [data-sort]')) { const k = h.dataset.sort; h.innerHTML = esc(rcHeads[k]) + (RC.sort && RC.sort.key === k ? `<span class="ar">${RV.sortArrow(RC.sort, k)}</span>` : ''); h.title = 'Sort by ' + rcHeads[k].toLowerCase(); }
}
$('#ovRecover .rcrow.h').addEventListener('click', e => { const h = e.target.closest('[data-sort]'); if (!h) return; RC.sort = RV.nextSort(RC.sort, h.dataset.sort); rcRenderHeads(); rcReload(); });
rcRenderHeads();

/* ---- selection: header checkbox, count, size of the choice ---- */
let rcSizeTimer;
function rcSelectionUi() {
  const s = RV.selectState(RC.allN, RC.picks);
  const all = $('#rcAll');
  all.checked = s.checked; all.indeterminate = s.indeterminate; all.disabled = s.disabled;
  $('#rcSel').textContent = `${RC.picks.size} selected`;
  $('#rcGo').disabled = !RC.picks.size || RC.busy;
  clearTimeout(rcSizeTimer);
  rcSizeTimer = setTimeout(async () => {
    if (RC.id == null) return;
    try { RC.pickBytes = RC.picks.size ? await call('recover_size', { id: RC.id, picks: [...RC.picks] }) : 0; } catch { RC.pickBytes = 0; }
    rcInspect();
  }, 120);
}

/* ---- destination ---- */
async function rcCheckDest() {
  RC.destCheck = null;
  if (RC.id != null && RC.dest) { try { RC.destCheck = await call('recover_dest_check', { id: RC.id, dest: RC.dest }); } catch (e) { RC.destCheck = { ok: false, why: String(e && e.message || e) }; } }
  rcInspect();
}
async function rcChooseDest() {
  const d = await T.dialog.open({ directory: true, title: 'Recover to (a folder on another drive)' }).catch(() => null);
  if (!d) return false;
  RC.dest = d; localStorage.setItem('rcDest', d);
  await rcCheckDest();
  return true;
}

/* ---- inspector ---- */
async function rcProbe(n) {
  try { await call('recover_probe_start', { id: RC.id, n }); } catch (e) { if (RC.cur === n) { RC.probe = { n, ok: false, error: String(e && e.message || e) }; rcInspect(); } }
}
function rcDrawPreview(p) {
  const c = $('#rcPrev');
  if (!c || !p || !p.preview) return;
  const bin = atob(p.preview.data), px = new Uint8ClampedArray(bin.length);
  for (let i = 0; i < bin.length; i++) px[i] = bin.charCodeAt(i);
  c.width = p.preview.w; c.height = p.preview.h;
  c.getContext('2d').putImageData(new ImageData(px, p.preview.w, p.preview.h), 0, 0);
}
function rcDestBlock() {
  const d = RV.destLine(RC.dest, RC.destCheck, RC.pickBytes, RC.picks.size);
  return `<div class="rcdest"><div class="rcsh" style="margin:0 0 6px">Save to</div><div class="fld"><span title="${esc(RC.dest)}">${esc(RC.dest || 'No folder chosen')}</span><button class="btn flat" id="rcChange" style="padding:2px 8px">${RC.dest ? 'Change…' : 'Choose…'}</button></div>
    <div class="${d.state === 'ok' ? 'ok' : d.state === 'refused' || d.state === 'full' ? 'no' : 'rcnote'}" style="margin-top:6px;font-size:12.5px">${esc(d.text)}</div>
    ${d.state === 'ok' || d.state === 'full' ? `<div class="rcbar ${d.state === 'full' ? 'bad' : ''}" style="margin-top:8px"><i style="width:${d.bar}%"></i></div><div class="rcnote" style="margin-top:4px;font-size:11.5px">${esc(d.room)}</div>` : ''}</div>`;
}
function rcInspect() {
  const box = $('#rcInsp');
  const f = RC.cur == null ? null : [...RC.pages.values()].flat().find(x => x && x.n === RC.cur);
  if (!f) {
    box.innerHTML = `<div class="rcempty flex1">Select a file to see why it is rated as it is.</div>${rcDestBlock()}`;
    return;
  }
  const g = RV.groupOf(f.group), dir = f.path.length > f.name.length ? f.path.slice(0, f.path.length - f.name.length - 1) : '';
  const gone = f.group === 'nameonly';
  const pr = RV.probeRows(RC.probe && RC.probe.n === f.n ? RC.probe : null);
  box.innerHTML = `<div><div class="nm">${esc(f.name)}</div><span class="rcg c-${g.color}">${esc(g.label)}</span></div>
    <div class="rcprev">${pr.preview ? '<canvas id="rcPrev"></canvas>' : `<span>${esc((f.name.split('.').pop() || 'file').slice(0, 5).toUpperCase())}</span>`}</div>
    <div class="kv"><span>Size</span><span>${fmt(f.size)}</span><span>Modified</span><span>${f.mtime ? new Date(f.mtime * 1000).toLocaleString() : '—'}</span><span>Folder</span><span>${esc(dir || '—')}</span><span>On disk</span><span>${esc(pr.place)}</span><span>Check</span><span>${esc(pr.verdict)}</span></div>
    <div style="display:flex;gap:7px;flex-wrap:wrap"><button class="btn" id="rcSectors" ${gone ? 'disabled' : ''}>Copy sector list</button><button class="btn" id="rcHex" ${gone ? 'disabled' : ''}>Hex</button></div>
    <div class="nt">${esc(f.note || g.tip)}</div>
    <div class="flex1"></div>${rcDestBlock()}
    <button class="btn primary" id="rcOne" ${gone ? 'disabled' : ''}>Recover this file…</button>`;
  rcDrawPreview(RC.probe && RC.probe.n === f.n ? RC.probe : null);
}
$('#rcInsp').addEventListener('click', async e => {
  if (e.target.closest('#rcChange')) { await rcChooseDest(); }
  else if (e.target.closest('#rcHex') && RC.cur != null) rcHexShow(RC.cur, 0);
  else if (e.target.closest('#rcSectors') && RC.cur != null) {
    RC.wantSectors = true;
    try { await call('recover_sectors_start', { id: RC.id, picks: [RC.cur], unit: 'sectors', sectorSize: 512, csv: false }); } catch (err) { RC.wantSectors = false; fail(err); }
  } else if (e.target.closest('#rcOne') && RC.cur != null) rcRecover([RC.cur]);
});
$('#rcGo').onclick = () => rcRecover([...RC.picks]);

/* ---- hex: the bytes where the file begins on the disk, one sector at a time ---- */
async function rcHexShow(n, offset) {
  RC.hex = { n, offset };
  $('#ovHex').classList.add('show');
  $('#rcHexText').textContent = 'Reading…'; $('#rcHexWhere').textContent = '';
  $('#rcHexPrev').disabled = true; $('#rcHexNext').disabled = true;
  try { await call('recover_hex_start', { id: RC.id, n, offset, len: 512 }); } catch (e) { $('#rcHexText').textContent = String(e && e.message || e); }
}
$('#rcHexPrev').onclick = () => RC.hex && rcHexShow(RC.hex.n, Math.max(0, RC.hex.offset - 512));
$('#rcHexNext').onclick = () => RC.hex && rcHexShow(RC.hex.n, RC.hex.offset + 512);
$('#rcHexClose').onclick = () => { RC.hex = null; $('#ovHex').classList.remove('show'); };

/* ---- scan ---- */
function rcForm() {
  const s = rcSrc(), v = s && RC.vols[s.key];
  const vol = v && v.chosen != null ? v.list[v.chosen] : null;
  return { volume: vol, version: $('#rcVersion').value, fat: $('#rcFat').value, types: RC.types, streams: $('#rcStreams').checked, raid: s && s.kind === 'raid' ? { on: true, ...s.raid } : { on: false } };
}
$('#rcScan').onclick = async () => {
  if (RC.busy) { if (RC.id != null) { call('recover_cancel', { id: RC.id }).catch(() => { }); rcStatus('Stopping…', null, ''); } return; }
  const s = rcSrc();
  if (!s) return toast('Choose a drive or an image on the left first');
  const built = RO.buildOptions(rcForm());
  if (built.error) return toast(built.error);
  RC.map = null; RC.range = null; rcRenderMap(); rcRenderLegend();
  RC.starting = true; RC.early = []; RC.picks.clear(); RC.cur = null; RC.counts = null; RC.total = 0; RC.pages.clear(); RC.allN = [];
  $('#rcOut').innerHTML = ''; rcRenderTags(); rcRender(); rcInspect(); rcBusy(true); rcStatus('Starting…', 0, '');
  try { RC.id = await call('recover_scan_start_with', { source: s.source, partition: null, deep: $('#rcDeep').checked, carve: $('#rcCarve').checked, options: built.options }); }
  catch (e) { RC.starting = false; rcBusy(false); rcStatus(`Ready · ${RV.MODES[RC.mode].name}`, null, ''); return fail(e); }
  RC.starting = false;
  const early = RC.early; RC.early = [];
  for (const [fn, ev] of early) fn(ev); // events that came before the answer with the number of the scan
};

/* ---- copy ---- */
async function rcRecover(picks) {
  if (RC.busy) return;
  if (!picks.length) return toast('Select something first');
  if (!RC.dest && !(await rcChooseDest())) return;
  await rcCheckDest();
  if (!RC.destCheck || !RC.destCheck.ok) return toast((RC.destCheck && RC.destCheck.why) || 'Choose another folder');
  RC.copying = true; rcBusy(true); $('#rcOut').innerHTML = ''; rcStatus('Copying…', 0, '');
  try { await call('recover_copy_start', { id: RC.id, picks, dest: RC.dest, partition: null }); }
  catch (e) { RC.copying = false; rcBusy(false); rcStatus(`Ready · ${RV.MODES[RC.mode].name}`, null, ''); fail(e); }
}

/* ---- adding sources ---- */
$('#rcAddImage').onclick = async () => {
  rcClosePops();
  const f = await T.dialog.open({ multiple: false, title: 'Open a disk image', filters: [{ name: 'Disk images', extensions: ['img', 'dmg', 'raw', 'bin', 'vhd', 'iso'] }, { name: 'All files', extensions: ['*'] }] }).catch(() => null);
  if (f) rcAddImagePath(f);
};
function rcAddImagePath(f) {
  const list = rcStore('rcImages', []).filter(x => x !== f); list.unshift(f); localStorage.setItem('rcImages', JSON.stringify(list.slice(0, 8)));
  rcBuildSources(); rcSelect(f);
}
$('#rcAddRaid').onclick = () => { rcClosePops(); $('#rcRaidInfo').textContent = ''; $('#ovRaid').classList.add('show'); };
$('#rcRaidLayout').innerHTML = RO.LAYOUTS.map(l => `<option value="${l[0]}">${esc(l[1])}</option>`).join('');
const rcRaidField = { layout: '#rcRaidLayout', stripe: '#rcRaidStripe', orderText: '#rcRaidOrder', dataOffset: '#rcRaidOffset', delay: '#rcRaidDelay' };
$('#rcRaidCancel').onclick = () => $('#ovRaid').classList.remove('show');
$('#rcRaidAdd').onclick = async () => {
  const f = await T.dialog.open({ multiple: true, title: 'The disk images of the RAID set' }).catch(() => null);
  if (!f) return;
  const t = $('#rcRaidDisks');
  t.value = (t.value.trim() ? t.value.trim() + '\n' : '') + (Array.isArray(f) ? f : [f]).join('\n');
};
$('#rcRaidDetect').onclick = async () => {
  const d = RO.parseDisks($('#rcRaidDisks').value);
  if (d.error) return toast(d.error);
  $('#rcRaidInfo').textContent = 'Trying the likely settings. This reads the disks many times and takes a while…'; $('#rcRaidDetect').disabled = true;
  try { RC.raidReq = await call('recover_raid_detect_start', { disks: d.disks }); }
  catch (e) { $('#rcRaidDetect').disabled = false; $('#rcRaidInfo').textContent = ''; fail(e); }
};
$('#rcRaidUse').onclick = () => {
  const form = { disksText: $('#rcRaidDisks').value, layout: $('#rcRaidLayout').value, stripe: $('#rcRaidStripe').value, orderText: $('#rcRaidOrder').value, dataOffset: $('#rcRaidOffset').value, delay: $('#rcRaidDelay').value };
  const b = RO.buildOptions({ raid: { on: true, ...form } });
  if (b.error) return toast(b.error);
  const key = 'raid:' + Date.now(), label = `RAID set (${b.options.raid.disks.length} disks)`;
  const list = rcStore('rcRaids', []); list.unshift({ key, label, raid: form }); localStorage.setItem('rcRaids', JSON.stringify(list.slice(0, 6)));
  $('#ovRaid').classList.remove('show'); rcBuildSources(); rcSelect(key);
};

/* ---- own file types, earlier states ---- */
$('#rcTypesBtn').onclick = () => { rcClosePops(); $('#rcTypes').value = RC.types; $('#ovTypes').classList.add('show'); };
$('#rcTypesDone').onclick = () => { RC.types = $('#rcTypes').value; $('#ovTypes').classList.remove('show'); };
$('#rcMakeType').onclick = async () => {
  const ext = $('#rcTypeExt').value.trim();
  if (!ext) return toast('Say the extension of the sample files first');
  const dir = await T.dialog.open({ directory: true, title: 'A folder with sample files of one type (two or more)' }).catch(() => null);
  if (!dir) return;
  try { const r = await call('recover_make_type', { ext, dir }); const t = $('#rcTypes'); t.value = (t.value.trim() ? t.value.trim() + '\n' : '') + r.line; $('#rcTypeInfo').textContent = `Made from ${r.samples} samples.`; }
  catch (e) { $('#rcTypeInfo').textContent = (e && e.message) || String(e); }
};
$('#rcTestType').onclick = async () => {
  if (!$('#rcTypes').value.trim()) return toast('Write or make a file type first');
  const file = await T.dialog.open({ multiple: false, title: 'A file of the type' }).catch(() => null);
  if (!file) return;
  try { $('#rcTypeInfo').textContent = RO.typeTestText(await call('recover_test_type', { types: $('#rcTypes').value, file })); }
  catch (e) { $('#rcTypeInfo').textContent = (e && e.message) || String(e); }
};
$('#rcFindVer').onclick = async () => {
  const s = rcSrc();
  if (!s) return toast('Choose a drive or an image first');
  const b = RO.buildOptions({ ...rcForm(), version: '' });
  if (b.error) return toast(b.error);
  $('#rcFindVer').disabled = true;
  try { RC.verReq = await call('recover_versions_start', { source: s.source, partition: null, options: b.options }); } catch (e) { $('#rcFindVer').disabled = false; fail(e); }
};

/* ---- imaging a failing disk ---- */
const rcImg = { id: null, out: '', busy: false, starting: false, early: [] };
$('#rcImage').onclick = () => {
  const s = rcSrc();
  if (!s || s.kind === 'raid') return toast('Choose a drive or an image on the left first (a RAID set cannot be imaged here)');
  if (rcImg.busy) { $('#ovImage').classList.add('show'); return; }
  $('#rcImgSrc').textContent = s.source; $('#rcImgInfo').textContent = ''; $('#rcImgBarBox').style.visibility = 'hidden'; $('#rcImgOpen').style.display = 'none';
  $('#ovImage').classList.add('show');
};
$('#rcImgPick').onclick = async () => {
  const f = await T.dialog.save({ title: 'Save the image as', defaultPath: 'disk-image.img', filters: [{ name: 'Disk image', extensions: ['img'] }] }).catch(() => null);
  if (f) { rcImg.out = f; $('#rcImgOut').textContent = f; }
};
function rcImgBusy(on) {
  rcImg.busy = on;
  $('#rcImgGo').style.display = on ? 'none' : ''; $('#rcImgStop').style.display = on ? '' : 'none'; $('#rcImgClose').disabled = on;
  $('#rcImgPick').disabled = on; $('#rcImgPasses').disabled = on; $('#rcImgReverse').disabled = on;
}
$('#rcImgGo').onclick = async () => {
  const s = rcSrc();
  if (!s) return;
  if (!rcImg.out) return toast('Choose where to save the image first');
  rcImg.starting = true; rcImg.early = []; rcImgBusy(true);
  $('#rcImgInfo').textContent = 'Starting…'; $('#rcImgBarBox').style.visibility = 'visible'; $('#rcImgBar').style.width = '0'; $('#rcImgOpen').style.display = 'none';
  try { rcImg.id = await call('recover_image_start', { source: s.source, partition: null, out: rcImg.out, passes: +$('#rcImgPasses').value, reverse: $('#rcImgReverse').checked }); }
  catch (e) { rcImg.starting = false; rcImgBusy(false); $('#rcImgInfo').textContent = ''; $('#rcImgBarBox').style.visibility = 'hidden'; return fail(e); }
  rcImg.starting = false;
  const early = rcImg.early; rcImg.early = [];
  for (const [fn, ev] of early) fn(ev);
};
$('#rcImgStop').onclick = () => { if (rcImg.id != null) { call('recover_cancel', { id: rcImg.id }).catch(() => { }); $('#rcImgInfo').textContent = 'Stopping…'; } };
$('#rcImgClose').onclick = () => $('#ovImage').classList.remove('show');
$('#rcImgOpen').onclick = () => { $('#ovImage').classList.remove('show'); if (rcImg.done) rcAddImagePath(rcImg.done); };

/* ---- saved scans ---- */
$('#rcSaveScan').onclick = async () => {
  if (RC.id == null || RC.starting || RC.busy) return toast('Scan something first');
  const f = await T.dialog.save({ title: 'Save this scan', defaultPath: 'found.scan', filters: [{ name: 'Scan', extensions: ['scan'] }] }).catch(() => null);
  if (!f) return;
  try { await call('recover_save_scan', { id: RC.id, path: f }); toast('Scan saved'); } catch (e) { fail(e); }
};
$('#rcOpenScan').onclick = async () => {
  if (RC.busy) return;
  const f = await T.dialog.open({ multiple: false, title: 'Open a saved scan', filters: [{ name: 'Scan', extensions: ['scan'] }, { name: 'All files', extensions: ['*'] }] }).catch(() => null);
  if (!f) return;
  const s = rcSrc();
  let r;
  try { r = await call('recover_load_scan', { path: f, source: s && s.kind !== 'raid' ? s.source : null }); } catch (e) { return fail(e); }
  RC.id = r.id; RC.map = null; RC.range = null; RC.picks.clear(); RC.cur = null; RC.counts = null; RC.total = 0; RC.pages.clear(); RC.allN = [];
  rcRenderMap(); rcRenderLegend(); $('#rcOut').innerHTML = '';
  rcStatus(`Opened a saved scan: ${r.deleted} deleted file${r.deleted === 1 ? '' : 's'}${r.source ? '' : '. It has no source: the list can be looked at, nothing can be read'}`, null, '');
  await rcReload(); rcInspect(); rcCheckDest();
  if (r.source) call('recover_map_start', { id: RC.id, cells: 120 }).catch(() => { });
};

/* ---- opening and closing ---- */
$('#btnRecover').onclick = () => {
  rcBuildSources();
  if (!RC.sel && RC.srcs.length) RC.sel = RC.srcs[0].key;
  rcRenderSources(); rcSetMode(RC.mode); rcRenderTags(); rcRender(); rcInspect();
  if (RC.sel && !RC.vols[RC.sel] && rcSrc().kind !== 'raid') rcSelect(RC.sel);
  $('#ovRecover').classList.add('show');
};
$('#rcClose').onclick = () => $('#ovRecover').classList.remove('show');
$('#ovRecover').addEventListener('mousedown', e => { if (e.target === $('#ovRecover') && !RC.busy) $('#ovRecover').classList.remove('show'); });

/* ---- what the Rust side says ---- */
(async function rcEvents() {
  const forScan = fn => e => { if (RC.starting) RC.early.push([fn, e]); else fn(e); };
  const mine = e => e.payload && e.payload.id === RC.id;
  await T.event.listen('recover:progress', e => forScan(ev => { if (mine(ev)) rcStatus(ev.payload.stage, ev.payload.pct, ev.payload.pct + ' %'); })(e));
  await T.event.listen('recover:done', e => forScan(async ev => {
    if (!mine(ev)) return;
    rcBusy(false);
    const p = ev.payload;
    if (!p.ok) { rcStatus(p.cancelled ? (p.resumable ? 'Cancelled. Scanning again goes on from here.' : 'Cancelled.') : `Ready · ${RV.MODES[RC.mode].name}`, null, ''); if (!p.cancelled) $('#rcOut').innerHTML = `<div>${esc(p.error)}</div>`; return; }
    rcStatus(`Found ${p.deleted} deleted file${p.deleted === 1 ? '' : 's'}${p.damaged ? ` (${p.damaged} damaged records skipped)` : ''}`, null, 'done');
    await rcReload(); rcCheckDest();
    call('recover_map_start', { id: RC.id, cells: 120 }).catch(() => { });
  })(e));
  await T.event.listen('recover:volumes', e => {
    const key = RC.volReq[e.payload.id];
    if (!key) return;
    delete RC.volReq[e.payload.id];
    RC.vols[key] = e.payload.ok ? { list: e.payload.volumes, chosen: null } : { error: e.payload.error, list: [] };
    rcRenderSources();
  });
  const forImg = fn => e => { if (rcImg.starting) rcImg.early.push([fn, e]); else fn(e); };
  await T.event.listen('recover:image', e => forImg(ev => { if (ev.payload.id === rcImg.id) { $('#rcImgBar').style.width = ev.payload.pct + '%'; $('#rcImgInfo').textContent = `${ev.payload.stage} … ${ev.payload.pct} %`; } })(e));
  await T.event.listen('recover:imaged', e => forImg(ev => {
    if (ev.payload.id !== rcImg.id) return;
    rcImgBusy(false);
    const p = ev.payload;
    if (!p.ok) { $('#rcImgInfo').textContent = p.error; $('#rcImgBarBox').style.visibility = p.cancelled ? 'visible' : 'hidden'; return; }
    $('#rcImgBar').style.width = '100%';
    $('#rcImgInfo').textContent = p.badBytes ? `Copied ${fmt(p.written)}. ${fmt(p.badBytes)} could not be read and are zeros in the image (${p.bad.length} stretch${p.bad.length === 1 ? '' : 'es'}); the list is in ${p.log || 'the log, which could not be written'}.` : `Copied ${fmt(p.written)}. Every sector could be read.`;
    $('#rcImgOpen').style.display = '';
    rcImg.done = rcImg.out; rcImg.out = ''; $('#rcImgOut').textContent = 'no file chosen';
  })(e));
  await T.event.listen('recover:versions', e => {
    if (e.payload.id !== RC.verReq) return;
    $('#rcFindVer').disabled = false;
    if (!e.payload.ok) return toast(e.payload.error);
    if (!e.payload.versions.length) return toast(`${e.payload.kind} keeps no earlier states to look at; only APFS does`);
    $('#rcVersion').innerHTML = '<option value="">latest</option>' + e.payload.versions.map(v => `<option value="${v.xid}">${esc(RO.versionLabel(v))}</option>`).join('');
  });
  await T.event.listen('recover:raid', e => {
    if (e.payload.id !== RC.raidReq) return;
    $('#rcRaidDetect').disabled = false;
    if (!e.payload.ok) { $('#rcRaidInfo').textContent = e.payload.error; return; }
    const s = e.payload.settings;
    if (!s.length) { $('#rcRaidInfo').textContent = 'No setting gave a volume that could be read. Check the disks and how many there are.'; return; }
    const f = RO.raidFields(s[0]);
    for (const k of Object.keys(rcRaidField)) $(rcRaidField[k]).value = f[k];
    $('#rcRaidInfo').textContent = 'Likeliest, now filled in: ' + RO.raidLabel(s[0]) + (s.length > 1 ? '\nOthers: ' + s.slice(1, 3).map(RO.raidLabel).join('; ') : '');
  });
  await T.event.listen('recover:probe', e => {
    if (!mine(e) || e.payload.n !== RC.cur) return; // the answer for a file that is no longer the chosen one
    RC.probe = e.payload; rcInspect();
  });
  await T.event.listen('recover:map', e => {
    if (!mine(e)) return;
    if (!e.payload.ok) { $('#rcMap').classList.remove('on'); return; } // some volumes cannot say what is in use: the strip is then left out
    RC.map = e.payload; rcRenderMap();
  });
  await T.event.listen('recover:hex', e => {
    if (!mine(e) || !RC.hex || e.payload.n !== RC.hex.n) return;
    const p = e.payload;
    if (!p.ok) { $('#rcHexText').textContent = p.error; return; }
    $('#rcHexTitle').textContent = 'Bytes on the disk';
    $('#rcHexWhere').textContent = `Byte ${p.offset} of the file, at byte ${p.at} of the disk (sector ${Math.floor(p.at / 512)}).`;
    $('#rcHexText').textContent = p.text;
    $('#rcHexPrev').disabled = p.offset === 0; $('#rcHexNext').disabled = !p.more;
  });
  await T.event.listen('recover:sectors', e => {
    if (!mine(e) || !RC.wantSectors) return;
    RC.wantSectors = false;
    if (!e.payload.ok) return toast(e.payload.error);
    navigator.clipboard.writeText(e.payload.text).then(() => toast('Sector list copied'), () => toast(e.payload.text));
  });
  await T.event.listen('recover:copy', e => { if (mine(e)) rcStatus(`Copying ${e.payload.done} of ${e.payload.total}`, Math.round(100 * e.payload.done / Math.max(1, e.payload.total)), `${e.payload.done}/${e.payload.total}`); });
  await T.event.listen('recover:copied', e => {
    if (!mine(e)) return;
    RC.copying = false; rcBusy(false); rcStatus(`Ready · ${RV.MODES[RC.mode].name}`, null, '');
    const p = e.payload;
    if (!p.ok) { $('#rcOut').innerHTML = `<div>${esc(p.error)}</div>`; return; }
    const bad = (p.problems || []).map(x => `<div>${esc(x.path)} — ${esc(x.why)}</div>`).join('');
    $('#rcOut').innerHTML = `<div><b>${p.whole}</b> copied${p.damaged ? `, <b>${p.damaged}</b> copied but damaged or suspect inside` : ''}${p.failed ? `, <b>${p.failed}</b> failed` : ''}${p.cancelled ? '. Stopped early: the rest was not copied' : ''}.</div>${bad}`;
  });
})();
