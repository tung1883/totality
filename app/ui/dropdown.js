/* Dropdowns that match the rest of the UI. Every <select class="text"> (also ones added later) is hidden and
   replaced by a flat button + the same solid popup the context menus use. The <select> stays in the page and
   stays the source of truth, so code that reads .value, rebuilds its options or listens to "change" is unchanged. */
(() => {
  const CHECK = '<svg class="ico" viewBox="0 0 24 24"><path d="M5 12l5 5 9-10"/></svg>';
  const CHEV = '<svg class="ico" viewBox="0 0 24 24"><path d="M5 9l7 7 7-7"/></svg>';
  const esc = s => String(s).replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
  let openDd = null;

  function closeMenu() {
    if (!openDd) return;
    openDd.menu.remove();
    openDd.trig.classList.remove('open');
    document.removeEventListener('mousedown', openDd.away, true);
    window.removeEventListener('resize', closeMenu);
    window.removeEventListener('blur', closeMenu);
    document.removeEventListener('scroll', openDd.scroll, true);
    openDd = null;
  }

  function enhance(sel) {
    if (sel.dataset.dd) return;
    sel.dataset.dd = '1';
    const wrap = document.createElement('div');
    wrap.className = 'dd';
    if (sel.style.cssText) wrap.style.cssText = sel.style.cssText;
    const trig = document.createElement('button');
    trig.type = 'button';
    trig.className = 'trig';
    sel.before(wrap);
    wrap.append(trig, sel);
    sel.style.display = 'none';

    const label = () => {
      const o = sel.options[sel.selectedIndex];
      trig.innerHTML = `<span>${o ? esc(o.textContent) : ''}</span>${CHEV}`;
      trig.disabled = sel.disabled;
    };
    // programmatic `sel.value = x` must update the button too
    const d = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value');
    Object.defineProperty(sel, 'value', { get() { return d.get.call(sel); }, set(v) { d.set.call(sel, v); label(); } });
    new MutationObserver(label).observe(sel, { childList: true, subtree: true, attributes: true, attributeFilter: ['disabled', 'selected'] });
    sel.addEventListener('change', label);
    label();

    function open() {
      if (sel.disabled) return;
      if (openDd && openDd.trig === trig) { closeMenu(); return; }
      closeMenu();
      const menu = document.createElement('div');
      menu.className = 'ddmenu';
      const items = [...sel.options];
      menu.innerHTML = items.map((o, i) => `<div class="opt${o.selected ? ' sel' : ''}${o.disabled ? ' dis' : ''}" data-i="${i}"><span class="ck">${o.selected ? CHECK : ''}</span><span class="t">${esc(o.textContent)}</span></div>`).join('') || '<div class="opt dis"><span class="ck"></span>Nothing to choose</div>';
      document.body.append(menu);
      const r = trig.getBoundingClientRect();
      menu.style.minWidth = r.width + 'px';
      const h = Math.min(menu.scrollHeight, 320);
      const below = innerHeight - r.bottom - 8, above = r.top - 8;
      const up = below < h && above > below;
      menu.style.maxHeight = Math.max(120, Math.min(320, up ? above : below)) + 'px';
      menu.style.left = Math.max(8, Math.min(r.left, innerWidth - menu.offsetWidth - 8)) + 'px';
      menu.style.top = up ? Math.max(8, r.top - 4 - menu.offsetHeight) + 'px' : r.bottom + 4 + 'px';
      trig.classList.add('open');
      const pick = i => {
        const o = items[i];
        if (!o || o.disabled) return;
        closeMenu();
        if (sel.selectedIndex !== i) { sel.selectedIndex = i; label(); sel.dispatchEvent(new Event('change', { bubbles: true })); }
        trig.focus();
      };
      menu.onmousedown = e => { e.preventDefault(); const row = e.target.closest('.opt'); if (row && row.dataset.i != null) pick(+row.dataset.i); };
      const away = e => { if (!menu.contains(e.target) && !trig.contains(e.target)) closeMenu(); };
      const scroll = e => { if (!menu.contains(e.target)) closeMenu(); };
      document.addEventListener('mousedown', away, true);
      document.addEventListener('scroll', scroll, true);
      window.addEventListener('resize', closeMenu);
      window.addEventListener('blur', closeMenu);
      openDd = { menu, trig, away, scroll, pick, items };
      menu.querySelector('.sel')?.scrollIntoView({ block: 'nearest' });
    }

    trig.onclick = open;
    trig.onkeydown = e => {
      const k = e.key;
      if (openDd && openDd.trig === trig) {
        const rows = [...openDd.menu.querySelectorAll('.opt[data-i]')].filter(r => !openDd.items[+r.dataset.i].disabled);
        const cur = rows.findIndex(r => r.classList.contains('hot'));
        const move = n => { rows.forEach(r => r.classList.remove('hot')); const r = rows[(cur + n + rows.length) % rows.length]; if (r) { r.classList.add('hot'); r.scrollIntoView({ block: 'nearest' }); } };
        if (k === 'ArrowDown') { e.preventDefault(); move(1); }
        else if (k === 'ArrowUp') { e.preventDefault(); move(-1); }
        else if (k === 'Enter' || k === ' ') { e.preventDefault(); const r = rows[cur]; if (r) openDd.pick(+r.dataset.i); else closeMenu(); }
        else if (k === 'Escape') { e.preventDefault(); e.stopPropagation(); closeMenu(); }
        else if (k === 'Tab') closeMenu();
      } else if (k === 'ArrowDown' || k === 'ArrowUp' || k === 'Enter' || k === ' ') { e.preventDefault(); open(); }
    };
  }

  const scan = root => (root.matches?.('select.text') ? [root] : []).concat([...(root.querySelectorAll?.('select.text') || [])]).forEach(enhance);
  scan(document);
  new MutationObserver(ms => ms.forEach(m => m.addedNodes.forEach(n => n.nodeType === 1 && scan(n)))).observe(document.body, { childList: true, subtree: true });
})();
