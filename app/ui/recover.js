/* ---------- recover deleted files ----------
   The screen (sources | results | inspector). The Rust side reads the drive or image and sends recover:* events; what can be decided
   without the page is in recoveryview.js (RV) and recoveropts.js (RO), both tested with node. Loaded after app.js, so it can use its
   helpers: $, $$, call, esc, fmt, toast, fail, T, S. Nothing here writes to a source. */
/* Every sentence shown starts with a capital, whoever wrote it (the service, the library, the file system's own notes). */
const cap = s => { s = String(s == null ? '' : s); return s.charAt(0).toUpperCase() + s.slice(1); };
const rcToast = s => toast(cap(s));
const rcFail = e => { console.error(e); toast(cap(errText(e))); };
const RC = {
  id: null, busy: false, starting: false, early: [],
  srcs: [], disks: null, sel: null, vols: {}, volReq: {}, healthKey: {}, healthStarting: false, healthEarly: [], healthTimer: null, verReq: null, raidReq: null,
  mode: 0, types: '', dest: localStorage.getItem('rcDest') || '', destCheck: null,
  groupsOn: new Set(RV.GROUPS.map(g => g.word)), counts: null, total: 0,
  pages: new Map(), asked: new Set(), gen: 0, pageSize: 200, rowH: 30, allN: [],
  picks: new Set(), pickBytes: 0, cur: null, probe: null, hex: null, map: null, range: null, sort: null, copying: false, wantSectors: false,
};

