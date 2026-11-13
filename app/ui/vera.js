/* Opening a vault: file, password, PIM, keyfiles. The password is sent to the app once and not kept here. */
(() => {
  const EYE = '<svg viewBox="0 0 24 24" class="qi"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/></svg>';
  const XS = '<svg viewBox="0 0 24 24" class="qi" style="width:12px;height:12px"><path d="M6 6l12 12M18 6 6 18"/></svg>';
  let V = null; // { path, keys: [], busy }
  const baseName = p => String(p).split(/[\\/]/).pop();

  function drawKeys() {
    $('#vrKeys').innerHTML = V.keys.map((k, i) => `<span class="chip" title="${esc(k)}">${esc(baseName(k))}<button data-i="${i}" aria-label="Remove">${XS}</button></span>`).join('') + '<button class="btn flat" id="vrAddKey" type="button">Add…</button>';
    $$('#vrKeys .chip button').forEach(b => b.onclick = () => { V.keys.splice(+b.dataset.i, 1); drawKeys(); });
    $('#vrAddKey').onclick = async () => {
      const f = await T.dialog.open({ multiple: true, title: 'Keyfiles' }).catch(() => null);
      if (f) { V.keys.push(...[].concat(f)); drawKeys(); }
    };
  }

  window.openVera = function (path) {
    V = { path, keys: [], busy: false };
    $('#vrFile').textContent = path; $('#vrFile').title = path;
    $('#vrPw').value = ''; $('#vrPw').type = 'password'; $('#vrPim').value = ''; $('#vrRo').checked = false; $('#vrTc').checked = false; $('#vrProt').checked = false; $('#vrProtBox').style.display = 'none'; $('#vrHPw').value = ''; $('#vrHPim').value = '';
    $('#vrNote').textContent = ''; $('#vrNote').className = 'vr-note'; $('#vrEye').innerHTML = EYE;
    drawKeys(); $('#ovVera').classList.add('show'); setTimeout(() => $('#vrPw').focus(), 40);
  };

  window.addVeraVolume = async function () {
    try {
      const f = await T.dialog.open({ multiple: false, title: 'Open a vault (container file)' });
      if (f) { await call('vera_add', { path: f }); S.locs = await call('list_locations'); renderAll(); openVera(f); }
    } catch (e) { fail(e); }
  };

  const close = () => { $('#ovVera').classList.remove('show'); if (V) V.busy = false; $('#vrPw').value = ''; V = null; };
  async function submit() {
    if (!V || V.busy) return;
    const pim = $('#vrPim').value.trim();
    if (pim && !/^\d+$/.test(pim)) { $('#vrNote').textContent = 'PIM must be a number'; return; }
    V.busy = true; $('#vrOk').disabled = true;
    $('#vrNote').className = 'vr-note busy'; $('#vrNote').textContent = 'Unlocking… this takes a few seconds.';
    const path = V.path;
    try {
      const what = await call('vera_open', { path, password: $('#vrPw').value, pim: pim ? +pim : null, keyfiles: V.keys, writable: !$('#vrRo').checked, protectPassword: $('#vrProt').checked ? $('#vrHPw').value : null, protectPim: $('#vrProt').checked && /^\d+$/.test($('#vrHPim').value.trim()) ? +$('#vrHPim').value.trim() : null, truecrypt: $('#vrTc').checked });
      $('#vrPw').value = ''; close();
      S.locs = await call('list_locations'); const id = 'vera:' + path;
      await go(id, []); toast(`Opened (${what})`);
    } catch (e) {
      V.busy = false;
      $('#vrNote').className = 'vr-note'; $('#vrNote').textContent = e.kind === 'BadPassword' ? 'Wrong password, PIM or keyfiles (or this is not a vault).' : errText(e);
    } finally { $('#vrOk').disabled = false; }
  }
  $('#vrOk').onclick = submit; $('#vrCancel').onclick = close;
  $('#vrManage').onclick = () => { const p = V?.path; close(); if (p) window.openVeraManage?.(p); };
  $('#vrPw').onkeydown = e => { if (e.key === 'Enter') submit(); if (e.key === 'Escape') close(); };
  $('#vrProt').onchange = () => { $('#vrProtBox').style.display = $('#vrProt').checked ? '' : 'none'; };
  $('#vrEye').onclick = () => { const i = $('#vrPw'); i.type = i.type === 'password' ? 'text' : 'password'; };
})();
