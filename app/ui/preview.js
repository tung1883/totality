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
    playf: '<path d="M8 5v14l11-7z" fill="currentColor" stroke="none"/>', pausef: '<path d="M7 5h3.5v14H7zM13.5 5H17v14h-3.5z" fill="currentColor" stroke="none"/>',
    prevf: '<path d="M6 5h2.5v14H6zM20 5v14L9.5 12z" fill="currentColor" stroke="none"/>', nextf: '<path d="M15.5 5H18v14h-2.5zM4 5v14l10.5-7z" fill="currentColor" stroke="none"/>',
    loop: '<path d="M17 2l4 4-4 4M3 11V9a3 3 0 0 1 3-3h15M7 22l-4-4 4-4M21 13v2a3 3 0 0 1-3 3H3"/>',
    b10: '<path d="M4 12a8 8 0 1 1 3 6.2M4 5v5h5"/><path d="M9.5 13.5v-3l-1 .7M13 10.5h1.5a1 1 0 0 1 1 1v1.2a1 1 0 0 1-1 1H13z" stroke-width="1.4"/>',
    f10: '<path d="M20 12a8 8 0 1 0-3 6.2M20 5v5h-5"/><path d="M9.5 13.5v-3l-1 .7M13 10.5h1.5a1 1 0 0 1 1 1v1.2a1 1 0 0 1-1 1H13z" stroke-width="1.4"/>', vol: '<path d="M4 9v6h4l5 4V5L8 9z"/><path d="M16 9a4 4 0 0 1 0 6"/>', mute: '<path d="M4 9v6h4l5 4V5L8 9z"/><path d="M17 9l5 6M22 9l-5 6"/>',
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
  const dirFiles = () => visible().filter(e => !e.is_dir); // in the order on screen
  const infoWanted = () => { try { return localStorage.getItem('block.qlook.info') === '1'; } catch (e) { return false; } };
  const rememberInfo = on => { try { localStorage.setItem('block.qlook.info', on ? '1' : '0'); } catch (e) { } };

  function close() {
    if (!Q) return;
    if (Q.url) URL.revokeObjectURL(Q.url);
    if (Q.coverUrl) URL.revokeObjectURL(Q.coverUrl);
    Q = null; root().classList.remove('on'); root().innerHTML = '';
  }

  /* ---------- the details panel ---------- */
  const folderText = () => isPc(Q.loc) ? currentPath() : [loc(Q.loc)?.label || '', ...Q.path].filter(Boolean).join(' › ');
  function rowsOf(f, k) {
    const r = [['Type', kindOf(f)], ['Size', fmt(f.size)]];
    if (k === 'img') r.push(['Dimensions', '…', 'dim']);
    if (k === 'vid') r.push(['Duration', '…', 'dur'], ['Resolution', '…', 'dim']);
    if (k === 'aud') r.push(['Duration', '…', 'dur'], ['Artist', '…', 'artist'], ['Album', '…', 'album']);
    if (k === 'txt') r.push(['Lines', '…', 'lines'], ['Encoding', 'UTF-8']);
    r.push(['Modified', fmtDate(f.mtime) || '—'], ['Folder', folderText()]);
    return r;
  }
  const setRow = (key, text) => { const el = root().querySelector(`[data-k="${key}"]`); if (el) el.textContent = text; };
  const dur = s => isFinite(s) ? `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, '0')}` : '—';
  function panelHtml(f, k) {
    const dl = rowsOf(f, k).map(([a, b, key]) => `<dt>${a}</dt><dd${key ? ` data-k="${key}"` : ''}>${esc(b)}</dd>`).join('');
    const acts = Q.local
      ? `<button class="btn primary" data-a="open">${ic('ext')}Open in app</button>`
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
    if (Q.coverUrl) { URL.revokeObjectURL(Q.coverUrl); Q.coverUrl = null; }
    Q.i = (i + Q.entries.length) % Q.entries.length; Q.zoom = 1; Q.tx = Q.ty = 0;
    const f = Q.entries[Q.i], k = kind(f.name, f.size, Q.big), tok = Q.tok = (Q.tok || 0) + 1; Q.k = k;
    // only the highlight moves: a full renderList() rebuilt every tile of the folder (and re-watched all their
    // thumbnails) on each step, about a second per file in a folder of a few thousand pictures
    S.sel = new Set([f.name]); S.last = f.name;
    $$('#list .row').forEach(r => r.classList.toggle('sel', r.dataset.n === f.name)); renderStatus();
    $('#list .row.sel')?.scrollIntoView({ block: 'nearest' }); // the list behind follows, so closing the viewer lands on this file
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
        // Windows tools (PowerShell's `>` among them) write UTF-16, told apart by its first two bytes
        const enc = raw[0] === 0xFF && raw[1] === 0xFE ? 'utf-16le' : raw[0] === 0xFE && raw[1] === 0xFF ? 'utf-16be' : 'utf-8';
        let text = new TextDecoder(enc).decode(raw);
        if (e === 'json') text = readableJson(text);
        let lines = text.split('\n'), long = lines.some(l => l.length > LONG_LINE);
        // minified JSON is set out whatever its size, and wrapped: its strings can still run far past the window
        const oneLine = e === 'json' && lines.filter(l => l.trim()).length === 1;
        if ((long || oneLine) && looksJson(text)) { text = prettyJson(text); lines = text.split('\n'); long = oneLine || lines.some(l => l.length > LONG_LINE); }
        const n = lines.length; Q.lines = n;
        if (long) { // wrapped, one element per line, so each number stays beside the start of its line
          body.innerHTML = `<div class="qtxt wrap" style="font-size:${fsGet()}px;--gw:${String(n).length + 1}ch"><div class="code"></div></div>`;
          const box = body.querySelector('.code'), frag = document.createDocumentFragment();
          for (const l of lines) { const d = document.createElement('div'); d.textContent = l || ' '; frag.appendChild(d); }
          box.appendChild(frag);
        } else {
          body.innerHTML = `<div class="qtxt" style="font-size:${fsGet()}px"><pre class="gut">${Array.from({ length: n }, (_, q) => q + 1).join('\n')}</pre><pre class="code"></pre></div>`;
          body.querySelector('.code').textContent = text;
        }
        setRow('lines', n.toLocaleString()); return;
      }
      if (k === 'aud') return setupAudio(body, f, raw, tok);
      if (k === 'vid') return setupVideo(body, f, raw, tok);
      Q.url = URL.createObjectURL(new Blob([raw], { type: MIME[e] || AUD[e] || VID[e] || 'application/octet-stream' }));
      body.innerHTML = k === 'img' ? `<img src="${Q.url}" alt="" draggable="false">` : k === 'pdf' ? `<iframe src="${Q.url}" title="PDF preview"></iframe>` : `<video controls autoplay src="${Q.url}"></video>`;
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
  /* One very long line (minified JSON, a one-line log...) made the viewer crawl: the browser lays out and paints it as a
     single run, millions of pixels wide. JSON on such lines, and any .json file written on one line, is set out one
     value per line, by its own characters (no JSON.parse round trip, so numbers and text stay exactly as written); a
     line still that long is wrapped. */
  const LONG_LINE = 4000;
  const looksJson = s => /^\s*[[{]/.test(s) && /[\]}]\s*$/.test(s);
  /* `â` is shown as the letter it stands for. What would not show, or would change the JSON, stays as written:
     controls, spaces and invisible characters, half a surrogate pair, and all of ASCII (quotes, backslashes). */
  const readableJson = s => s.replace(/\\\\|\\u[dD][89abAB][0-9a-fA-F]{2}\\u[dD][c-fC-F][0-9a-fA-F]{2}|\\u[0-9a-fA-F]{4}/g, m => {
    if (m[1] !== 'u') return m; // an escaped backslash: what follows it is plain text
    const c = String.fromCharCode(...m.match(/[0-9a-fA-F]{4}/g).map(h => parseInt(h, 16)));
    return c.charCodeAt(0) < 128 || /[\p{C}\p{Z}]/u.test(c) ? m : c;
  });
  function prettyJson(s) {
    const out = [], pad = d => '\n' + '  '.repeat(d); let d = 0;
    for (let i = 0; i < s.length; i++) {
      const c = s[i];
      if (c === '"') { // a string goes over as it is, escapes and all
        let j = i + 1; while (j < s.length && s[j] !== '"') j += s[j] === '\\' ? 2 : 1;
        out.push(s.slice(i, j + 1)); i = j; continue;
      }
      if (c === '{' || c === '[') {
        let j = i + 1; while (j < s.length && /\s/.test(s[j])) j++;
        if (s[j] === (c === '{' ? '}' : ']')) { out.push(c + s[j]); i = j; } // {} and [] stay together
        else out.push(c + pad(++d));
      } else if (c === '}' || c === ']') { d = Math.max(0, d - 1); out.push(pad(d) + c); }
      else if (c === ',') out.push(',' + pad(d));
      else if (c === ':') out.push(': ');
      else if (!/\s/.test(c)) { // a number, true, false, null: up to the next delimiter
        let j = i; while (j < s.length && !/[\s,:\]}"]/.test(s[j])) j++;
        out.push(s.slice(i, j)); i = j - 1;
      }
    }
    return out.join('');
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
    if (Q.k === 'txt' && Q.lines) setRow('lines', Q.lines.toLocaleString());
    fillAudioRows();
  }

  /* ---------- audio: the player (design A), the tags and the cover read from the file, the waveform ---------- */
  const u8s = (b, s, e) => String.fromCharCode(...b.subarray(s, e));
  const be32 = (b, p) => ((b[p] << 24) | (b[p + 1] << 16) | (b[p + 2] << 8) | b[p + 3]) >>> 0;
  const le32 = (b, p) => ((b[p + 3] << 24) | (b[p + 2] << 16) | (b[p + 1] << 8) | b[p]) >>> 0;
  const ss32 = (b, p) => ((b[p] & 127) << 21) | ((b[p + 1] & 127) << 14) | ((b[p + 2] & 127) << 7) | (b[p + 3] & 127);
  const utf8 = b => new TextDecoder('utf-8').decode(b);
  const imgMime = d => d[0] === 0x89 && d[1] === 0x50 ? 'image/png' : d[0] === 0x47 ? 'image/gif' : 'image/jpeg';
  /* MP3 (ID3v2): title, artist, album and the picture */
  function id3Text(d) {
    const enc = d[0]; let s = d.subarray(1);
    if (enc === 1 || enc === 2) {
      const be = enc === 2 || (s[0] === 0xFE && s[1] === 0xFF);
      if ((s[0] === 0xFF && s[1] === 0xFE) || (s[0] === 0xFE && s[1] === 0xFF)) s = s.subarray(2);
      return new TextDecoder(be ? 'utf-16be' : 'utf-16le').decode(s).split('\0')[0];
    }
    return (enc === 3 ? utf8(s) : new TextDecoder('windows-1252').decode(s)).split('\0')[0];
  }
  function id3Pic(d, v22) {
    const enc = d[0]; let q = 1;
    if (v22) q += 3; else { while (q < d.length && d[q] !== 0) q++; q++; }
    q++; // the picture type
    if (enc === 1 || enc === 2) { while (q + 1 < d.length && !(d[q] === 0 && d[q + 1] === 0)) q += 2; q += 2; } else { while (q < d.length && d[q] !== 0) q++; q++; }
    const data = d.subarray(q); return data.length > 100 ? { data, mime: imgMime(data) } : null;
  }
  function readId3(b) {
    if (b[0] !== 0x49 || b[1] !== 0x44 || b[2] !== 0x33) return null;
    const ver = b[3], end = Math.min(b.length, 10 + ss32(b, 6)), out = {}; let p = 10;
    if (b[5] & 0x40) p += ver === 4 ? ss32(b, 10) : be32(b, 10) + 4;
    const idl = ver === 2 ? 3 : 4, hl = ver === 2 ? 6 : 10;
    while (p + hl <= end) {
      const id = u8s(b, p, p + idl); if (!/^[A-Z0-9]+$/.test(id)) break;
      const sz = ver === 2 ? (b[p + 3] << 16) | (b[p + 4] << 8) | b[p + 5] : ver === 4 ? ss32(b, p + 4) : be32(b, p + 4);
      const d = b.subarray(p + hl, p + hl + sz); p += hl + sz; if (!d.length) continue;
      if (id === 'TIT2' || id === 'TT2') out.title = id3Text(d);
      else if (id === 'TPE1' || id === 'TP1') out.artist = id3Text(d);
      else if (id === 'TALB' || id === 'TAL') out.album = id3Text(d);
      else if ((id === 'APIC' || id === 'PIC') && !out.cover) out.cover = id3Pic(d, ver === 2);
    }
    return out;
  }
  /* FLAC and Ogg: Vorbis comments (FLAC also holds the picture) */
  function vorbisComments(d, out) {
    let q = 4 + le32(d, 0); const n = le32(d, q); q += 4;
    for (let i = 0; i < n && q + 4 <= d.length; i++) {
      const l = le32(d, q); q += 4; const s = utf8(d.subarray(q, q + l)); q += l;
      const at = s.indexOf('='); if (at < 0) continue;
      const key = s.slice(0, at).toLowerCase(), v = s.slice(at + 1);
      if (key === 'title') out.title = v; else if (key === 'artist') out.artist = v; else if (key === 'album') out.album = v;
    }
  }
  function readFlac(b) {
    if (u8s(b, 0, 4) !== 'fLaC') return null;
    const out = {}; let p = 4;
    while (p + 4 <= b.length) {
      const h = b[p], type = h & 127, len = (b[p + 1] << 16) | (b[p + 2] << 8) | b[p + 3], d = b.subarray(p + 4, p + 4 + len); p += 4 + len;
      if (type === 4) vorbisComments(d, out);
      else if (type === 6 && !out.cover) { let q = 8 + be32(d, 4); q += 4 + be32(d, q) + 16; const pl = be32(d, q), data = d.subarray(q + 4, q + 4 + pl); if (data.length > 100) out.cover = { data, mime: imgMime(data) }; }
      if (h & 128) break;
    }
    return out;
  }
  function readOgg(b) {
    if (u8s(b, 0, 4) !== 'OggS') return null;
    const head = b.subarray(0, Math.min(b.length, 1 << 17)); let text = ''; for (let i = 0; i < head.length; i += 8192) text += String.fromCharCode(...head.subarray(i, i + 8192));
    let at = text.indexOf('OpusTags'), skip = 8; if (at < 0) { at = text.indexOf('\x03vorbis'); skip = 7; } if (at < 0) return null;
    const out = {}; try { vorbisComments(head.subarray(at + skip), out); } catch (e) { } return out;
  }
  /* M4A / MP4 audio: the 'ilst' atoms */
  function readMp4(b) {
    if (b.length < 12 || u8s(b, 4, 8) !== 'ftyp') return null;
    const out = {};
    const walk = (s, e, path) => {
      let p = s;
      while (p + 8 <= e) {
        let sz = be32(b, p); const type = u8s(b, p + 4, p + 8); let hl = 8;
        if (sz === 1) { sz = be32(b, p + 12); hl = 16; } else if (sz === 0) sz = e - p;
        if (sz < hl || p + sz > e) break;
        const cs = p + hl, ce = p + sz;
        if (type === 'moov' || type === 'udta' || type === 'ilst') walk(cs, ce, path + '/' + type);
        else if (type === 'meta') walk(cs + 4, ce, path + '/meta');
        else if (path.endsWith('ilst') && cs + 16 <= ce && u8s(b, cs + 4, cs + 8) === 'data') {
          const payload = b.subarray(cs + 16, cs + be32(b, cs));
          if (type === '\u00a9nam') out.title = utf8(payload); else if (type === '\u00a9ART') out.artist = utf8(payload); else if (type === '\u00a9alb') out.album = utf8(payload);
          else if (type === 'covr' && payload.length > 100) out.cover = { data: payload, mime: imgMime(payload) };
        }
        p += sz;
      }
    };
    walk(0, b.length, ''); return out;
  }
  const readTags = raw => { try { return readId3(raw) || readFlac(raw) || readMp4(raw) || readOgg(raw) || {}; } catch (e) { return {}; } };
  /* the loudness along the file, for the waveform: decode the audio and take the peak of each slice */
  async function peaksOf(raw, n) {
    if (raw.byteLength > 96 << 20) return null;
    try {
      const AC = window.OfflineAudioContext || window.webkitOfflineAudioContext, ctx = new AC(1, 1, 44100);
      const buf = await ctx.decodeAudioData(raw.buffer.slice(raw.byteOffset, raw.byteOffset + raw.byteLength));
      const ch = buf.getChannelData(0), seg = Math.max(1, Math.floor(ch.length / n)), out = []; let mx = 0.0001;
      for (let i = 0; i < n; i++) { let m = 0; const st = i * seg, en = Math.min(ch.length, st + seg); for (let j = st; j < en; j += 8) { const v = Math.abs(ch[j]); if (v > m) m = v; } out.push(m); if (m > mx) mx = m; }
      return out.map(v => Math.max(0.07, v / mx));
    } catch (e) { return null; }
  }
  /* the colour of the controls: taken from the cover, else from the file name */
  function accentFrom(img, name) {
    let h = 0; for (const c of name) h = (h * 31 + c.charCodeAt(0)) % 360;
    try {
      const c = document.createElement('canvas'); c.width = c.height = 8; const g = c.getContext('2d'); g.drawImage(img, 0, 0, 8, 8);
      const d = g.getImageData(0, 0, 8, 8).data; let r = 0, gg = 0, bb = 0; for (let i = 0; i < d.length; i += 4) { r += d[i]; gg += d[i + 1]; bb += d[i + 2]; }
      const n = d.length / 4; r /= n; gg /= n; bb /= n; const mx = Math.max(r, gg, bb), dl = mx - Math.min(r, gg, bb);
      if (dl > 12) { const k = mx === r ? ((gg - bb) / dl) % 6 : mx === gg ? (bb - r) / dl + 2 : (r - gg) / dl + 4; h = Math.round((k * 60 + 360) % 360); }
    } catch (e) { }
    return `hsl(${h},72%,70%)`;
  }
  const SPEEDS = [1, 1.25, 1.5, 2, 0.75], NB = 72;
  const volGet = () => { try { const v = localStorage.getItem('block.qlook.vol'); return v == null ? 0.8 : Math.max(0, Math.min(1, +v)); } catch (e) { return 0.8; } };
  const volSet = v => { try { localStorage.setItem('block.qlook.vol', String(v)); } catch (e) { } };
  function audioHtml(f) {
    const bars = Array.from({ length: NB }, () => '<i style="height:14%"></i>').join('');
    return `<div class="qa" id="qa"><div class="qglow" id="qglow"></div><div class="qacol"><div class="qcover" id="qcover">${ic('note', 'lg')}</div>
      <div class="qttl"><b id="qtitle">${esc(f.name.replace(/\.[^.]+$/, ''))}</b><span id="qsub">${esc(kindOf(f))}</span></div>
      <div class="qsr"><span class="qtm" id="qcur">0:00</span><div class="qwave" id="qwave"><div class="wb">${bars}</div><div class="wb fill">${bars}</div></div><span class="qtm r" id="qdur">0:00</span></div>
      <div class="qctl"><button class="qib" data-au="loop" id="qloop" title="Repeat">${ic('loop')}</button><button class="qib" data-a="prev" title="Previous (←)">${ic('prevf', 'lg')}</button><button class="qplay" data-au="play" id="qplay" title="Play / pause (Space)">${ic('playf', 'xl')}</button><button class="qib" data-a="next" title="Next (→)">${ic('nextf', 'lg')}</button><button class="qpill" data-au="speed" id="qspeed" title="Speed">1×</button></div>
      <div class="qvol"><button class="qib" data-au="mute" id="qmute" title="Mute (M)">${ic('vol')}</button><input type="range" id="qvol" min="0" max="100" step="1"></div></div><audio id="qau" preload="auto" autoplay hidden></audio></div>`;
  }
  const syncMute = () => { const au = $('#qau'), b = $('#qmute'); if (au && b) b.innerHTML = ic(au.muted || au.volume === 0 ? 'mute' : 'vol'); };
  function fillAudioRows() {
    if (!Q || Q.k !== 'aud' || !Q.meta) return;
    setRow('artist', Q.meta.artist || '—'); setRow('album', Q.meta.album || '—'); if (Q.meta.dur) setRow('dur', Q.meta.dur);
  }
  function audioAct(a) {
    const au = $('#qau'); if (!au) return;
    if (a === 'play') { if (au.paused) au.play().catch(() => { }); else au.pause(); }
    else if (a === 'loop') { au.loop = !au.loop; $('#qloop')?.classList.toggle('on', au.loop); }
    else if (a === 'speed') { au.playbackRate = SPEEDS[(SPEEDS.indexOf(au.playbackRate) + 1) % SPEEDS.length]; const b = $('#qspeed'); if (b) b.textContent = au.playbackRate + '×'; }
    else if (a === 'mute') { au.muted = !au.muted; syncMute(); }
  }
  function setupAudio(body, f, raw, tok) {
    Q.url = URL.createObjectURL(new Blob([raw], { type: AUD[extOf(f.name)] || 'audio/mpeg' }));
    body.innerHTML = audioHtml(f);
    const au = $('#qau'), wave = $('#qwave'), cur = $('#qcur'); au.src = Q.url; au.volume = volGet();
    const tags = readTags(raw), title = tags.title || f.name.replace(/\.[^.]+$/, '');
    Q.meta = { title, artist: tags.artist || '', album: tags.album || '', dur: null };
    $('#qtitle').textContent = title; $('#qsub').textContent = [tags.artist, tags.album].filter(Boolean).join(' · ') || kindOf(f); fillAudioRows();
    const accent = c => $('#qa')?.style.setProperty('--accent', c);
    accent(accentFrom(null, title));
    if (tags.cover) {
      const url = URL.createObjectURL(new Blob([tags.cover.data], { type: tags.cover.mime })), img = new Image();
      img.onload = () => {
        if (!Q || Q.tok !== tok) { URL.revokeObjectURL(url); return; }
        Q.coverUrl = url; $('#qcover').replaceChildren(img); $('#qglow').style.backgroundImage = `url(${url})`; accent(accentFrom(img, title));
      };
      img.onerror = () => URL.revokeObjectURL(url); img.src = url;
    }
    const playBtn = $('#qplay'), icon = () => { playBtn.innerHTML = ic(au.paused ? 'playf' : 'pausef', 'xl'); $('#qa')?.classList.toggle('playing', !au.paused); };
    const paintPos = () => { const r = au.duration ? au.currentTime / au.duration : 0; wave.style.setProperty('--p', r * 100 + '%'); cur.textContent = dur(au.currentTime); };
    let raf = 0; const loop = () => { paintPos(); raf = au.paused || !au.isConnected ? 0 : requestAnimationFrame(loop); };
    au.addEventListener('play', () => { icon(); if (!raf) raf = requestAnimationFrame(loop); });
    au.addEventListener('pause', () => { icon(); paintPos(); });
    au.addEventListener('timeupdate', paintPos); au.addEventListener('seeked', paintPos); icon();
    au.addEventListener('loadedmetadata', () => { $('#qdur').textContent = dur(au.duration); Q.meta.dur = dur(au.duration); fillAudioRows(); });
    au.addEventListener('error', () => { body.innerHTML = noPreview(f, 'bad'); });
    au.addEventListener('ended', () => { if (!au.loop && Q && Q.tok === tok && Q.i < Q.entries.length - 1) show(Q.i + 1); }); // on to the next file
    const vol = $('#qvol'); vol.value = Math.round(au.volume * 100); vol.style.setProperty('--v', vol.value + '%'); syncMute();
    vol.oninput = () => { au.volume = vol.value / 100; au.muted = false; vol.style.setProperty('--v', vol.value + '%'); volSet(au.volume); syncMute(); };
    peaksOf(raw, NB).then(p => { if (p && Q && Q.tok === tok) $$('#qwave i').forEach((b, k) => { b.style.height = Math.round(p[k % NB] * 100) + '%'; }); });
  }
  /* click or drag on the waveform to go to that place */
  let seekDrag = false;
  const seekAt = e => { const au = $('#qau'), w = $('#qwave'); if (!au || !w || !isFinite(au.duration)) return; const r = w.getBoundingClientRect(); au.currentTime = Math.max(0, Math.min(1, (e.clientX - r.left) / r.width)) * au.duration; };
  root().addEventListener('pointerdown', e => { if (Q && e.target.closest('#qwave')) { seekDrag = true; seekAt(e); e.preventDefault(); } });
  window.addEventListener('pointermove', e => { if (seekDrag) seekAt(e); });
  window.addEventListener('pointerup', () => { if (seekDrag) { seekDrag = false; dragEnd = Date.now(); } });

  /* ---------- video: the player (same look as the audio one): a bar over the picture that hides itself while playing ---------- */
  function videoHtml() {
    return `<div class="qv" id="qv"><video id="qvid" playsinline preload="auto" autoplay></video><button class="qvbig" data-vd="play" title="Play">${ic('playf', 'xl')}</button>
      <div class="qvbar" id="qvbar"><div class="qvscrub" id="qvscrub"><span class="qvfill"></span><span class="qvhead"></span></div>
        <div class="qvrow"><button class="qib" data-vd="play" id="qvplay" title="Play / pause (Space)">${ic('playf')}</button><button class="qib" data-vd="back" title="Back 10 s (J)">${ic('b10')}</button><button class="qib" data-vd="fwd" title="Forward 10 s (L)">${ic('f10')}</button><span class="qtm" id="qvtime">0:00 / 0:00</span><span class="sp"></span>
          <div class="qvol"><button class="qib" data-vd="mute" id="qvmute" title="Mute (M)">${ic('vol')}</button><input type="range" id="qvvol" min="0" max="100" step="1"></div>
          <button class="qpill" data-vd="speed" id="qvspeed" title="Speed">1×</button><button class="qib" data-vd="loop" id="qvloop" title="Repeat">${ic('loop')}</button><button class="qib" data-vd="full" title="Fullscreen (F)">${ic('fit')}</button></div></div></div>`;
  }
  const syncVMute = () => { const v = $('#qvid'), b = $('#qvmute'); if (v && b) b.innerHTML = ic(v.muted || v.volume === 0 ? 'mute' : 'vol'); };
  function videoAct(a) {
    const v = $('#qvid'); if (!v) return;
    if (a === 'play') { if (v.paused) v.play().catch(() => { }); else v.pause(); }
    else if (a === 'back' || a === 'fwd') v.currentTime = Math.max(0, Math.min(v.duration || 0, v.currentTime + (a === 'fwd' ? 10 : -10)));
    else if (a === 'mute') { v.muted = !v.muted; syncVMute(); }
    else if (a === 'loop') { v.loop = !v.loop; $('#qvloop')?.classList.toggle('on', v.loop); }
    else if (a === 'speed') { v.playbackRate = SPEEDS[(SPEEDS.indexOf(v.playbackRate) + 1) % SPEEDS.length]; const b = $('#qvspeed'); if (b) b.textContent = v.playbackRate + '×'; }
    else if (a === 'full') { if (document.fullscreenElement) document.exitFullscreen(); else $('#qv')?.requestFullscreen?.().catch(() => { }); }
  }
  function setupVideo(body, f, raw, tok) {
    Q.url = URL.createObjectURL(new Blob([raw], { type: VID[extOf(f.name)] || 'video/mp4' }));
    body.innerHTML = videoHtml();
    const v = $('#qvid'), box = $('#qv'); v.src = Q.url; v.volume = volGet();
    const paint = () => { const r = v.duration ? v.currentTime / v.duration : 0; box.style.setProperty('--p', r * 100 + '%'); const t = $('#qvtime'); if (t) t.textContent = `${dur(v.currentTime)} / ${dur(v.duration)}`; };
    const state = () => { box.classList.toggle('playing', !v.paused); const b = $('#qvplay'); if (b) b.innerHTML = ic(v.paused ? 'playf' : 'pausef'); };
    let raf = 0; const loop = () => { paint(); raf = v.paused || !v.isConnected ? 0 : requestAnimationFrame(loop); };
    v.addEventListener('play', () => { state(); if (!raf) raf = requestAnimationFrame(loop); });
    v.addEventListener('pause', () => { state(); paint(); });
    v.addEventListener('timeupdate', paint); v.addEventListener('seeked', paint); state();
    v.addEventListener('loadedmetadata', () => { setRow('dur', dur(v.duration)); if (v.videoWidth) setRow('dim', `${v.videoWidth} × ${v.videoHeight}`); paint(); });
    v.addEventListener('error', () => { body.innerHTML = noPreview(f, 'bad', 'This video cannot be played here (its codec is not supported). Open it in an app.'); });
    v.addEventListener('ended', () => { if (!v.loop && Q && Q.tok === tok && Q.i < Q.entries.length - 1) show(Q.i + 1); });
    // the bar hides itself while the video plays and the pointer rests
    let idleT = 0; const wake = () => { box.classList.remove('idle'); clearTimeout(idleT); idleT = setTimeout(() => box.classList.add('idle'), 2500); };
    box.addEventListener('pointermove', wake); box.addEventListener('pointerdown', wake); wake();
    const vol = $('#qvvol'); vol.value = Math.round(v.volume * 100); vol.style.setProperty('--v', vol.value + '%'); syncVMute();
    vol.oninput = () => { v.volume = vol.value / 100; v.muted = false; vol.style.setProperty('--v', vol.value + '%'); volSet(v.volume); syncVMute(); };
  }
  /* click or drag on the bar to go to that place */
  let vSeek = false;
  const vSeekAt = e => { const v = $('#qvid'), b = $('#qvscrub'); if (!v || !b || !isFinite(v.duration)) return; const r = b.getBoundingClientRect(); v.currentTime = Math.max(0, Math.min(1, (e.clientX - r.left) / r.width)) * v.duration; };
  root().addEventListener('pointerdown', e => { if (Q && e.target.closest('#qvscrub')) { vSeek = true; vSeekAt(e); e.preventDefault(); } });
  window.addEventListener('pointermove', e => { if (vSeek) vSeekAt(e); });
  window.addEventListener('pointerup', () => { if (vSeek) { vSeek = false; dragEnd = Date.now(); } });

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
  /* the quick window's "Preview": one search result, wherever it is (no folder listing to step through) */
  window.quickLookItem = function (h) {
    if (!h || h.is_dir || typeOf(h.name) === 'none') return false;
    const parts = String(h.path).split('/'); parts.pop();
    const local = !isCloudLoc(h.location), big = isPc(h.location) || isApfs(h.location) || isVeraLoc(h.location);
    close(); Q = { entries: [{ name: h.name, is_dir: false, size: h.size, mtime: h.mtime }], i: 0, loc: h.location, path: parts, local, big, info: infoWanted(), zoom: 1, tx: 0, ty: 0 };
    show(0); return true;
  };
  window.quickLookCan = name => typeOf(name) !== 'none';
  window.quickLookOpen = () => !!Q;
  window.quickLookClose = close;

  document.addEventListener('click', () => $('#qmenu')?.classList.remove('open'));
  /* every button of the viewer */
  let dragEnd = 0;
  root().addEventListener('click', e => {
    if (!Q) return;
    const t = e.target.closest('[data-a], [data-au], [data-vd], .qt');
    if (!t) {
      if (Q.k === 'vid' && e.target.id === 'qvid') { videoAct('play'); return; } // a click on the picture plays or pauses
      // a click on the empty backdrop (not on the content, a bar, the strip or the panel) closes the viewer; the end of a drag does not
      if (Date.now() - dragEnd > 200 && !e.target.closest('#qbody > *, .qh, .qnav, .qstrip, .qside, button, a')) close();
      return;
    }
    const f = Q.entries[Q.i];
    if (t.classList.contains('qt')) { show(+t.dataset.i); return; }
    if (t.dataset.au) { audioAct(t.dataset.au); return; }
    if (t.dataset.vd) { videoAct(t.dataset.vd); return; }
    const a = t.dataset.a, au = $('#qau');
    if (a === 'close') close(); else if (a === 'prev') { if (au && au.currentTime > 3) au.currentTime = 0; else show(Q.i - 1); } else if (a === 'next') show(Q.i + 1);
    else if (a === 'info') toggleInfo(); else if (a === 'zoom') toggleZoom();
    else if (a === 'open') { $('#qmenu')?.classList.remove('open'); openApp(f); }
    else if (a === 'dl') { $('#qmenu')?.classList.remove('open'); download(f); }
    else if (a === 'as') { $('#qmenu')?.classList.remove('open'); saveAs(f); }
    else if (a === 'copy') copyPathOf(f);
  });
  /* a picture: double-click to zoom, drag to move it while zoomed */
  root().addEventListener('dblclick', e => { if (!Q) return; if (e.target.closest('#qbody > img')) toggleZoom(); else if (e.target.id === 'qvid') videoAct('full'); });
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
    const av = /^(AUDIO|VIDEO)$/.test(document.activeElement?.tagName), au = Q.k === 'aud' ? $('#qau') : null;
    const vd = Q.k === 'vid' ? $('#qvid') : null;
    if (vd && !e.ctrlKey && !e.metaKey && !e.altKey && !(e.key === 'Escape')) { // the video player: Space plays, J and L skip 10 s, M mutes, F is fullscreen, up and down are the volume
      const kk = e.key.toLowerCase();
      if (e.key === ' ') { e.preventDefault(); e.stopPropagation(); videoAct('play'); return; }
      if (kk === 'j' || kk === 'l') { e.preventDefault(); e.stopPropagation(); videoAct(kk === 'l' ? 'fwd' : 'back'); return; }
      if (kk === 'm') { e.preventDefault(); e.stopPropagation(); videoAct('mute'); return; }
      if (kk === 'f') { e.preventDefault(); e.stopPropagation(); videoAct('full'); return; }
      if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
        e.preventDefault(); e.stopPropagation(); vd.muted = false; vd.volume = Math.max(0, Math.min(1, vd.volume + (e.key === 'ArrowUp' ? 0.05 : -0.05))); volSet(vd.volume);
        const v = $('#qvvol'); if (v) { v.value = Math.round(vd.volume * 100); v.style.setProperty('--v', v.value + '%'); } syncVMute(); return;
      }
    }
    if (au && !e.ctrlKey && !e.metaKey && !e.altKey) { // the audio player: Space plays, J and L skip 10 s, M mutes, up and down are the volume
      const kk = e.key.toLowerCase();
      if (e.key === ' ') { e.preventDefault(); e.stopPropagation(); audioAct('play'); return; }
      if (kk === 'j' || kk === 'l') { e.preventDefault(); e.stopPropagation(); au.currentTime = Math.max(0, Math.min(au.duration || 0, au.currentTime + (kk === 'l' ? 10 : -10))); return; }
      if (kk === 'm') { e.preventDefault(); e.stopPropagation(); audioAct('mute'); return; }
      if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
        e.preventDefault(); e.stopPropagation(); au.muted = false; au.volume = Math.max(0, Math.min(1, au.volume + (e.key === 'ArrowUp' ? 0.05 : -0.05))); volSet(au.volume);
        const v = $('#qvol'); if (v) { v.value = Math.round(au.volume * 100); v.style.setProperty('--v', v.value + '%'); } syncMute(); return;
      }
    }
    if ((e.ctrlKey || e.metaKey) && !e.altKey && ['+', '=', '-', '_', '0'].includes(e.key)) { e.preventDefault(); e.stopPropagation(); if (e.key === '0') zoomReset(); else zoomBy(e.key === '-' || e.key === '_' ? 1 / 1.2 : 1.2, null); }
    else if (e.key === 'Escape') { if (document.fullscreenElement) { document.exitFullscreen(); e.preventDefault(); e.stopPropagation(); return; } e.preventDefault(); e.stopPropagation(); close(); }
    else if (e.key === ' ' && !av) { e.preventDefault(); e.stopPropagation(); close(); }
    else if (e.key === 'ArrowRight' || e.key === 'ArrowDown') { if (av) return; e.preventDefault(); e.stopPropagation(); show(Q.i + 1); }
    else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') { if (av) return; e.preventDefault(); e.stopPropagation(); show(Q.i - 1); }
    else if ((e.key === 'i' || e.key === 'I') && !e.ctrlKey && !e.metaKey && !e.altKey) { e.preventDefault(); e.stopPropagation(); toggleInfo(); }
    else if (e.key === 'Enter' || e.key === 'Delete' || e.key === 'F2' || e.key === 'Backspace') { e.stopPropagation(); }
  }, true);
})();
