/* Vault: create a volume (or a hidden one), change password, header backup. */
(() => {
  const XS = '<svg viewBox="0 0 24 24" class="qi" style="width:12px;height:12px"><path d="M6 6l12 12M18 6 6 18"/></svg>';
  const base = p => String(p).split(/[\\/]/).pop();
  const num = v => (v && /^\d+$/.test(v.trim())) ? +v.trim() : null;

  /* a row of keyfile chips with an Add button, editing `arr` in place */
  function chips(el, arr) {
    const draw = () => {
      el.innerHTML = arr.map((k, i) => `<span class="chip" title="${esc(k)}">${esc(base(k))}<button data-i="${i}" aria-label="Remove">${XS}</button></span>`).join('') + '<button class="btn flat" type="button">Add…</button>';
      el.querySelectorAll('.chip button').forEach(b => b.onclick = () => { arr.splice(+b.dataset.i, 1); draw(); });
      el.querySelector('.btn').onclick = async () => { const f = await T.dialog.open({ multiple: true, title: 'Keyfiles' }).catch(() => null); if (f) { arr.push(...[].concat(f)); draw(); } };
    };
    draw();
  }
  const note = (id, t, cls) => { const e = $(id); e.textContent = t; e.className = 'vr-note' + (cls ? ' ' + cls : ''); };
  const kindMsg = e => e.kind === 'BadPassword' ? 'Wrong password, PIM or keyfiles.' : errText(e);

  /* ---------- create ---------- */
  let C = null;
  const syncCreate = () => {
    const hidden = $('#vnHidden').checked;
    $('#vnOuter').style.display = hidden ? '' : 'none';
    $('#vnSizeLbl').textContent = hidden ? 'Size of the hidden volume' : 'Volume size';
    $('#vnPathLbl').textContent = hidden ? 'Existing volume file' : 'New volume file';
    $('#vnQuickRow').style.display = hidden ? 'none' : '';
    $('#vnHiddenNote').style.display = hidden ? '' : 'none';
    $('#vnPath').value = ''; C.path = '';
  };
  window.openVeraCreate = async function () {
    const ch = await call('vera_choices').catch(() => ({ algos: ['AES'], prfs: ['SHA-512'] }));
    C = { path: '', keys: [], okeys: [], busy: false };
    $('#vnAlgo').innerHTML = ch.algos.map(a => `<option>${esc(a)}</option>`).join('');
    $('#vnPrf').innerHTML = ch.prfs.map(a => `<option>${esc(a)}</option>`).join('');
    for (const id of ['#vnPw', '#vnPw2', '#vnPim', '#vnOPw', '#vnOPim', '#vnPath']) $(id).value = '';
    $('#vnSize').value = '100'; $('#vnUnit').value = 'MB'; $('#vnFs').value = 'exfat'; $('#vnHidden').checked = false; $('#vnQuick').checked = true;
    $('#vnProg').style.display = 'none'; note('#vnNote', '');
    chips($('#vnKeys'), C.keys); chips($('#vnOKeys'), C.okeys); syncCreate();
    $('#ovVeraNew').classList.add('show'); setTimeout(() => $('#vnPath').focus(), 40);
  };
  $('#vnHidden').onchange = () => syncCreate();
  $('#vnBrowse').onclick = async () => {
    try {
      const f = $('#vnHidden').checked ? await T.dialog.open({ multiple: false, title: 'Existing vault' }) : await T.dialog.save({ title: 'New vault', defaultPath: 'volume.hc' });
      if (f) { C.path = f; $('#vnPath').value = f; }
    } catch (e) { fail(e); }
  };
  const closeCreate = () => { $('#ovVeraNew').classList.remove('show'); for (const id of ['#vnPw', '#vnPw2', '#vnOPw']) $(id).value = ''; C = null; };
  $('#vnCancel').onclick = () => { if (!C?.busy) closeCreate(); };
  $('#vnOk').onclick = async () => {
    if (!C || C.busy) return;
    const hidden = $('#vnHidden').checked, pw = $('#vnPw').value;
    if (!C.path) return note('#vnNote', hidden ? 'Choose the existing volume file.' : 'Choose where to save the new volume.');
    if (!pw) return note('#vnNote', 'Enter a password.');
    if (pw !== $('#vnPw2').value) return note('#vnNote', 'The two passwords do not match.');
    if (pw.length < 8 && !C.keys.length) return note('#vnNote', 'Use at least 8 characters, or add a keyfile.');
    const n = +$('#vnSize').value, size = Math.round(n * ({ MB: 1 << 20, GB: 1 << 30 }[$('#vnUnit').value]));
    if (!(n > 0)) return note('#vnNote', 'Enter a size.');
    if (hidden && !$('#vnOPw').value) return note('#vnNote', 'Enter the password of the existing (outer) volume.');
    const req = { path: C.path, size, algo: $('#vnAlgo').value, prf: $('#vnPrf').value, password: pw, pim: num($('#vnPim').value), keyfiles: C.keys, fs: $('#vnFs').value, quick: $('#vnQuick').checked, label: null };
    if (hidden) Object.assign(req, { outer_password: $('#vnOPw').value, outer_pim: num($('#vnOPim').value), outer_keyfiles: C.okeys });
    C.busy = true; $('#vnOk').disabled = true; $('#vnProg').style.display = ''; $('#vnBar').style.width = '0%';
    note('#vnNote', 'Creating… this can take a while for a big volume.', 'busy');
    try {
      await call('vera_create', { req });
      const path = C.path; closeCreate();
      S.locs = await call('list_locations'); renderAll(); toast('Volume created. Open it with its password.'); openVera(path);
    } catch (e) { if (C) { C.busy = false; $('#vnProg').style.display = 'none'; note('#vnNote', kindMsg(e)); } }
    finally { $('#vnOk').disabled = false; }
  };
  T.event.listen('vera:progress', e => { const d = e.payload || {}; if (C && C.busy && d.path === C.path) $('#vnBar').style.width = d.pct + '%'; });

  /* ---------- change password / header backup ---------- */
  let M = null;
  window.openVeraManage = async function (path) {
    const ch = await call('vera_choices').catch(() => ({ prfs: ['SHA-512'] }));
    M = { path, okeys: [], nkeys: [] };
    $('#vmFile').textContent = path; $('#vmFile').title = path;
    $('#vmPrf').innerHTML = '<option value="">Keep the current hash</option>' + ch.prfs.map(a => `<option>${esc(a)}</option>`).join('');
    for (const id of ['#vmOld', '#vmOldPim', '#vmNew', '#vmNew2', '#vmNewPim']) $(id).value = '';
    chips($('#vmOKeys'), M.okeys); chips($('#vmNKeys'), M.nkeys); note('#vmNote', '');
    $('#ovVeraMgr').classList.add('show'); setTimeout(() => $('#vmOld').focus(), 40);
  };
  const closeMgr = () => { $('#ovVeraMgr').classList.remove('show'); for (const id of ['#vmOld', '#vmNew', '#vmNew2']) $(id).value = ''; M = null; };
  $('#vmClose').onclick = closeMgr;
  const oldArgs = () => ({ password: $('#vmOld').value, pim: num($('#vmOldPim').value), keyfiles: M.okeys });
  $('#vmChange').onclick = async () => {
    if (!M) return;
    if (!$('#vmNew').value && !M.nkeys.length) return note('#vmNote', 'Enter the new password (or add a keyfile).');
    if ($('#vmNew').value !== $('#vmNew2').value) return note('#vmNote', 'The two new passwords do not match.');
    note('#vmNote', 'Changing… (a few seconds)', 'busy');
    try {
      const o = oldArgs();
      await call('vera_change_password', { path: M.path, oldPassword: o.password, oldPim: o.pim, oldKeyfiles: o.keyfiles, newPassword: $('#vmNew').value, newPim: num($('#vmNewPim').value), newKeyfiles: M.nkeys, newPrf: $('#vmPrf').value || null });
      closeMgr(); toast('Password changed. Use the new one from now on.');
    } catch (e) { note('#vmNote', kindMsg(e)); }
  };
  $('#vmBackup').onclick = async () => {
    try {
      const f = await T.dialog.save({ title: 'Save header backup', defaultPath: base(M.path) + '.header-backup' });
      if (f) { await call('vera_backup_header', { path: M.path, dest: f }); note('#vmNote', 'Header backup saved. Keep it somewhere safe, away from the volume.', 'ok'); }
    } catch (e) { note('#vmNote', kindMsg(e)); }
  };
  $('#vmRestore').onclick = async () => {
    try {
      const f = await T.dialog.open({ multiple: false, title: 'Header backup file' }); if (!f) return;
      const o = oldArgs();
      await call('vera_restore_header', { path: M.path, src: f, password: o.password, pim: o.pim, keyfiles: o.keyfiles });
      note('#vmNote', 'Header restored. The volume now opens with the password that backup was made with.', 'ok');
    } catch (e) { note('#vmNote', kindMsg(e)); }
  };
  $('#vmMakeKey').onclick = async () => {
    try {
      const f = await T.dialog.save({ title: 'Save new keyfile', defaultPath: 'keyfile.key' }); if (!f) return;
      await call('vera_make_keyfile', { path: f, len: 64 });
      M.nkeys.push(f); chips($('#vmNKeys'), M.nkeys);
      note('#vmNote', 'Keyfile saved and added to the new keyfiles. Keep a copy: without it the volume cannot be opened.', 'ok');
    } catch (e) { note('#vmNote', kindMsg(e)); }
  };
  $('#vmBench').onclick = async () => {
    $('#vmBench').disabled = true; $('#vmBenchOut').textContent = 'Measuring…';
    try {
      const r = await call('vera_benchmark');
      $('#vmBenchOut').textContent = 'Encryption speed\n' + r.ciphers.map(c => `  ${c.name}: ${c.mb_per_s} MB/s`).join('\n') + '\nTime to unlock (default password strength)\n' + r.hashes.map(h => `  ${h.name}: about ${(h.unlock_ms / 1000).toFixed(1)} s`).join('\n');
    } catch (e) { $('#vmBenchOut').textContent = errText(e); }
    $('#vmBench').disabled = false;
  };
  $('#vmRepair').onclick = async () => {
    try {
      const o = oldArgs();
      await call('vera_repair_header', { path: M.path, password: o.password, pim: o.pim, keyfiles: o.keyfiles });
      note('#vmNote', 'Main header repaired from the copy at the end of the volume.', 'ok');
    } catch (e) { note('#vmNote', kindMsg(e)); }
  };
})();
