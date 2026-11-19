/* Quick Look: a viewer over the file area for a file in any location (images, text, PDF, audio, video). The content fills the
   area, with round arrows at the sides, a strip of the neighbouring files along the bottom, and a details panel that slides in
   from the right (the (i) button or the I key). A cloud file is read from the account and saved nowhere (Download is offered);
   a file anywhere else (this PC, a Mac disk, a disk image, a vault...) offers "Open in app", and the arrows and the strip go
   through files of the same kind. */
(() => {
  const LIMIT = 32 << 20, TEXT_LIMIT = 2 << 20, BIG = 256 << 20; // BIG: audio and video on a local disk (this PC, a Mac disk, a vault)
  const IMG = 'jpg jpeg png gif webp bmp svg ico avif'.split(' ');
  const TXT = 'txt md log json csv tsv xml yml yaml toml ini cfg conf rs js mjs ts tsx jsx py c h cpp hpp cs java go rb php sh bat ps1 html htm css scss sql lua kt swift gitignore env'.split(' ');
  const AUD = { mp3: 'audio/mpeg', wav: 'audio/wav', ogg: 'audio/ogg', m4a: 'audio/mp4', flac: 'audio/flac', opus: 'audio/ogg' };
  const VID = { mp4: 'video/mp4', webm: 'video/webm', m4v: 'video/mp4', mov: 'video/mp4' };
  const MIME = { jpg: 'image/jpeg', jpeg: 'image/jpeg', png: 'image/png', gif: 'image/gif', webp: 'image/webp', bmp: 'image/bmp', svg: 'image/svg+xml', ico: 'image/x-icon', avif: 'image/avif', pdf: 'application/pdf' };
  const I = {
    dl: '<path d="M12 4v11m0 0-4-4m4 4 4-4M5 20h14"/>', x: '<path d="M6 6l12 12M18 6 6 18"/>', l: '<path d="m14 6-6 6 6 6"/>', r: '<path d="m10 6 6 6-6 6"/>', ch: '<path d="m6 9 6 6 6-6"/>',
    ext: '<path d="M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/>', save: '<path d="M5 4h11l3 3v13H5zM8 4v5h7V4M8 20v-6h8v6"/>',
    lock: '<rect x="5" y="11" width="14" height="9" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>', info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 8h.01"/>',
    fit: '<path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"/>', folder: '<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>',
    copy: '<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>', note: '<path d="M9 18V6l10-2v12"/><circle cx="6.5" cy="18" r="2.5"/><circle cx="16.5" cy="16" r="2.5"/>'
  };
  const ic = (n, c = '') => `<svg viewBox="0 0 24 24" class="qi ${c}">${I[n]}</svg>`;
  const typeOf = name => { const e = extOf(name); return IMG.includes(e) ? 'img' : e === 'pdf' ? 'pdf' : TXT.includes(e) ? 'txt' : AUD[e] ? 'aud' : VID[e] ? 'vid' : 'none'; };
  const fam = t => t === 'aud' || t === 'vid' ? 'av' : t; // what the arrows go through: pictures, text, PDFs, or sound and video
  const kind = (name, size, big) => {
    const t = typeOf(name); if (t === 'none') return 'none';
    const cap = t === 'txt' ? TEXT_LIMIT : big && (t === 'aud' || t === 'vid') ? BIG : LIMIT;
    return size > cap ? 'big' : t;
  };
  let Q = null; // { entries, i, loc, path, url, tok, local, big, info, zoom, tx, ty, k }
  const fsGet = () => { try { return Math.max(9, Math.min(32, +localStorage.getItem('block.qlook.fs') || 12.5)); } catch (e) { return 12.5; } };
  const fsSet = v => { try { localStorage.setItem('block.qlook.fs', String(v)); } catch (e) { } };
  const root = () => $('#qlook');
  const dirFiles = () => S.entries.filter(e => !e.is_dir);
  const infoWanted = () => { try { return localStorage.getItem('block.qlook.info') === '1'; } catch (e) { return false; } };
  const rememberInfo = on => { try { localStorage.setItem('block.qlook.info', on ? '1' : '0'); } catch (e) { } };

  function close() {
    if (!Q) return;
    if (Q.url) URL.revokeObjectURL(Q.url);
    Q = null; root().classList.remove('on'); root().innerHTML = '';
  }

  /* ---------- the details panel ---------- */
  const folderText = () => isPc(Q.loc) ? currentPath() : [loc(Q.loc)?.label || '', ...Q.path].filter(Boolean).join(' › ');
  function rowsOf(f, k) {
    const r = [['Type', kindOf(f)], ['Size', fmt(f.size)]];
    if (k === 'img') r.push(['Dimensions', '…', 'dim']);
    if (k === 'vid') r.push(['Duration', '…', 'dur'], ['Resolution', '…', 'dim']);
    if (k === 'aud') r.push(['Duration', '…', 'dur']);
    if (k === 'txt') r.push(['Lines', '…', 'lines'], ['Encoding', 'UTF-8']);
    r.push(['Modified', fmtDate(f.mtime) || '—'], ['Folder', folderText()]);
    return r;
  }
  const setRow = (key, text) => { const el = root().querySelector(`[data-k="${key}"]`); if (el) el.textContent = text; };
  const dur = s => isFinite(s) ? `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, '0')}` : '—';
  function panelHtml(f, k) {
    const dl = rowsOf(f, k).map(([a, b, key]) => `<dt>${a}</dt><dd${key ? ` data-k="${key}"` : ''}>${esc(b)}</dd>`).join('');
    const acts = Q.local
      ? `<button class="btn primary" data-a="open">${ic('ext')}Open in app</button>${isPc(Q.loc) ? `<button class="btn" data-a="show">${ic('folder')}Show in Explorer</button>` : ''}`
      : `<button class="btn primary" data-a="dl">${ic('dl')}Download</button><button class="btn" data-a="as">${ic('save')}Save as…</button><button class="btn" data-a="open">${ic('ext')}Open in default app</button>`;
    return `<div class="qpanel"><div class="qph"><b>Details</b><button class="qib" data-a="info" title="Hide (I)">${ic('x')}</button></div><div class="qpn">${esc(f.name)}</div><dl>${dl}</dl>
      <div class="qacts">${acts}<button class="btn" data-a="copy">${ic('copy')}Copy path</button></div></div>`;
  }

  /* ---------- the strip of neighbours along the bottom ---------- */
  function stripHtml() {
    const n = Q.entries.length, from = Math.max(0, Math.min(Q.i - 4, n - 9)), to = Math.min(n, from + 9);
    let h = '';
    for (let k = from; k < to; k++) {
      const e = Q.entries[k], on = k === Q.i ? ' on' : '', kd = thumbKind(e), key = thumbKey(Q.loc, pstr(Q.path), e), u = thumbUrl.get(key);
      if (u) h += `<button class="qt${on}" data-i="${k}" title="${esc(e.name)}">${picImg(u)}</button>`;
      else if (kd === 'img' || kd === 'shell') h += `<button class="qt${on} pend" data-i="${k}" title="${esc(e.name)}" data-key="${esc(key)}" data-kind="${kd}">${fileIc()}</button>`;
      else h += `<button class="qt chip${on}" data-i="${k}" title="${esc(e.name)}">${esc(e.name)}</button>`;
    }
    return h;
  }
  function fillStrip() {
    const box = $('#qstrip'); if (!box) return;
    box.innerHTML = stripHtml();
    $$('#qstrip .pend').forEach(b => { // thumbnails not made yet: ask for them (they are saved, so the list shows them too)
      const e = Q.entries[+b.dataset.i];
      makeThumb({ key: b.dataset.key, loc: Q.loc, path: pstr([...Q.path, e.name]), kind: b.dataset.kind, el: b });
    });
  }

  /* ---------- zoom and pan of a picture ---------- */
  function applyZoom() {
    const img = $('#qbody > img'); if (!img) return;
    img.style.transform = `translate(${Q.tx}px,${Q.ty}px) scale(${Q.zoom})`;
    $('#qbody').classList.toggle('zoomed', Q.zoom > 1);
    $('#qzoom')?.classList.toggle('on', Q.zoom > 1);
  }
  function toggleZoom() { Q.zoom = Q.zoom > 1 ? 1 : 2; Q.tx = Q.ty = 0; applyZoom(); }
  /* Ctrl + wheel, Ctrl + plus / minus (and Ctrl + 0 for back to normal): a picture grows or shrinks around the pointer, text
     changes its font size. Other kinds keep what they have (a PDF has its own zoom inside). */
  function zoomBy(factor, ev) {
    if (Q.k === 'img') {
      const old = Q.zoom, z = Math.max(0.2, Math.min(8, old * factor));
      if (ev && ev.clientX != null) { // keep the point under the pointer where it is
        const r = $('#qbody').getBoundingClientRect(), px = ev.clientX - (r.left + r.width / 2), py = ev.clientY - (r.top + r.height / 2);
        Q.tx = px - (px - Q.tx) * (z / old); Q.ty = py - (py - Q.ty) * (z / old);
      }
      Q.zoom = z; if (z <= 1) Q.tx = Q.ty = 0;
      applyZoom(); zoomBadge(`${Math.round(z * 100)}%`);
    } else if (Q.k === 'txt') {
      const v = Math.max(9, Math.min(32, Math.round(fsGet() * factor * 2) / 2)); fsSet(v);
      const t = $('#qbody .qtxt'); if (t) t.style.fontSize = v + 'px';
      zoomBadge(`${v} px`);
    }
  }
  function zoomReset() {
    if (Q.k === 'img') { Q.zoom = 1; Q.tx = Q.ty = 0; applyZoom(); zoomBadge('Fit'); }
    else if (Q.k === 'txt') { fsSet(12.5); const t = $('#qbody .qtxt'); if (t) t.style.fontSize = '12.5px'; zoomBadge('12.5 px'); }
  }
  let badgeT = 0;
  function zoomBadge(text) {
    let b = $('#qzb'); if (!b) { b = document.createElement('div'); b.id = 'qzb'; b.className = 'qzb'; $('#qbody').appendChild(b); }
    b.textContent = text; b.classList.add('on'); clearTimeout(badgeT); badgeT = setTimeout(() => b.classList.remove('on'), 900);
  }

  async function show(i) {
    if (!Q) return;
    if (Q.url) { URL.revokeObjectURL(Q.url); Q.url = null; }
    Q.i = (i + Q.entries.length) % Q.entries.length; Q.zoom = 1; Q.tx = Q.ty = 0;
    const f = Q.entries[Q.i], k = kind(f.name, f.size, Q.big), tok = Q.tok = (Q.tok || 0) + 1; Q.k = k;
    S.sel = new Set([f.name]); renderList();
    const meta = [`${Q.i + 1} of ${Q.entries.length}`, fmt(f.size), fmtDate(f.mtime)].filter(Boolean).join(' · ');
    const zoomBtn = k === 'img' ? `<button class="qib" id="qzoom" data-a="zoom" title="Zoom in (double-click the picture)">${ic('fit')}</button>` : '';
    root().style.top = ($('.titlebar')?.offsetHeight || 0) + 'px'; // the window buttons stay usable
    root().innerHTML = `<div class="ql ${Q.info ? 'withpanel' : ''}" id="ql"><div class="qmain"><div class="qh"><div class="qn"><b>${esc(f.name)}</b><span>${esc(meta)}</span></div><span class="sp"></span>${zoomBtn}<button class="qib ${Q.info ? 'on' : ''}" id="qinfo" data-a="info" title="Details (I)">${ic('info')}</button>${Q.local ? openButton() : dlButton()}<button class="qib" data-a="close" title="Close (Esc)">${ic('x')}</button></div>
      <div class="qwrap"><button class="qnav l" data-a="prev" title="Previous (←)">${ic('l', 'lg')}</button><button class="qnav r" data-a="next" title="Next (→)">${ic('r', 'lg')}</button><div class="qbody" id="qbody"><div class="qmsg">Loading…</div></div></div>
      <div class="qstrip" id="qstrip"></div></div><div class="qside" id="qside">${Q.info ? panelHtml(f, k) : ''}</div></div>`;
    root().classList.add('on');
    if (!Q.local) wireMenu(f);
    fillStrip();
    const body = $('#qbody');
    if (k === 'none' || k === 'big') { body.innerHTML = noPreview(f, k); return; }
    try {
      const raw = new Uint8Array(await call('read_bytes', { location: Q.loc, path: pstr([...Q.path, f.name]), max: Q.big ? BIG : undefined }));
      if (!Q || Q.tok !== tok) return; // moved on to another file while this one was loading
      const e = extOf(f.name);
      if (k === 'txt') {
        const text = new TextDecoder().decode(raw), n = text.split('\n').length;
        body.innerHTML = `<div class="qtxt" style="font-size:${fsGet()}px"><pre class="gut">${Array.from({ length: n }, (_, q) => q + 1).join('\n')}</pre><pre class="code"></pre></div>`;
        body.querySelector('.code').textContent = text; setRow('lines', n.toLocaleString()); return;
      }
      Q.url = URL.createObjectURL(new Blob([raw], { type: MIME[e] || AUD[e] || VID[e] || 'application/octet-stream' }));
      body.innerHTML = k === 'img' ? `<img src="${Q.url}" alt="" draggable="false">` : k === 'pdf' ? `<iframe src="${Q.url}" title="PDF preview"></iframe>` : k === 'aud' ? `<div class="qaud"><div class="cov">${ic('note', 'lg')}</div><b>${esc(f.name.replace(/\.[^.]+$/, ''))}</b><audio controls autoplay src="${Q.url}"></audio></div>` : `<video controls autoplay src="${Q.url}"></video>`;
      const m = body.querySelector('img,video,audio');
      if (m) {
        m.onerror = () => { body.innerHTML = noPreview(f, 'bad'); };
        m.onload = () => setRow('dim', `${m.naturalWidth} × ${m.naturalHeight}`);
        m.onloadedmetadata = () => { setRow('dur', dur(m.duration)); if (m.videoWidth) setRow('dim', `${m.videoWidth} × ${m.videoHeight}`); };
      }
    } catch (err) {
      if (!Q || Q.tok !== tok) return;
      body.innerHTML = noPreview(f, 'bad', errText(err));
    }
  }
  function noPreview(f, why, msg) {
    const t = why === 'big' ? `Too large to preview (${fmt(f.size)})` : why === 'bad' ? (msg || 'This file could not be previewed') : `No preview for .${esc(extOf(f.name) || 'this type')}`;
    return `<div class="qmsg none"><div class="qbig"><svg viewBox="0 0 24 24" class="qi">${I.lock}</svg></div><div><b>${esc(t)}</b></div><button class="btn primary" data-a="${Q && Q.local ? 'open' : 'dl'}">${Q && Q.local ? ic('ext') + 'Open in app' : ic('dl') + 'Download'}</button></div>`;
  }
  const openButton = () => `<button class="btn primary" id="qopen" data-a="open" title="Open in the default app">${ic('ext')}Open in app</button>`;
  function dlButton() {
    return `<span class="qsplit"><button class="btn primary" id="qdl">${ic('dl')}Download</button><button class="btn primary icon" id="qmore" aria-label="More">${ic('ch')}</button>
      <div class="qmenu" id="qmenu"><button data-a="dl">${ic('dl')}Download<small>Downloads folder</small></button><button data-a="as">${ic('save')}Save as…</button><hr><button data-a="open">${ic('ext')}Open in default app<small>temp copy</small></button></div></span>`;
  }
  function wireMenu(f) {
    $('#qdl').onclick = () => download(f);
    $('#qmore').onclick = e => { e.stopPropagation(); $('#qmenu').classList.toggle('open'); };
  }
  /* Download goes through the normal transfer, so it shows in Transfers with progress and Cancel. */
  function toPc(dir) { // 'D:\x\y' -> { loc: 'pc:D:', path: ['x','y'] }
    const m = /^([A-Za-z]:)[\\/]?(.*)$/.exec(dir); if (!m) return null;
    return { loc: 'pc:' + m[1].toUpperCase(), path: m[2].split(/[\\/]/).filter(Boolean) };
  }
  async function download(f) {
    const q = (S.quick || []).find(x => x.label === 'Downloads');
    if (!q) return saveAs(f);
    send(f, q.location, q.path);
  }
  async function saveAs(f) {
    let d; try { d = await T.dialog.open({ directory: true, title: `Save ${f.name} to…` }); } catch (e) { return fail(e); }
    if (!d) return;
    const p = toPc(String(d)); if (!p) { toast('Pick a folder on a PC drive'); return; }
    send(f, p.loc, p.path);
  }
  function send(f, dl, dp) {
    startTransfer(Q ? Q.loc : S.view.loc, Q ? Q.path : S.view.path, [f.name], dl, dp);
    toast(`Downloading ${f.name}… see Transfers`);
  }
  async function openApp(f) {
    if (!Q.local) toast(`Downloading ${f.name}… (a copy; changes are not uploaded)`);
    else if (!isPc(Q.loc)) toast(`Opening ${f.name}… (a read-only copy; changes are not saved)`);
    try { await call('open_item', { location: Q.loc, path: pstr(Q.path), name: f.name, with: false }); } catch (e) { fail(e); }
  }
  async function copyPathOf(f) {
    const p = fullPath(f.name);
    try { await navigator.clipboard.writeText(p); toast('Path copied'); } catch (e) { toast(p); }
  }
  function toggleInfo() {
    if (!Q) return;
    Q.info = !Q.info; rememberInfo(Q.info);
    const f = Q.entries[Q.i], k = kind(f.name, f.size, Q.big);
    $('#ql').classList.toggle('withpanel', Q.info); $('#qinfo')?.classList.toggle('on', Q.info);
    $('#qside').innerHTML = Q.info ? panelHtml(f, k) : '';
    // what was read from the file while it loaded fills in again
    const m = $('#qbody').querySelector('img,video,audio');
    if (m && m.naturalWidth) setRow('dim', `${m.naturalWidth} × ${m.naturalHeight}`);
    if (m && m.duration) { setRow('dur', dur(m.duration)); if (m.videoWidth) setRow('dim', `${m.videoWidth} × ${m.videoHeight}`); }
    const gut = $('#qbody .gut'); if (gut) setRow('lines', gut.textContent.split('\n').length.toLocaleString());
  }

  window.quickLook = function (name, force) {
    const local = !isCloudLoc(S.view.loc), big = isPc(S.view.loc) || isApfs(S.view.loc) || isVeraLoc(S.view.loc);
    if (S.results || S.recycleView) return false;
    let entries = dirFiles();
    const i0 = entries.findIndex(e => e.name === name), t0 = typeOf(name);
    if (i0 < 0 || (!force && t0 === 'none')) return false; // double-click opens such a file in its app
    // outside the cloud the arrows go through the files of the same kind (pictures through pictures), like a photo viewer
    if (local) entries = t0 === 'none' ? [entries[i0]] : entries.filter(e => fam(typeOf(e.name)) === fam(t0));
    const i = entries.findIndex(e => e.name === name);
    close(); Q = { entries, i, loc: S.view.loc, path: [...S.view.path], local, big, info: infoWanted(), zoom: 1, tx: 0, ty: 0 };
    show(i); return true;
  };
  window.quickLookOpen = () => !!Q;
  window.quickLookClose = close;

  document.addEventListener('click', () => $('#qmenu')?.classList.remove('open'));
  /* every button of the viewer */
  let dragEnd = 0;
  root().addEventListener('click', e => {
    if (!Q) return;
    const t = e.target.closest('[data-a], .qt');
    if (!t) {
      // a click on the empty backdrop (not on the content, a bar, the strip or the panel) closes the viewer; the end of a drag does not
      if (Date.now() - dragEnd > 200 && !e.target.closest('#qbody > *, .qh, .qnav, .qstrip, .qside, button, a')) close();
      return;
    }
    const f = Q.entries[Q.i];
    if (t.classList.contains('qt')) { show(+t.dataset.i); return; }
    const a = t.dataset.a;
    if (a === 'close') close(); else if (a === 'prev') show(Q.i - 1); else if (a === 'next') show(Q.i + 1);
    else if (a === 'info') toggleInfo(); else if (a === 'zoom') toggleZoom();
    else if (a === 'open') { $('#qmenu')?.classList.remove('open'); openApp(f); }
    else if (a === 'dl') { $('#qmenu')?.classList.remove('open'); download(f); }
    else if (a === 'as') { $('#qmenu')?.classList.remove('open'); saveAs(f); }
    else if (a === 'copy') copyPathOf(f);
    else if (a === 'show') call('reveal_item', { location: Q.loc, path: pstr(Q.path), name: f.name }).catch(fail);
  });
  /* a picture: double-click to zoom, drag to move it while zoomed */
  root().addEventListener('dblclick', e => { if (Q && e.target.closest('#qbody > img')) toggleZoom(); });
  let drag = null;
  root().addEventListener('pointerdown', e => {
    const img = e.target.closest('#qbody > img'); if (!Q || !img || Q.zoom <= 1) return;
    drag = { x: e.clientX, y: e.clientY, tx: Q.tx, ty: Q.ty }; img.setPointerCapture?.(e.pointerId); e.preventDefault();
  });
  root().addEventListener('pointermove', e => { if (!drag || !Q) return; Q.tx = drag.tx + e.clientX - drag.x; Q.ty = drag.ty + e.clientY - drag.y; applyZoom(); });
  root().addEventListener('pointerup', () => { if (drag && (Math.abs(Q ? Q.tx - drag.tx : 0) > 2 || Math.abs(Q ? Q.ty - drag.ty : 0) > 2)) dragEnd = Date.now(); drag = null; });
  root().addEventListener('wheel', e => { if (Q && (e.ctrlKey || e.metaKey)) { e.preventDefault(); zoomBy(e.deltaY < 0 ? 1.15 : 1 / 1.15, e); } }, { passive: false });

  // capture phase: while open, the arrows and Esc belong to the viewer, not the list
  document.addEventListener('keydown', e => {
    if (!Q) return;
    const av = /^(AUDIO|VIDEO)$/.test(document.activeElement?.tagName);
    if ((e.ctrlKey || e.metaKey) && !e.altKey && ['+', '=', '-', '_', '0'].includes(e.key)) { e.preventDefault(); e.stopPropagation(); if (e.key === '0') zoomReset(); else zoomBy(e.key === '-' || e.key === '_' ? 1 / 1.2 : 1.2, null); }
    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(); }
    else if (e.key === ' ' && !av) { e.preventDefault(); e.stopPropagation(); close(); }
    else if (e.key === 'ArrowRight' || e.key === 'ArrowDown') { if (av) return; e.preventDefault(); e.stopPropagation(); show(Q.i + 1); }
    else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') { if (av) return; e.preventDefault(); e.stopPropagation(); show(Q.i - 1); }
    else if ((e.key === 'i' || e.key === 'I') && !e.ctrlKey && !e.metaKey && !e.altKey) { e.preventDefault(); e.stopPropagation(); toggleInfo(); }
    else if (e.key === 'Enter' || e.key === 'Delete' || e.key === 'F2' || e.key === 'Backspace') { e.stopPropagation(); }
  }, true);
})();
