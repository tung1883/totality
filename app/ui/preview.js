/* Quick Look: a preview over the list of a file in any location (images, text, PDF, audio, video), with the arrows to the next
   and previous file. A cloud file is read from the account and saved nowhere (Download is offered); a file anywhere else (this
   PC, a Mac disk, a disk image, a vault...) offers "Open in app", and the arrows go through files of the same kind. */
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
    lock: '<rect x="5" y="11" width="14" height="9" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>'
  };
  const ic = n => `<svg viewBox="0 0 24 24" class="qi">${I[n]}</svg>`;
  const typeOf = name => { const e = extOf(name); return IMG.includes(e) ? 'img' : e === 'pdf' ? 'pdf' : TXT.includes(e) ? 'txt' : AUD[e] ? 'aud' : VID[e] ? 'vid' : 'none'; };
  const fam = t => t === 'aud' || t === 'vid' ? 'av' : t; // what the arrows go through: pictures, text, PDFs, or sound and video
  const kind = (name, size, big) => {
    const t = typeOf(name); if (t === 'none') return 'none';
    const cap = t === 'txt' ? TEXT_LIMIT : big && (t === 'aud' || t === 'vid') ? BIG : LIMIT;
    return size > cap ? 'big' : t;
  };
  let Q = null; // { entries, i, loc, path, url, tok }
  const root = () => $('#qlook');
  const dirFiles = () => S.entries.filter(e => !e.is_dir);

  function close() {
    if (!Q) return;
    if (Q.url) URL.revokeObjectURL(Q.url);
    Q = null; root().classList.remove('on'); root().innerHTML = '';
  }
  async function show(i) {
    if (!Q) return;
    if (Q.url) { URL.revokeObjectURL(Q.url); Q.url = null; }
    Q.i = (i + Q.entries.length) % Q.entries.length;
    const f = Q.entries[Q.i], k = kind(f.name, f.size, Q.big), tok = Q.tok = (Q.tok || 0) + 1;
    S.sel = new Set([f.name]); renderList();
    const meta = [fmt(f.size), fmtDate(f.mtime)].filter(Boolean).join(' · ');
    root().innerHTML = `<div class="ql"><div class="qh"><span class="qb">${esc(extOf(f.name).slice(0, 4).toUpperCase() || 'FILE')}</span><div class="qn"><b>${esc(f.name)}</b><span>${esc(meta)}</span></div><span class="sp"></span>${Q.local ? openButton() : dlButton()}<button class="btn flat icon" id="qx" title="Close (Esc)">${ic('x')}</button></div>
      <div class="qbody" id="qbody"><div class="qmsg">Loading…</div></div>
      <div class="qf"><span class="qs">${k === 'none' || Q.local ? '' : 'Read from the account. Nothing is saved to this PC.'}</span><span class="sp"></span><button class="btn flat icon" id="qp" title="Previous (←)">${ic('l')}</button><span>${Q.i + 1} of ${Q.entries.length}</span><button class="btn flat icon" id="qn" title="Next (→)">${ic('r')}</button></div></div>`;
    root().classList.add('on');
    $('#qx').onclick = close; $('#qp').onclick = () => show(Q.i - 1); $('#qn').onclick = () => show(Q.i + 1);
    if (Q.local) $('#qopen').onclick = () => openApp(f); else wireMenu(f);
    const body = $('#qbody');
    if (k === 'none' || k === 'big') { body.innerHTML = noPreview(f, k); wireNo(f); return; }
    try {
      const raw = new Uint8Array(await call('read_bytes', { location: Q.loc, path: pstr([...Q.path, f.name]), max: Q.big ? BIG : undefined }));
      if (!Q || Q.tok !== tok) return; // moved on to another file while this one was loading
      const e = extOf(f.name);
      if (k === 'txt') { const pre = document.createElement('pre'); pre.textContent = new TextDecoder().decode(raw); body.replaceChildren(pre); return; }
      Q.url = URL.createObjectURL(new Blob([raw], { type: MIME[e] || AUD[e] || VID[e] || 'application/octet-stream' }));
      body.innerHTML = k === 'img' ? `<img src="${Q.url}" alt="">` : k === 'pdf' ? `<iframe src="${Q.url}" title="PDF preview"></iframe>` : k === 'aud' ? `<div class="qaud"><div class="cov"></div><audio controls autoplay src="${Q.url}"></audio></div>` : `<video controls autoplay src="${Q.url}"></video>`;
      const m = body.querySelector('img,video,audio'); if (m) m.onerror = () => { body.innerHTML = noPreview(f, 'bad'); wireNo(f); };
    } catch (err) {
      if (!Q || Q.tok !== tok) return;
      body.innerHTML = noPreview(f, 'bad', errText(err)); wireNo(f);
    }
  }
  function noPreview(f, why, msg) {
    const t = why === 'big' ? `Too large to preview (${fmt(f.size)})` : why === 'bad' ? (msg || 'This file could not be previewed') : `No preview for .${esc(extOf(f.name) || 'this type')}`;
    return `<div class="qmsg none"><div class="qbig"><svg viewBox="0 0 24 24" class="qi">${I.lock}</svg></div><div><b>${esc(t)}</b></div><button class="btn primary" id="qdl2">${Q && Q.local ? ic('ext') + 'Open in app' : ic('dl') + 'Download'}</button></div>`;
  }
  const wireNo = f => { const b = $('#qdl2'); if (b) b.onclick = () => (Q && Q.local ? openApp(f) : download(f)); };
  const openButton = () => `<button class="btn primary" id="qopen" title="Open in the default app">${ic('ext')}Open in app</button>`;
  function dlButton() {
    return `<span class="qsplit"><button class="btn primary" id="qdl">${ic('dl')}Download</button><button class="btn primary icon" id="qmore" aria-label="More">${ic('ch')}</button>
      <div class="qmenu" id="qmenu"><button data-a="dl">${ic('dl')}Download<small>Downloads folder</small></button><button data-a="as">${ic('save')}Save as…</button><hr><button data-a="open">${ic('ext')}Open in default app<small>temp copy</small></button></div></span>`;
  }
  function wireMenu(f) {
    $('#qdl').onclick = () => download(f);
    $('#qmore').onclick = e => { e.stopPropagation(); $('#qmenu').classList.toggle('open'); };
    $$('#qmenu button').forEach(b => b.onclick = () => { $('#qmenu').classList.remove('open'); const a = b.dataset.a; a === 'dl' ? download(f) : a === 'as' ? saveAs(f) : openApp(f); });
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

  window.quickLook = function (name, force) {
    const local = !isCloudLoc(S.view.loc), big = isPc(S.view.loc) || isApfs(S.view.loc) || isVeraLoc(S.view.loc);
    if (S.results || S.recycleView) return false;
    let entries = dirFiles();
    const i0 = entries.findIndex(e => e.name === name), t0 = typeOf(name);
    if (i0 < 0 || (!force && t0 === 'none')) return false; // double-click opens such a file in its app
    // outside the cloud the arrows go through the files of the same kind (pictures through pictures), like a photo viewer
    if (local) entries = t0 === 'none' ? [entries[i0]] : entries.filter(e => fam(typeOf(e.name)) === fam(t0));
    const i = entries.findIndex(e => e.name === name);
    close(); Q = { entries, i, loc: S.view.loc, path: [...S.view.path], local, big };
    show(i); return true;
  };
  window.quickLookOpen = () => !!Q;
  window.quickLookClose = close;

  document.addEventListener('click', () => $('#qmenu')?.classList.remove('open'));
  root().onclick = e => { if (e.target === root()) close(); };
  // capture phase: while open, the arrows and Esc belong to the preview, not the list
  document.addEventListener('keydown', e => {
    if (!Q) return;
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(); }
    else if (e.key === ' ' && !/^(AUDIO|VIDEO)$/.test(document.activeElement?.tagName)) { e.preventDefault(); e.stopPropagation(); close(); }
    else if (e.key === 'ArrowRight' || e.key === 'ArrowDown') { if (document.activeElement?.tagName === 'VIDEO' || document.activeElement?.tagName === 'AUDIO') return; e.preventDefault(); e.stopPropagation(); show(Q.i + 1); }
    else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') { if (document.activeElement?.tagName === 'VIDEO' || document.activeElement?.tagName === 'AUDIO') return; e.preventDefault(); e.stopPropagation(); show(Q.i - 1); }
    else if (e.key === 'Enter' || e.key === 'Delete' || e.key === 'F2' || e.key === 'Backspace') { e.stopPropagation(); }
  }, true);
})();
