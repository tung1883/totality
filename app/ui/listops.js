/* Plain list logic (no DOM): folder sorting and grouping, grouping search hits by folder, folding a long path.
   Loaded before app.js (window.LO) and by the tests (tools/test-ui.ps1). */
(function (root) {
  const cmpText = (a, b) => { const x = a.toLowerCase(), y = b.toLowerCase(); return x < y ? -1 : x > y ? 1 : 0; };

  /* sort = { key: 'name' | 'date' | 'type' | 'size', desc, foldersFirst }. Folders stay on top in both directions;
     equal items are ordered by name. `kindOf` gives the Type column's text. */
  function comparator(sort, kindOf) {
    const by = { name: () => 0, date: (a, b) => a.mtime - b.mtime, size: (a, b) => a.size - b.size, type: (a, b) => cmpText(kindOf(a), kindOf(b)) }[sort.key] || (() => 0);
    return (a, b) => {
      if (sort.foldersFirst && a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
      return (by(a, b) || cmpText(a.name, b.name)) * (sort.desc ? -1 : 1);
    };
  }

  const MB = 1024 * 1024;
  /* [rank, title] of the group an item falls in */
  function bucketOf(e, group, now, kindOf) {
    if (group === 'type') return [e.is_dir ? 0 : 1, kindOf(e)];
    if (group === 'letter') return [0, (Array.from(e.name)[0] || '').toUpperCase()];
    if (group === 'size') return e.is_dir ? [0, 'Folders'] : e.size < MB ? [1, 'Small (under 1 MB)'] : e.size < 100 * MB ? [2, 'Medium (1–100 MB)'] : [3, 'Large (over 100 MB)'];
    if (!e.mtime) return [5, 'No date'];
    const t = new Date(e.mtime * 1000), n = new Date(now), today = new Date(n.getFullYear(), n.getMonth(), n.getDate());
    const weekAgo = new Date(n.getFullYear(), n.getMonth(), n.getDate() - 6);
    if (t >= today) return [0, 'Today'];
    if (t >= weekAgo) return [1, 'Last 7 days'];
    if (t.getFullYear() === n.getFullYear()) return t.getMonth() === n.getMonth() ? [2, 'Earlier this month'] : [3, 'Earlier this year'];
    return [4, 'Last year or older'];
  }

  /* `sorted` entries split into [{ title, items }]; items keep their order. No group: one part with a null title.
     Groups run newest first by date, smallest first by size and A-Z otherwise, and turn round when the sort on the
     same thing does. */
  function groupEntries(sorted, group, sort, now, kindOf) {
    if (!group) return [{ title: null, items: sorted }];
    const map = new Map();
    for (const e of sorted) {
      const [rank, title] = bucketOf(e, group, now, kindOf);
      if (!map.has(title)) map.set(title, { rank, title, items: [] });
      map.get(title).items.push(e);
    }
    const flip = group === 'date' ? sort.key === 'date' && !sort.desc : sort.desc && sort.key === (group === 'letter' ? 'name' : group);
    return [...map.values()].sort((a, b) => (a.rank - b.rank || cmpText(a.title, b.title)) * (flip ? -1 : 1)).map(({ title, items }) => ({ title, items }));
  }

  /* search hits as one delete request per folder, deepest folders first (so a selected item inside a selected folder
     goes before the folder does). Launcher rows (apps, settings) are not files and are left out. */
  function groupByFolder(hits) {
    const map = new Map();
    for (const h of hits) {
      if (!h || h.launch) continue;
      const path = h.path.split('/').slice(0, -1), key = h.location + '|' + path.join('/');
      if (!map.has(key)) map.set(key, { location: h.location, path, names: [], hits: [] });
      const g = map.get(key); g.names.push(h.name); g.hits.push(h);
    }
    return [...map.values()].sort((a, b) => b.path.length - a.path.length);
  }

  /* breadcrumbs with `count` middle folders folded into one "…" entry; the first two (Disks, the disk) and the last
     (the current folder) always stay */
  function foldPath(parts, count) {
    const k = Math.min(count, parts.length - 3);
    if (k <= 0) return parts;
    return [...parts.slice(0, 2), { label: '…', hidden: parts.slice(2, 2 + k) }, ...parts.slice(2 + k)];
  }

  const api = { comparator, bucketOf, groupEntries, groupByFolder, foldPath };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else root.LO = api;
})(typeof window !== 'undefined' ? window : globalThis);