/* ---- sources ---- */
const rcStore = (k, d) => { try { return JSON.parse(localStorage.getItem(k)) || d; } catch { return d; } };
/* Lettered drives that no listed disk claims (a network or substituted drive): still reachable, under "Other drives". */
function rcOtherDrives() {
  const claimed = new Set((RC.disks || []).flatMap(d => d.volumes.map(v => v.letter)));
  const out = [];
  for (const l of S.locs || []) {
    if (l.kind !== 'pc' || !/^pc:[A-Za-z]:$/.test(l.id) || claimed.has(l.id.slice(3).toUpperCase())) continue;
    out.push({ key: '\\\\.\\' + l.id.slice(3), kind: 'drive', label: RV.niceName(l.label || l.id.slice(3)), source: '\\\\.\\' + l.id.slice(3), sub: 'Drive' });
  }
  return out;
}
/* Every physical disk once, with or without a drive letter: a Mac disk, a damaged or unformatted one has none and is only found here. */
const rcDisks = () => (RC.disks || []).map(d => ({ key: d.source, kind: 'disk', label: RV.niceName(d.name || `Disk ${d.number}`), source: d.source, sub: RV.diskMeta(d), system: d.system, disk: d }));
function rcBuildSources() {
  const keep = RC.srcs.filter(s => s.kind === 'image' || s.kind === 'raid');
  const have = new Set(keep.map(s => s.key));
  const extra = [];
  for (const p of rcStore('rcImages', [])) if (!have.has(p)) extra.push({ key: p, kind: 'image', label: p.split(/[\\/]/).pop(), source: p, sub: 'Image' });
  for (const r of rcStore('rcRaids', [])) if (!have.has(r.key)) extra.push({ key: r.key, kind: 'raid', label: r.label, source: '', sub: 'RAID', raid: r.raid });
  RC.srcs = [...rcDisks(), ...keep, ...extra, ...rcOtherDrives()];
  if (RC.sel && !RC.srcs.some(s => s.key === RC.sel)) RC.sel = null;
}
const rcSrc = () => RC.srcs.find(s => s.key === RC.sel) || null;
async function rcLoadDisks() {
  const b = $('#rcRefresh');
  if (b) { b.classList.remove('spin'); void b.offsetWidth; b.classList.add('spin'); }
  try { RC.disks = await call('recover_disks'); } catch { RC.disks = RC.disks || []; }
  rcBuildSources(); rcRenderSources();
}
/* The name of a row: one line, cut in the middle when too long (the end of a model name is the part that tells disks apart). */
function rcNameSpan(name) {
  const s = RV.splitName(name);
  return `<span class="rcname" title="${esc(name)}"><span class="a">${esc(s.head)}</span><span class="b">${esc(s.tail)}</span></span>`;
}
const rcNameHtml = (name, extra) => `<div class="rc1">${rcNameSpan(name)}${extra || ''}</div>`;
const rcRefreshSvg = '<svg width="11" height="11" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M13.5 8a5.5 5.5 0 1 1-1.8-4.1"/><path d="M13.5 2.5v3h-3"/></svg>';
/* ---- the health check of a disk's volumes ---- */
const rcHealthOf = v => v && v.health;
/* The line of one volume: its result, what it is doing now, "Waiting", or "Not checked". */
function rcVolState(s, v, cand, shown) {
  const h = rcHealthOf(v), res = h && h.results[cand.offset];
  const line = hl => ({ bar: hl.kind === 'ok' ? '' : hl.kind, html: `<span class="rchs ${hl.kind}" title="${esc(hl.full)}">${esc(hl.text)}</span>` });
  if (res) return line(RV.healthLine({ ...cand, ...res, checked: true }));
  if (!cand.opened) return { bar: null, html: `<span class="rchs none">${esc(RV.healthLine(cand).text)}</span>` };
  if (h && h.running) {
    const cur = h.cur && h.places[h.cur.index] && h.places[h.cur.index].cand.offset === cand.offset ? h.cur : null;
    if (cur) return { bar: null, html: `<span class="rchs work state"><i class="rcspin"></i>${esc(RV.checkNow(cur, '').short)}</span>` };
    return { bar: null, html: '<span class="rchs none">Waiting</span>' };
  }
  return { bar: null, html: `<span class="rchs none">${esc(RV.healthLine(cand).text)}</span>` };
}
/* Under the disk: the button that starts the check, the progress while it runs, or how it ended. */
function rcHealthPanel(s, v, shown) {
  const h = rcHealthOf(v);
  if (!v.list.some(x => x.opened)) return '';
  if (h && h.running) {
    const count = h.places.length, cur = h.cur;
    const name = cur && h.places[cur.index] ? RV.volumeName(s.disk, h.places[cur.index].cand, shown).name : '';
    const now = RV.checkNow(cur, name), p = Math.round(100 * RV.checkShare(h.done, count, cur));
    return `<div class="rcjob"><div class="top"><span>Checking health · volume ${Math.min(h.done + 1, count)} of ${count} · <b>${p} %</b></span><button class="rclink" id="rcSkip">${h.stopping ? 'Stopping…' : 'Skip'}</button></div>
      <div class="rcbar ${now.pct == null ? 'ind' : ''}">${now.pct == null ? '<i></i>' : `<i style="width:${p}%"></i>`}</div>
      <div class="rcmeta">${esc(now.long)}</div><div class="rcmeta" style="font-size:11px">Reads up to 16 files per volume. Nothing is written to the disk. ${Math.round((Date.now() - h.t0) / 1000)} s</div></div>`;
  }
  if (h && h.finished) return `<div class="rcmeta" style="margin:6px 8px 2px">${h.stopped ? 'Check stopped.' : `Checked in ${h.secs} s.`} <button class="rclink" id="rcCheck">Check again</button></div>`;
  return '<div style="margin:6px 8px 2px"><button class="btn" id="rcCheck">Check health</button></div>';
}
async function rcCheckHealth(key) {
  const s = RC.srcs.find(x => x.key === key), v = RC.vols[key];
  if (!s || !v || !v.list || (v.health && v.health.running)) return;
  const places = v.list.map((cand, i) => ({ cand, i })).filter(x => x.cand.opened);
  if (!places.length) return;
  v.health = { running: true, places, cur: null, results: {}, done: 0, t0: Date.now(), id: null, stopping: false, finished: false, stopped: false, secs: 0 };
  RC.healthStarting = true; RC.healthEarly = [];
  rcRenderSources(); rcHealthTick();
  try {
    const id = await call('recover_health_start', { source: s.source, volumes: places.map(x => [x.cand.offset, x.cand.len]) });
    v.health.id = id; RC.healthKey[id] = key;
  } catch (e) { v.health = null; RC.healthStarting = false; rcRenderSources(); return rcFail(e); }
  RC.healthStarting = false;
  const early = RC.healthEarly; RC.healthEarly = [];
  for (const ev of early) rcHealthEvent(ev.name, ev.payload); // answers that came before the number of the check
}
function rcSkipHealth(key) {
  const h = rcHealthOf(RC.vols[key]);
  if (!h || !h.running || h.stopping || h.id == null) return;
  h.stopping = true; call('recover_cancel', { id: h.id }).catch(() => { });
  rcRenderSources();
}
function rcHealthEvent(name, p) {
  const key = RC.healthKey[p.id], v = key && RC.vols[key], h = rcHealthOf(v);
  if (!h) return;
  if (name === 'recover:health') {
    const place = h.places[p.index];
    if (!place) return;
    if (p.stage === 'done') { h.results[place.cand.offset] = p.result; h.done++; h.cur = null; }
    else h.cur = { index: p.index, stage: p.stage, n: p.n, total: p.total };
  } else {
    h.running = false; h.finished = true; h.stopped = !!p.cancelled; h.cur = null; h.secs = Math.round((Date.now() - h.t0) / 1000);
  }
  rcRenderSources(); rcHealthTick();
}
/* While a check runs the pane is redrawn every second, so the seconds it shows go on. */
function rcHealthTick() {
  const running = Object.values(RC.vols).some(v => v && v.health && v.health.running);
  if (running && !RC.healthTimer) RC.healthTimer = setInterval(rcRenderSources, 1000);
  else if (!running && RC.healthTimer) { clearInterval(RC.healthTimer); RC.healthTimer = null; }
}
function rcRenderSources() {
  const rows = (title, kind) => {
    const list = RC.srcs.filter(s => s.kind === kind);
    if (!list.length) return '';
    const head = kind === 'disk' ? `<div class="rcsh"><span>${title}</span><button class="rcrefresh" id="rcRefresh" title="Look for disks again">${rcRefreshSvg}Refresh</button></div>` : `<div class="rcsh"><span>${title}</span></div>`;
    return head + list.map(s => {
      const on = s.key === RC.sel;
      let h = `<div class="rcsrc ${on ? 'on' : ''}" data-k="${esc(s.key)}">${rcNameHtml(s.label, s.system ? '<span class="rcsys" title="Windows runs from this disk">System</span>' : '')}<div class="rcmeta">${esc(s.sub)}</div></div>`;
      if (on && s.kind !== 'raid') {
        const v = RC.vols[s.key];
        let top = '', inner;
        if (!v || v.loading) inner = '<div class="rcvol"><span class="rcmeta">Looking at the partitions…</span><div class="rcbar ind"><i></i></div></div>';
        else if (v.error) inner = `<div class="rcvol"><span class="rcmeta">${esc(cap(v.error))}</span></div>`;
        else {
          const vis = RV.visibleVolumes(v.list);
          top = rcHealthPanel(s, v, vis.length);
          inner = vis.map(({ cand, index }) => {
            const n = RV.volumeName(s.disk, cand, vis.length), st = rcVolState(s, v, cand, vis.length);
            return `<div class="rcvol ${v.chosen === index ? 'read' : ''}" data-v="${index}"><div class="rc1"><i class="rcrd"></i>${rcNameSpan(n.name)}</div><div class="rcmeta">${esc(n.meta)}</div>${st.bar == null ? '' : `<div class="rcbar ${st.bar}"><i style="width:100%"></i></div>`}${st.html}</div>`;
          }).join('');
        }
        h += top + `<div class="rcvols">${inner}</div>`;
      }
      return h;
    }).join('');
  };
  const body = rows('Disks', 'disk') + rows('Images', 'image') + rows('RAID sets', 'raid') + rows('Other drives', 'drive');
  $('#rcSrcList').innerHTML = RC.disks == null ? '<div class="rcempty">Looking for disks…</div>' : body || '<div class="rcempty">No disks found. Add an image.</div>';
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
  if (e.target.closest('#rcRefresh')) rcLoadDisks();
  else if (e.target.closest('#rcCheck')) rcCheckHealth(RC.sel);
  else if (e.target.closest('#rcSkip')) rcSkipHealth(RC.sel);
  else if (v && RC.vols[RC.sel]) { const i = +v.dataset.v; if (RC.vols[RC.sel].list[i] && RC.vols[RC.sel].list[i].opened) { RC.vols[RC.sel].chosen = i; rcRenderSources(); } }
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
  $('#rcStat').textContent = cap(text);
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
  catch (e) { if (gen === RC.gen) rcFail(e); return null; }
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
    ${d.text ? `<div class="${d.state === 'ok' ? 'ok' : d.state === 'refused' || d.state === 'full' ? 'no' : 'rcnote'}" style="margin-top:6px;font-size:12.5px">${esc(d.text)}</div>` : ''}
    ${d.state === 'ok' || d.state === 'full' ? `<div class="rcbar ${d.state === 'full' ? 'bad' : ''}" style="margin-top:8px"><i style="width:${d.bar}%"></i></div><div class="rcnote" style="margin-top:4px;font-size:11.5px">${esc(d.room)}</div>` : ''}</div>`;
}
function rcInspect() {
  const box = $('#rcInsp');
  const f = RC.cur == null ? null : [...RC.pages.values()].flat().find(x => x && x.n === RC.cur);
  if (!f) {
    box.innerHTML = `<div class="rcempty flex1">Select a file first</div>${rcDestBlock()}`;
    return;
  }
  const g = RV.groupOf(f.group), dir = f.path.length > f.name.length ? f.path.slice(0, f.path.length - f.name.length - 1) : '';
  const gone = f.group === 'nameonly';
  const pr = RV.probeRows(RC.probe && RC.probe.n === f.n ? RC.probe : null);
  box.innerHTML = `<div><div class="nm">${esc(f.name)}</div><span class="rcg c-${g.color}">${esc(g.label)}</span></div>
    <div class="rcprev">${pr.preview ? '<canvas id="rcPrev"></canvas>' : `<span>${esc((f.name.split('.').pop() || 'file').slice(0, 5).toUpperCase())}</span>`}</div>
    <div class="kv"><span>Size</span><span>${fmt(f.size)}</span><span>Modified</span><span>${f.mtime ? new Date(f.mtime * 1000).toLocaleString() : '—'}</span><span>Folder</span><span>${esc(dir || '—')}</span><span>On disk</span><span>${esc(pr.place)}</span><span>Check</span><span>${esc(pr.verdict)}</span></div>
    <div style="display:flex;gap:7px;flex-wrap:wrap"><button class="btn" id="rcSectors" ${gone ? 'disabled' : ''}>Copy sector list</button><button class="btn" id="rcHex" ${gone ? 'disabled' : ''}>Hex</button></div>
    <div class="nt">${esc(cap(f.note || g.tip))}</div>
    <div class="flex1"></div>${rcDestBlock()}
    <button class="btn primary" id="rcOne" ${gone ? 'disabled' : ''}>Recover this file…</button>`;
  rcDrawPreview(RC.probe && RC.probe.n === f.n ? RC.probe : null);
}
$('#rcInsp').addEventListener('click', async e => {
  if (e.target.closest('#rcChange')) { await rcChooseDest(); }
  else if (e.target.closest('#rcHex') && RC.cur != null) rcHexShow(RC.cur, 0);
  else if (e.target.closest('#rcSectors') && RC.cur != null) {
    RC.wantSectors = true;
    try { await call('recover_sectors_start', { id: RC.id, picks: [RC.cur], unit: 'sectors', sectorSize: 512, csv: false }); } catch (err) { RC.wantSectors = false; rcFail(err); }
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
  if (!s) return rcToast('Choose a drive or an image on the left first');
  const built = RO.buildOptions(rcForm());
  if (built.error) return rcToast(built.error);
  RC.map = null; RC.range = null; rcRenderMap(); rcRenderLegend();
  RC.starting = true; RC.early = []; RC.picks.clear(); RC.cur = null; RC.counts = null; RC.total = 0; RC.pages.clear(); RC.allN = [];
  $('#rcOut').innerHTML = ''; rcRenderTags(); rcRender(); rcInspect(); rcBusy(true); rcStatus('Starting…', 0, '');
  try { RC.id = await call('recover_scan_start_with', { source: s.source, partition: null, deep: $('#rcDeep').checked, carve: $('#rcCarve').checked, options: built.options }); }
  catch (e) { RC.starting = false; rcBusy(false); rcStatus(`Ready · ${RV.MODES[RC.mode].name}`, null, ''); return rcFail(e); }
  RC.starting = false;
  const early = RC.early; RC.early = [];
  for (const [fn, ev] of early) fn(ev); // events that came before the answer with the number of the scan
};

/* ---- copy ---- */
async function rcRecover(picks) {
  if (RC.busy) return;
  if (!picks.length) return rcToast('Select something first');
  if (!RC.dest && !(await rcChooseDest())) return;
  await rcCheckDest();
  if (!RC.destCheck || !RC.destCheck.ok) return rcToast((RC.destCheck && RC.destCheck.why) || 'Choose another folder');
  RC.copying = true; rcBusy(true); $('#rcOut').innerHTML = ''; rcStatus('Copying…', 0, '');
  try { await call('recover_copy_start', { id: RC.id, picks, dest: RC.dest, partition: null }); }
  catch (e) { RC.copying = false; rcBusy(false); rcStatus(`Ready · ${RV.MODES[RC.mode].name}`, null, ''); rcFail(e); }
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
  if (d.error) return rcToast(d.error);
  $('#rcRaidInfo').textContent = 'Trying the likely settings. This reads the disks many times and takes a while…'; $('#rcRaidDetect').disabled = true;
  try { RC.raidReq = await call('recover_raid_detect_start', { disks: d.disks }); }
  catch (e) { $('#rcRaidDetect').disabled = false; $('#rcRaidInfo').textContent = ''; rcFail(e); }
};
$('#rcRaidUse').onclick = () => {
  const form = { disksText: $('#rcRaidDisks').value, layout: $('#rcRaidLayout').value, stripe: $('#rcRaidStripe').value, orderText: $('#rcRaidOrder').value, dataOffset: $('#rcRaidOffset').value, delay: $('#rcRaidDelay').value };
  const b = RO.buildOptions({ raid: { on: true, ...form } });
  if (b.error) return rcToast(b.error);
  const key = 'raid:' + Date.now(), label = `RAID set (${b.options.raid.disks.length} disks)`;
  const list = rcStore('rcRaids', []); list.unshift({ key, label, raid: form }); localStorage.setItem('rcRaids', JSON.stringify(list.slice(0, 6)));
  $('#ovRaid').classList.remove('show'); rcBuildSources(); rcSelect(key);
};

/* ---- own file types, earlier states ---- */
$('#rcTypesBtn').onclick = () => { rcClosePops(); $('#rcTypes').value = RC.types; $('#ovTypes').classList.add('show'); };
$('#rcTypesDone').onclick = () => { RC.types = $('#rcTypes').value; $('#ovTypes').classList.remove('show'); };
$('#rcMakeType').onclick = async () => {
  const ext = $('#rcTypeExt').value.trim();
  if (!ext) return rcToast('Say the extension of the sample files first');
  const dir = await T.dialog.open({ directory: true, title: 'A folder with sample files of one type (two or more)' }).catch(() => null);
  if (!dir) return;
  try { const r = await call('recover_make_type', { ext, dir }); const t = $('#rcTypes'); t.value = (t.value.trim() ? t.value.trim() + '\n' : '') + r.line; $('#rcTypeInfo').textContent = `Made from ${r.samples} samples.`; }
  catch (e) { $('#rcTypeInfo').textContent = (e && e.message) || String(e); }
};
$('#rcTestType').onclick = async () => {
  if (!$('#rcTypes').value.trim()) return rcToast('Write or make a file type first');
  const file = await T.dialog.open({ multiple: false, title: 'A file of the type' }).catch(() => null);
  if (!file) return;
  try { $('#rcTypeInfo').textContent = RO.typeTestText(await call('recover_test_type', { types: $('#rcTypes').value, file })); }
  catch (e) { $('#rcTypeInfo').textContent = (e && e.message) || String(e); }
};
$('#rcFindVer').onclick = async () => {
  const s = rcSrc();
  if (!s) return rcToast('Choose a drive or an image first');
  const b = RO.buildOptions({ ...rcForm(), version: '' });
  if (b.error) return rcToast(b.error);
  $('#rcFindVer').disabled = true;
  try { RC.verReq = await call('recover_versions_start', { source: s.source, partition: null, options: b.options }); } catch (e) { $('#rcFindVer').disabled = false; rcFail(e); }
};

/* ---- imaging a failing disk ---- */
const rcImg = { id: null, out: '', busy: false, starting: false, early: [] };
$('#rcImage').onclick = () => {
  const s = rcSrc();
  if (!s || s.kind === 'raid') return rcToast('Choose a drive or an image on the left first (a RAID set cannot be imaged here)');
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
  if (!rcImg.out) return rcToast('Choose where to save the image first');
  rcImg.starting = true; rcImg.early = []; rcImgBusy(true);
  $('#rcImgInfo').textContent = 'Starting…'; $('#rcImgBarBox').style.visibility = 'visible'; $('#rcImgBar').style.width = '0'; $('#rcImgOpen').style.display = 'none';
  try { rcImg.id = await call('recover_image_start', { source: s.source, partition: null, out: rcImg.out, passes: +$('#rcImgPasses').value, reverse: $('#rcImgReverse').checked }); }
  catch (e) { rcImg.starting = false; rcImgBusy(false); $('#rcImgInfo').textContent = ''; $('#rcImgBarBox').style.visibility = 'hidden'; return rcFail(e); }
  rcImg.starting = false;
  const early = rcImg.early; rcImg.early = [];
  for (const [fn, ev] of early) fn(ev);
};
$('#rcImgStop').onclick = () => { if (rcImg.id != null) { call('recover_cancel', { id: rcImg.id }).catch(() => { }); $('#rcImgInfo').textContent = 'Stopping…'; } };
$('#rcImgClose').onclick = () => $('#ovImage').classList.remove('show');
$('#rcImgOpen').onclick = () => { $('#ovImage').classList.remove('show'); if (rcImg.done) rcAddImagePath(rcImg.done); };

/* ---- saved scans ---- */
$('#rcSaveScan').onclick = async () => {
  if (RC.id == null || RC.starting || RC.busy) return rcToast('Scan something first');
  const f = await T.dialog.save({ title: 'Save this scan', defaultPath: 'found.scan', filters: [{ name: 'Scan', extensions: ['scan'] }] }).catch(() => null);
  if (!f) return;
  try { await call('recover_save_scan', { id: RC.id, path: f }); rcToast('Scan saved'); } catch (e) { rcFail(e); }
};
$('#rcOpenScan').onclick = async () => {
  if (RC.busy) return;
  const f = await T.dialog.open({ multiple: false, title: 'Open a saved scan', filters: [{ name: 'Scan', extensions: ['scan'] }, { name: 'All files', extensions: ['*'] }] }).catch(() => null);
  if (!f) return;
  const s = rcSrc();
  let r;
  try { r = await call('recover_load_scan', { path: f, source: s && s.kind !== 'raid' ? s.source : null }); } catch (e) { return rcFail(e); }
  RC.id = r.id; RC.map = null; RC.range = null; RC.picks.clear(); RC.cur = null; RC.counts = null; RC.total = 0; RC.pages.clear(); RC.allN = [];
  rcRenderMap(); rcRenderLegend(); $('#rcOut').innerHTML = '';
  rcStatus(`Opened a saved scan: ${r.deleted} deleted file${r.deleted === 1 ? '' : 's'}${r.source ? '' : '. It has no source: the list can be looked at, nothing can be read'}`, null, '');
  await rcReload(); rcInspect(); rcCheckDest();
  if (r.source) call('recover_map_start', { id: RC.id, cells: 120 }).catch(() => { });
};

/* ---- opening and closing ---- */
$('#btnRecover').onclick = () => {
  rcBuildSources();
  rcLoadDisks(); // asked for each time the screen opens, and by Refresh: a disk may have been plugged in
  rcRenderSources(); rcSetMode(RC.mode); rcRenderTags(); rcRender(); rcInspect(); // nothing is read until a source is picked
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
    if (!p.ok) { rcStatus(p.cancelled ? (p.resumable ? 'Cancelled. Scanning again goes on from here.' : 'Cancelled.') : `Ready · ${RV.MODES[RC.mode].name}`, null, ''); if (!p.cancelled) $('#rcOut').innerHTML = `<div>${esc(cap(p.error))}</div>`; return; }
    rcStatus(`Found ${p.deleted} deleted file${p.deleted === 1 ? '' : 's'}${p.damaged ? ` (${p.damaged} damaged records skipped)` : ''}`, null, 'done');
    await rcReload(); rcCheckDest();
    call('recover_map_start', { id: RC.id, cells: 120 }).catch(() => { });
  })(e));
  await T.event.listen('recover:volumes', e => {
    const key = RC.volReq[e.payload.id];
    if (!key) return;
    delete RC.volReq[e.payload.id];
    if (!e.payload.ok) { RC.vols[key] = { error: e.payload.error, list: [] }; rcRenderSources(); return; }
    const list = e.payload.volumes;
    let best = -1; // what is read unless another is picked: the largest that opens
    list.forEach((x, i) => { if (x.opened && (best < 0 || x.len > list[best].len)) best = i; });
    RC.vols[key] = { list, chosen: best >= 0 ? best : null };
    rcRenderSources();
  });
  const forHealth = name => e => { if (RC.healthStarting) RC.healthEarly.push({ name, payload: e.payload }); else rcHealthEvent(name, e.payload); };
  await T.event.listen('recover:health', forHealth('recover:health'));
  await T.event.listen('recover:healthdone', forHealth('recover:healthdone'));
  const forImg = fn => e => { if (rcImg.starting) rcImg.early.push([fn, e]); else fn(e); };
  await T.event.listen('recover:image', e => forImg(ev => { if (ev.payload.id === rcImg.id) { $('#rcImgBar').style.width = ev.payload.pct + '%'; $('#rcImgInfo').textContent = `${ev.payload.stage} … ${ev.payload.pct} %`; } })(e));
  await T.event.listen('recover:imaged', e => forImg(ev => {
    if (ev.payload.id !== rcImg.id) return;
    rcImgBusy(false);
    const p = ev.payload;
    if (!p.ok) { $('#rcImgInfo').textContent = cap(p.error); $('#rcImgBarBox').style.visibility = p.cancelled ? 'visible' : 'hidden'; return; }
    $('#rcImgBar').style.width = '100%';
    $('#rcImgInfo').textContent = p.badBytes ? `Copied ${fmt(p.written)}. ${fmt(p.badBytes)} could not be read and are zeros in the image (${p.bad.length} stretch${p.bad.length === 1 ? '' : 'es'}); the list is in ${p.log || 'the log, which could not be written'}.` : `Copied ${fmt(p.written)}. Every sector could be read.`;
    $('#rcImgOpen').style.display = '';
    rcImg.done = rcImg.out; rcImg.out = ''; $('#rcImgOut').textContent = 'No file chosen';
  })(e));
  await T.event.listen('recover:versions', e => {
    if (e.payload.id !== RC.verReq) return;
    $('#rcFindVer').disabled = false;
    if (!e.payload.ok) return rcToast(e.payload.error);
    if (!e.payload.versions.length) return rcToast(`${e.payload.kind} keeps no earlier states to look at; only APFS does`);
    $('#rcVersion').innerHTML = '<option value="">latest</option>' + e.payload.versions.map(v => `<option value="${v.xid}">${esc(RO.versionLabel(v))}</option>`).join('');
  });
  await T.event.listen('recover:raid', e => {
    if (e.payload.id !== RC.raidReq) return;
    $('#rcRaidDetect').disabled = false;
    if (!e.payload.ok) { $('#rcRaidInfo').textContent = cap(e.payload.error); return; }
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
    if (!p.ok) { $('#rcHexText').textContent = cap(p.error); return; }
    $('#rcHexTitle').textContent = 'Bytes on the disk';
    $('#rcHexWhere').textContent = `Byte ${p.offset} of the file, at byte ${p.at} of the disk (sector ${Math.floor(p.at / 512)}).`;
    $('#rcHexText').textContent = p.text;
    $('#rcHexPrev').disabled = p.offset === 0; $('#rcHexNext').disabled = !p.more;
  });
  await T.event.listen('recover:sectors', e => {
    if (!mine(e) || !RC.wantSectors) return;
    RC.wantSectors = false;
    if (!e.payload.ok) return rcToast(e.payload.error);
    navigator.clipboard.writeText(e.payload.text).then(() => rcToast('Sector list copied'), () => rcToast(e.payload.text));
  });
  await T.event.listen('recover:copy', e => { if (mine(e)) rcStatus(`Copying ${e.payload.done} of ${e.payload.total}`, Math.round(100 * e.payload.done / Math.max(1, e.payload.total)), `${e.payload.done}/${e.payload.total}`); });
  await T.event.listen('recover:copied', e => {
    if (!mine(e)) return;
    RC.copying = false; rcBusy(false); rcStatus(`Ready · ${RV.MODES[RC.mode].name}`, null, '');
    const p = e.payload;
    if (!p.ok) { $('#rcOut').innerHTML = `<div>${esc(cap(p.error))}</div>`; return; }
    const bad = (p.problems || []).map(x => `<div>${esc(x.path)} — ${esc(x.why)}</div>`).join('');
    $('#rcOut').innerHTML = `<div><b>${p.whole}</b> copied${p.damaged ? `, <b>${p.damaged}</b> copied but damaged or suspect inside` : ''}${p.failed ? `, <b>${p.failed}</b> failed` : ''}${p.cancelled ? '. Stopped early: the rest was not copied' : ''}.</div>${bad}`;
  });
})();
