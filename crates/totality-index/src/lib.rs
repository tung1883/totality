//! In-memory file-name index of one APFS volume, for instant search (Everything-style).
//!
//! Items live in flat arrays (parent id, flags, size, mtime, name offsets) with one blob of names and one of
//! case/normalisation-folded names, so a million files cost roughly 100 MB. Item 0 is the volume root.
//! A parent always has a lower id than its children, which keeps deletes and saves single passes.
use totality_core::checksum::fold_name;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::Path;

mod query;
pub use query::Query;
#[cfg(test)]
use query::days_from_civil;

pub const ROOT: u32 = 0;
const NONE: u32 = u32::MAX;
const DIR: u8 = 1;
const DEAD: u8 = 2;
/// file attributes the index keeps (for `attrib:`)
pub const ATTR_HIDDEN: u8 = 4;
pub const ATTR_SYSTEM: u8 = 8;
pub const ATTR_READONLY: u8 = 16;
const ATTR_MASK: u8 = ATTR_HIDDEN | ATTR_SYSTEM | ATTR_READONLY;
/// set on the root item of a saved index whose folders carry the total size of what is below them
const AGG: u8 = 32;
const MAGIC: &[u8; 8] = b"BLKIDX1\0";

/// One entry of a folder, as the volume reports it.
#[derive(Clone, Debug)]
pub struct Child {
    pub ino: u64,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
    /// lower is better: the relevance score (how the words match the name, then recency, depth, length), see `query.rs`
    pub rank: u64,
}

/// What a search is ordered by. `Rank` is the relevance order (match quality, files before folders, short names).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortKey {
    #[default]
    Rank,
    Name,
    Path,
    Size,
    Date,
    Ext,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SortSpec {
    pub key: SortKey,
    pub desc: bool,
}

impl SortSpec {
    /// `rank` (default) | `name` | `path` | `size` | `date` | `ext`; unknown names mean rank.
    pub fn parse(key: &str, desc: bool) -> SortSpec {
        let key = match key.to_ascii_lowercase().as_str() {
            "name" => SortKey::Name,
            "path" => SortKey::Path,
            "size" => SortKey::Size,
            "date" => SortKey::Date,
            "ext" => SortKey::Ext,
            _ => SortKey::Rank,
        };
        SortSpec { key, desc }
    }

    /// Order two hits (from different indexes) the way [`Index::search_sorted`] orders one index.
    pub fn cmp_hits(&self, a: &Hit, b: &Hit) -> Ordering {
        let o = match self.key {
            SortKey::Rank => Ordering::Equal,
            SortKey::Name => fold(&a.name).cmp(&fold(&b.name)),
            SortKey::Path => fold(&a.path).cmp(&fold(&b.path)),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Date => a.mtime.cmp(&b.mtime),
            SortKey::Ext => ext_of(&fold(&a.name)).cmp(ext_of(&fold(&b.name))).then_with(|| fold(&a.name).cmp(&fold(&b.name))),
        };
        (if self.desc { o.reverse() } else { o }).then(a.rank.cmp(&b.rank)).then_with(|| a.path.cmp(&b.path))
    }
}

/// `total` counts every match; `hits` holds only the first `limit` in the requested order.
#[derive(Clone, Debug, Default)]
pub struct SearchResult {
    pub total: usize,
    pub hits: Vec<Hit>,
    /// the query text itself is wrong (a bad regular expression, size, date ...): nothing was searched
    pub error: Option<String>,
}

/// Text after the last dot of a (folded) name; empty when there is none.
fn ext_of(name: &str) -> &str {
    name.rfind('.').map_or("", |i| &name[i + 1..])
}

/// Sizes as 4 bytes per item. Anything of 4 GiB - 1 or more keeps its real value in a small side table (a few
/// thousand entries on a drive: big files and big folder totals), so the common case costs half of a `u64`.
#[derive(Default, Clone)]
struct Sizes {
    small: Vec<u32>,
    big: HashMap<u32, u64>,
}

const BIG: u32 = u32::MAX;

impl Sizes {
    fn push(&mut self, v: u64) {
        if v >= BIG as u64 {
            self.big.insert(self.small.len() as u32, v);
            self.small.push(BIG);
        } else {
            self.small.push(v as u32);
        }
    }
    #[inline]
    fn get(&self, i: usize) -> u64 {
        let s = self.small[i];
        if s == BIG {
            self.big.get(&(i as u32)).copied().unwrap_or(0)
        } else {
            s as u64
        }
    }
    fn set(&mut self, i: usize, v: u64) {
        if v >= BIG as u64 {
            self.big.insert(i as u32, v);
            self.small[i] = BIG;
        } else {
            if self.small[i] == BIG {
                self.big.remove(&(i as u32));
            }
            self.small[i] = v as u32;
        }
    }
    fn bytes(&self) -> usize {
        self.small.capacity() * 4 + self.big.len() * 48
    }
}

/// Modification times as 4 bytes (seconds since 1970, kept between 1970 and 2106: older or newer dates, which only
/// come from broken clocks, are clamped).
#[derive(Default, Clone)]
struct Mtimes(Vec<u32>);

impl Mtimes {
    fn push(&mut self, v: i64) {
        self.0.push(v.clamp(0, u32::MAX as i64) as u32);
    }
    #[inline]
    fn get(&self, i: usize) -> i64 {
        self.0[i] as i64
    }
    fn set(&mut self, i: usize, v: i64) {
        self.0[i] = v.clamp(0, u32::MAX as i64) as u32;
    }
}

#[derive(Default, Clone)]
pub struct Index {
    pub uuid: String,
    /// container xid the index was built (or last patched) at
    pub xid: u64,
    pub built_at: i64,
    parent: Vec<u32>,
    flags: Vec<u8>,
    size: Sizes,
    mtime: Mtimes,
    name_off: Vec<u32>,
    names: String,
    fold_off: Vec<u32>,
    folded: String,
    dead: usize,
    /// newest child of each folder, and the next-older sibling of each item (`NONE` ends a list): children of a
    /// folder are found without scanning the whole index, which keeps live updates cheap
    first_child: Vec<u32>,
    next_sib: Vec<u32>,
    /// folders hold the total size of the files below them (see `compute_folder_sizes`) and live updates keep it so
    agg: bool,
    /// folded name -> id of the children of big folders touched by live updates (see `insert`); dropped by
    /// `drop_child_cache`, never saved
    child_cache: HashMap<u32, HashMap<String, u32>>,
}

/// A name the way it is matched: normalised, no case, no accents (`cafe` finds `Café`).
pub(crate) fn fold(s: &str) -> String {
    let f = fold_name(s, true);
    if f.is_ascii() {
        f
    } else {
        f.chars().filter(|&c| !query::is_mark(c)).collect()
    }
}

/// Folded, but with the accents kept (for `diacritics:`).
pub(crate) fn fold_keep(s: &str) -> String {
    fold_name(s, true)
}

impl Index {
    pub fn new(uuid: impl Into<String>, xid: u64) -> Self {
        let mut i = Index { uuid: uuid.into(), xid, ..Default::default() };
        i.push(NONE, "", true, 0, 0);
        i
    }

    fn push(&mut self, parent: u32, name: &str, is_dir: bool, size: u64, mtime: i64) -> u32 {
        self.push_a(parent, name, is_dir, size, mtime, 0)
    }

    fn push_a(&mut self, parent: u32, name: &str, is_dir: bool, size: u64, mtime: i64, attrs: u8) -> u32 {
        let id = self.parent.len() as u32;
        self.parent.push(parent);
        self.flags.push((if is_dir { DIR } else { 0 }) | (attrs & ATTR_MASK));
        let size = if is_dir && self.agg { 0 } else { size }; // a new folder is empty: what goes in adds to it
        self.size.push(size);
        self.mtime.push(mtime);
        self.name_off.push(self.names.len() as u32);
        self.names.push_str(name);
        self.fold_off.push(self.folded.len() as u32);
        let f = fold(name);
        if parent != NONE {
            if let Some(m) = self.child_cache.get_mut(&parent) {
                m.insert(f.clone(), id);
            }
        }
        if f.contains('\0') {
            self.folded.push_str(&f.replace('\0', "\u{fffd}"));
        } else {
            self.folded.push_str(&f);
        }
        self.folded.push('\0'); // separator: a substring scan over the blob never straddles two names
        self.first_child.push(NONE);
        self.next_sib.push(NONE);
        if parent != NONE {
            self.next_sib[id as usize] = self.first_child[parent as usize];
            self.first_child[parent as usize] = id;
            if self.agg && size > 0 {
                self.bubble(parent, size, 0);
            }
        }
        id
    }

    pub fn add(&mut self, parent: u32, name: &str, is_dir: bool, size: u64, mtime: i64) -> u32 {
        self.push(parent, name, is_dir, size, mtime)
    }

    /// [`add`](Self::add) with file attributes ([`ATTR_HIDDEN`] | [`ATTR_SYSTEM`] | [`ATTR_READONLY`]).
    pub fn add_attrs(&mut self, parent: u32, name: &str, is_dir: bool, size: u64, mtime: i64, attrs: u8) -> u32 {
        self.push_a(parent, name, is_dir, size, mtime, attrs)
    }

    /// Add `add` and take away `sub` bytes on every folder from `p` up (at most 64 levels).
    fn bubble(&mut self, mut p: u32, add: u64, sub: u64) {
        let mut depth = 0;
        while p != NONE && depth < 64 {
            let cur = self.size.get(p as usize);
            self.size.set(p as usize, cur.saturating_add(add).saturating_sub(sub));
            p = self.parent[p as usize];
            depth += 1;
        }
    }

    /// Give every folder the total size of the files below it, in one pass from the last item to the first
    /// (children always have higher ids than their folder). Live updates keep the totals current afterwards.
    pub fn compute_folder_sizes(&mut self) {
        for i in 0..self.parent.len() {
            if self.flags[i] & DIR != 0 {
                self.size.set(i, 0);
            }
        }
        for i in (1..self.parent.len()).rev() {
            if self.alive(i) {
                let p = self.parent[i] as usize;
                self.size.set(p, self.size.get(p).saturating_add(self.size.get(i)));
            }
        }
        self.agg = true;
    }

    /// Do folders carry the total size of what is below them?
    pub fn has_folder_sizes(&self) -> bool {
        self.agg
    }

    pub fn set_attrs(&mut self, id: u32, attrs: u8) {
        if id != ROOT {
            let f = &mut self.flags[id as usize];
            *f = (*f & !ATTR_MASK) | (attrs & ATTR_MASK);
        }
    }

    /// The attribute bits of an item.
    pub fn attrs(&self, id: u32) -> u8 {
        self.flags[id as usize] & ATTR_MASK
    }

    /// Bytes the index holds in memory (arrays and name blobs, by capacity; the lookup tables of live updates included).
    pub fn memory_bytes(&self) -> usize {
        use std::mem::size_of;
        self.parent.capacity() * size_of::<u32>()
            + self.flags.capacity()
            + self.size.bytes()
            + self.mtime.0.capacity() * size_of::<u32>()
            + (self.name_off.capacity() + self.fold_off.capacity() + self.first_child.capacity() + self.next_sib.capacity()) * size_of::<u32>()
            + self.names.capacity()
            + self.folded.capacity()
            + self.child_cache.values().map(|m| m.len() * 48).sum::<usize>()
    }

    /// (items, bytes of names, bytes of folded names): what a rescan of the same drive will roughly need.
    pub fn capacity_hint(&self) -> (usize, usize, usize) {
        (self.parent.len(), self.names.len(), self.folded.len())
    }

    /// Reserve room for about this many items and name bytes (see [`capacity_hint`](Self::capacity_hint)), with a
    /// little headroom for what appeared since.
    pub fn reserve(&mut self, hint: (usize, usize, usize)) {
        let (n, names, folded) = (hint.0 + hint.0 / 50 + 1024, hint.1 + hint.1 / 50 + 4096, hint.2 + hint.2 / 50 + 4096);
        self.parent.reserve(n);
        self.flags.reserve(n);
        self.size.small.reserve(n);
        self.mtime.0.reserve(n);
        self.name_off.reserve(n);
        self.fold_off.reserve(n);
        self.first_child.reserve(n);
        self.next_sib.reserve(n);
        self.names.reserve(names);
        self.folded.reserve(folded);
    }

    /// Give back the spare capacity the arrays and blobs grew while the index was built (doubling can leave a third
    /// of each unused). Call it once after a full scan; later inserts just grow again.
    pub fn shrink(&mut self) {
        // `shrink_to_fit` shrinks in place and the Windows heap keeps those pages committed; copying into an exactly
        // sized buffer frees the big old block, which really goes back to the OS. One array at a time keeps the peak low.
        fn tight<T: Clone>(v: &mut Vec<T>) {
            if v.capacity() > v.len() + v.len() / 16 {
                *v = v.as_slice().to_vec();
            }
        }
        fn tight_str(s: &mut String) {
            if s.capacity() > s.len() + s.len() / 16 {
                *s = String::from(s.as_str());
            }
        }
        tight(&mut self.parent);
        tight(&mut self.flags);
        tight(&mut self.size.small);
        tight(&mut self.mtime.0);
        tight(&mut self.name_off);
        tight(&mut self.fold_off);
        tight(&mut self.first_child);
        tight(&mut self.next_sib);
        tight_str(&mut self.names);
        tight_str(&mut self.folded);
    }

    /// Live items, not counting the root.
    pub fn count(&self) -> usize {
        self.parent.len() - 1 - self.dead
    }

    pub fn name(&self, id: u32) -> &str {
        let i = id as usize;
        let end = self.name_off.get(i + 1).map_or(self.names.len(), |&o| o as usize);
        &self.names[self.name_off[i] as usize..end]
    }

    fn folded_name(&self, i: usize) -> &str {
        let end = self.fold_off.get(i + 1).map_or(self.folded.len(), |&o| o as usize) - 1; // without the separator
        &self.folded[self.fold_off[i] as usize..end]
    }

    fn alive(&self, i: usize) -> bool {
        self.flags[i] & DEAD == 0
    }

    pub fn is_dir(&self, id: u32) -> bool {
        self.flags[id as usize] & DIR != 0
    }

    pub fn path(&self, id: u32) -> String {
        let mut parts = Vec::new();
        let mut cur = id;
        while cur != ROOT && cur != NONE {
            parts.push(self.name(cur));
            cur = self.parent[cur as usize];
        }
        parts.reverse();
        parts.join("/")
    }

    // -- building --------------------------------------------------------------------------------------
    /// Walk the folder `root_ino` (children first reported by `children`) into a new index whose root stands
    /// for that folder. `progress` gets the running item count about every thousand items.
    pub fn walk<E>(
        uuid: &str,
        xid: u64,
        root_ino: u64,
        mut children: impl FnMut(u64) -> Result<Vec<Child>, E>,
        mut progress: impl FnMut(usize),
    ) -> Result<Index, E> {
        let mut idx = Index::new(uuid, xid);
        idx.built_at = now();
        let mut stack = vec![(root_ino, ROOT)];
        while let Some((ino, parent)) = stack.pop() {
            for c in children(ino)? {
                let id = idx.push(parent, &c.name, c.is_dir, c.size, c.mtime);
                if c.is_dir {
                    stack.push((c.ino, id));
                }
                if id % 1024 == 0 {
                    progress(id as usize);
                }
            }
        }
        progress(idx.count());
        Ok(idx)
    }

    /// A standalone copy of everything below `id` (not `id` itself), shaped like a walked folder fragment so it
    /// can be reattached elsewhere with [`graft`](Self::graft) or [`merge`](Self::merge). Lets a rescan carry
    /// an unchanged subtree over from the previous scan instead of reading it from disk again.
    pub fn extract(&self, id: u32) -> Index {
        let mut frag = Index::new(self.uuid.clone(), self.xid);
        let mut map: HashMap<u32, u32> = HashMap::new();
        map.insert(id, ROOT);
        let mut stack = vec![id];
        while let Some(p) = stack.pop() {
            let np = map[&p];
            for c in self.children(p) {
                let nc = frag.push_a(np, self.name(c), self.is_dir(c), self.size.get(c as usize), self.mtime.get(c as usize), self.flags[c as usize] & ATTR_MASK);
                map.insert(c, nc);
                if self.is_dir(c) {
                    stack.push(c);
                }
            }
        }
        frag
    }

    /// Attach every item of `frag` (a walked folder) below `parent`.
    pub fn graft(&mut self, parent: u32, frag: &Index) {
        let mut map = vec![NONE; frag.parent.len()];
        map[0] = parent;
        for i in 1..frag.parent.len() {
            if !frag.alive(i) {
                continue;
            }
            let p = map[frag.parent[i] as usize];
            if p == NONE {
                continue;
            }
            map[i] = self.push_a(p, frag.name(i as u32), frag.is_dir(i as u32), frag.size.get(i), frag.mtime.get(i), frag.flags[i]);
        }
    }

    /// Live children of a folder, newest first.
    fn children(&self, id: u32) -> impl Iterator<Item = u32> + '_ {
        let mut cur = self.first_child[id as usize];
        std::iter::from_fn(move || {
            while cur != NONE {
                let c = cur;
                cur = self.next_sib[c as usize];
                if self.alive(c as usize) {
                    return Some(c);
                }
            }
            None
        })
    }

    /// The live child of `parent` called `name` (exact match first, else the same name ignoring case).
    pub fn child(&self, parent: u32, name: &str) -> Option<u32> {
        let mut folded_hit = None;
        let f = fold(name);
        for c in self.children(parent) {
            if self.name(c) == name {
                return Some(c);
            }
            if folded_hit.is_none() && self.folded_name(c as usize) == f {
                folded_hit = Some(c);
            }
        }
        folded_hit
    }

    /// Item at `path` ("" = root); exact names, else names equal ignoring case.
    pub fn find(&self, path: &str) -> Option<u32> {
        let mut cur = ROOT;
        for comp in path.split('/').filter(|c| !c.is_empty()) {
            cur = self.child(cur, comp)?;
        }
        Some(cur)
    }

    /// Mark an item and everything below it removed.
    pub fn remove(&mut self, id: u32) {
        if id == ROOT || !self.alive(id as usize) {
            return;
        }
        if self.agg {
            self.bubble(self.parent[id as usize], 0, self.size.get(id as usize));
        }
        let mut stack = vec![id];
        while let Some(i) = stack.pop() {
            self.flags[i as usize] |= DEAD;
            self.dead += 1;
            let mut c = self.first_child[i as usize];
            while c != NONE {
                if self.alive(c as usize) {
                    stack.push(c);
                }
                c = self.next_sib[c as usize];
            }
        }
    }

    // -- live updates ----------------------------------------------------------------------------------
    /// Add one item below `parent` (which must exist). A name already present in that folder is not duplicated:
    /// its metadata is refreshed instead and its id returned.
    pub fn insert(&mut self, parent: u32, name: &str, is_dir: bool, size: u64, mtime: i64) -> u32 {
        self.insert_attrs(parent, name, is_dir, size, mtime, 0)
    }

    /// [`insert`](Self::insert) with file attributes (an existing item gets them too).
    pub fn insert_attrs(&mut self, parent: u32, name: &str, is_dir: bool, size: u64, mtime: i64, attrs: u8) -> u32 {
        if let Some(c) = self.child_cached(parent, name) {
            if self.is_dir(c) == is_dir {
                self.set_meta(c, size, mtime);
                self.set_attrs(c, attrs);
                return c;
            }
            self.remove(c); // a file replaced by a folder of the same name (or the reverse)
        }
        self.push_a(parent, name, is_dir, size, mtime, attrs)
    }

    /// Like [`child`](Self::child), but a folder with many children gets a name lookup table on first use, so a
    /// burst of inserts into one big folder stays linear instead of scanning the siblings every time.
    pub fn child_cached(&mut self, parent: u32, name: &str) -> Option<u32> {
        let f = fold(name);
        if let Some(m) = self.child_cache.get(&parent) {
            return m.get(&f).copied().filter(|&c| self.alive(c as usize));
        }
        let (mut n, mut exact, mut folded_hit) = (0usize, None, None);
        for c in self.children(parent) {
            n += 1;
            if exact.is_none() && self.name(c) == name {
                exact = Some(c);
            } else if folded_hit.is_none() && self.folded_name(c as usize) == f {
                folded_hit = Some(c);
            }
        }
        if n > 256 {
            let map: HashMap<String, u32> = self.children(parent).map(|c| (self.folded_name(c as usize).to_string(), c)).collect();
            self.child_cache.insert(parent, map);
        }
        exact.or(folded_hit)
    }

    /// [`find`](Self::find) with the cached child lookup of [`child_cached`](Self::child_cached): the form to use
    /// for many lookups in a row (a batch of live updates).
    pub fn find_cached(&mut self, path: &str) -> Option<u32> {
        let mut cur = ROOT;
        for comp in path.split('/').filter(|c| !c.is_empty()) {
            cur = self.child_cached(cur, comp)?;
        }
        Some(cur)
    }

    /// Forget the lookup tables built by `insert` (call after a batch of live updates).
    pub fn drop_child_cache(&mut self) {
        self.child_cache.clear();
    }

    /// Attach the items of `frag` (a walked folder) below `parent` like [`graft`](Self::graft), but items that
    /// already exist there (same name, same kind) are kept and refreshed instead of duplicated. Linear in the size
    /// of `frag` plus the children of the folders it touches.
    pub fn merge(&mut self, parent: u32, frag: &Index) {
        let mut map = vec![NONE; frag.parent.len()];
        map[0] = parent;
        let mut known: HashMap<u32, HashMap<String, u32>> = HashMap::new();
        for i in 1..frag.parent.len() {
            if !frag.alive(i) {
                continue;
            }
            let p = map[frag.parent[i] as usize];
            if p == NONE {
                continue;
            }
            let f = frag.folded_name(i).to_string();
            let existing = known.entry(p).or_insert_with(|| self.children(p).map(|c| (self.folded_name(c as usize).to_string(), c)).collect());
            let same = existing.get(&f).copied().filter(|&c| self.is_dir(c) == frag.is_dir(i as u32));
            map[i] = match same {
                Some(c) => {
                    self.set_meta(c, frag.size.get(i), frag.mtime.get(i));
                    self.set_attrs(c, frag.flags[i]);
                    c
                }
                None => {
                    let id = self.push_a(p, frag.name(i as u32), frag.is_dir(i as u32), frag.size.get(i), frag.mtime.get(i), frag.flags[i]);
                    known.get_mut(&p).expect("just inserted").insert(f, id);
                    id
                }
            };
        }
    }

    pub fn set_meta(&mut self, id: u32, size: u64, mtime: i64) {
        if id == ROOT {
            return;
        }
        let i = id as usize;
        self.mtime.set(i, mtime);
        if self.agg {
            if self.flags[i] & DIR != 0 {
                return; // a folder's size is the total of what is in it, not something to set
            }
            let old = self.size.get(i);
            self.bubble(self.parent[i], size.saturating_sub(old), old.saturating_sub(size));
        }
        self.size.set(i, size);
    }

    /// Size and modification time of an item.
    pub fn meta(&self, id: u32) -> (u64, i64) {
        (self.size.get(id as usize), self.mtime.get(id as usize))
    }

    /// Rename and/or move an item with everything below it. Ids must keep "parent below child", so the item
    /// is re-created under `new_parent` and its subtree grafted onto the copy; the old items become dead.
    /// Returns the new id, or `None` when `id` is the root or already gone.
    pub fn rename_move(&mut self, id: u32, new_parent: u32, new_name: &str) -> Option<u32> {
        if id == ROOT || !self.alive(id as usize) {
            return None;
        }
        // never move a folder into itself
        let mut up = new_parent;
        while up != ROOT && up != NONE {
            if up == id {
                return None;
            }
            up = self.parent[up as usize];
        }
        let mut frag = Index::new("", 0);
        let mut map = vec![(id, ROOT)];
        while let Some((old, new)) = map.pop() {
            let kids: Vec<u32> = self.children(old).collect();
            for c in kids.into_iter().rev() {
                let nid = frag.push_a(new, self.name(c), self.is_dir(c), if self.is_dir(c) { 0 } else { self.size.get(c as usize) }, self.mtime.get(c as usize), self.flags[c as usize]);
                if self.is_dir(c) {
                    map.push((c, nid));
                }
            }
        }
        let (is_dir, size, mtime, attrs) = (self.is_dir(id), if self.is_dir(id) { 0 } else { self.size.get(id as usize) }, self.mtime.get(id as usize), self.attrs(id));
        self.remove(id);
        let new_id = self.insert_attrs(new_parent, new_name, is_dir, size, mtime, attrs);
        self.graft(new_id, &frag);
        Some(new_id)
    }

    /// Dead items still taking room in the arrays (`remove` marks, [`compact`](Self::compact) frees).
    pub fn dead_count(&self) -> usize {
        self.dead
    }

    /// Rebuild the arrays without the dead items. Ids change; anything holding ids must look them up again.
    pub fn compact(&mut self) {
        if self.dead == 0 {
            return;
        }
        let mut n = Index::new(std::mem::take(&mut self.uuid), self.xid);
        n.built_at = self.built_at;
        let mut remap = vec![NONE; self.parent.len()];
        remap[0] = 0;
        for i in 1..self.parent.len() {
            if !self.alive(i) {
                continue;
            }
            let p = remap[self.parent[i] as usize];
            if p != NONE {
                remap[i] = n.push_a(p, self.name(i as u32), self.is_dir(i as u32), self.size.get(i), self.mtime.get(i), self.flags[i]);
            }
        }
        n.size.set(0, self.size.get(0)); // the root's total too
        n.agg = self.agg; // the copied folder sizes are already totals
        *self = n;
    }

    // -- searching -------------------------------------------------------------------------------------
    /// Best matches first (rank order), at most `limit`.
    pub fn search(&self, q: &Query, limit: usize) -> Vec<Hit> {
        self.search_sorted(q, SortSpec::default(), limit).hits
    }

    /// All matches counted, the first `limit` of them in `sort` order.
    pub fn search_sorted(&self, q: &Query, sort: SortSpec, limit: usize) -> SearchResult {
        self.search_sorted_in(q, sort, limit, "")
    }

    /// [`search_sorted`](Self::search_sorted) for an index whose top folder has a name of its own: `D:` for a PC drive.
    /// Words of the query can match it like any folder above an item (`manhwa d:`), and path terms start with it.
    pub fn search_sorted_in(&self, q: &Query, sort: SortSpec, limit: usize, root: &str) -> SearchResult {
        if let Some(e) = q.error() {
            return SearchResult { error: Some(e.to_string()), ..Default::default() };
        }
        if q.is_empty() {
            return SearchResult::default();
        }
        let mut found = self.collect(q, true, root);
        let total = found.len();
        let keep = limit.min(total);
        if keep == 0 {
            return SearchResult { total, hits: Vec::new(), error: None };
        }
        let desc = sort.desc;
        let order = |o: Ordering, a: &(u64, u32), b: &(u64, u32)| (if desc { o.reverse() } else { o }).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1));
        let top: Vec<(u64, u32)> = match sort.key {
            SortKey::Path => {
                // paths are built only now, for the matches (a path sort is the one that needs them all)
                let mut keyed: Vec<(String, u64, u32)> = found.iter().map(|&(r, id)| (fold(&self.path(id)), r, id)).collect();
                let cmp = |a: &(String, u64, u32), b: &(String, u64, u32)| order(a.0.cmp(&b.0), &(a.1, a.2), &(b.1, b.2));
                if keep < keyed.len() {
                    keyed.select_nth_unstable_by(keep - 1, cmp);
                    keyed.truncate(keep);
                }
                keyed.sort_unstable_by(cmp);
                keyed.into_iter().map(|(_, r, id)| (r, id)).collect()
            }
            key => {
                let cmp = |a: &(u64, u32), b: &(u64, u32)| {
                    let (x, y) = (a.1 as usize, b.1 as usize);
                    let o = match key {
                        SortKey::Rank => Ordering::Equal,
                        SortKey::Name => self.folded_name(x).cmp(self.folded_name(y)),
                        SortKey::Size => self.size.get(x).cmp(&self.size.get(y)),
                        SortKey::Date => self.mtime.get(x).cmp(&self.mtime.get(y)),
                        SortKey::Ext => ext_of(self.folded_name(x)).cmp(ext_of(self.folded_name(y))).then_with(|| self.folded_name(x).cmp(self.folded_name(y))),
                        SortKey::Path => Ordering::Equal,
                    };
                    order(o, a, b)
                };
                if keep < found.len() {
                    found.select_nth_unstable_by(keep - 1, cmp);
                    found.truncate(keep);
                }
                found.sort_unstable_by(cmp);
                found
            }
        };
        let hits = top
            .into_iter()
            .map(|(rank, id)| Hit {
                path: self.path(id),
                name: self.name(id).to_string(),
                is_dir: self.is_dir(id),
                size: self.size.get(id as usize),
                mtime: self.mtime.get(id as usize),
                rank,
            })
            .collect();
        SearchResult { total, hits, error: None }
    }

    // -- saving ----------------------------------------------------------------------------------------
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let keep: Vec<usize> = (0..self.parent.len()).filter(|&i| i == 0 || self.alive(i)).collect();
        let mut remap = vec![NONE; self.parent.len()];
        for (new, &old) in keep.iter().enumerate() {
            remap[old] = new as u32;
        }
        let tmp = path.with_extension("tmp");
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        {
            let mut w = io::BufWriter::new(std::fs::File::create(&tmp)?);
            w.write_all(MAGIC)?;
            w.write_all(&self.xid.to_le_bytes())?;
            w.write_all(&self.built_at.to_le_bytes())?;
            w.write_all(&(self.uuid.len() as u32).to_le_bytes())?;
            w.write_all(self.uuid.as_bytes())?;
            w.write_all(&(keep.len() as u32).to_le_bytes())?;
            for &old in &keep {
                let p = if old == 0 { NONE } else { remap[self.parent[old] as usize] };
                w.write_all(&p.to_le_bytes())?;
                w.write_all(&[(self.flags[old] & (DIR | ATTR_MASK)) | if old == 0 && self.agg { AGG } else { 0 }])?;
                w.write_all(&self.size.get(old).to_le_bytes())?;
                w.write_all(&self.mtime.get(old).to_le_bytes())?;
                let n = self.name(old as u32).as_bytes();
                w.write_all(&(n.len() as u32).to_le_bytes())?;
                w.write_all(n)?;
            }
            w.flush()?;
        }
        std::fs::rename(tmp, path)
    }

    pub fn load(path: &Path) -> io::Result<Index> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "bad index file");
        let mut r = io::BufReader::new(std::fs::File::open(path)?);
        let mut magic = [0u8; 8];
        r.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(bad());
        }
        let xid = rd_u64(&mut r)?;
        let built_at = rd_u64(&mut r)? as i64;
        let ulen = rd_u32(&mut r)? as usize;
        let mut ub = vec![0u8; ulen];
        r.read_exact(&mut ub)?;
        let n = rd_u32(&mut r)? as usize;
        let mut idx = Index { uuid: String::from_utf8(ub).map_err(|_| bad())?, xid, built_at, ..Default::default() };
        let mut saved_agg = false;
        idx.reserve((n.min(50_000_000), 0, 0)); // the item count is known: no doubling while loading
        for i in 0..n {
            let parent = rd_u32(&mut r)?;
            let mut fl = [0u8; 1];
            r.read_exact(&mut fl)?;
            let size = rd_u64(&mut r)?;
            let mtime = rd_u64(&mut r)? as i64;
            let len = rd_u32(&mut r)? as usize;
            let mut nb = vec![0u8; len];
            r.read_exact(&mut nb)?;
            let name = String::from_utf8(nb).map_err(|_| bad())?;
            if (i == 0) != (parent == NONE) || (i > 0 && parent as usize >= i) {
                return Err(bad());
            }
            idx.push_a(parent, &name, fl[0] & DIR != 0, size, mtime, fl[0]);
            if i == 0 {
                saved_agg = fl[0] & AGG != 0;
            }
        }
        idx.agg = saved_agg; // set after loading: the saved folder sizes are totals already
        if n == 0 {
            return Err(bad());
        }
        idx.shrink();
        Ok(idx)
    }
}

fn rd_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn rd_u64(r: &mut impl Read) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Index {
        let mut i = Index::new("u", 7);
        let docs = i.add(ROOT, "Documents", true, 0, 0);
        let pics = i.add(ROOT, "Pictures", true, 0, 0);
        i.add(docs, "Report 2026.pdf", false, 2_000_000, days_from_civil(2026, 3, 1) * 86400);
        i.add(docs, "report-old.txt", false, 100, days_from_civil(2020, 1, 1) * 86400);
        i.add(docs, "notes.txt", false, 50, days_from_civil(2026, 5, 5) * 86400);
        i.add(pics, "IMG_001.JPG", false, 3_000_000, days_from_civil(2026, 6, 1) * 86400);
        i.add(pics, "Café.png", false, 10, 0);
        i.add(pics, "report", true, 0, 0);
        i
    }

    fn paths(i: &Index, q: &str) -> Vec<String> {
        i.search(&Query::parse(q), 50).into_iter().map(|h| h.path).collect()
    }

    #[test]
    fn substring_case_and_ranking() {
        let i = sample();
        let r = paths(&i, "REPORT");
        assert_eq!(r.len(), 3);
        assert_eq!(r[0], "Pictures/report"); // exact name first (folder still beats nothing: quality 0)
        assert!(r[1..].contains(&"Documents/Report 2026.pdf".to_string()));
        assert_eq!(paths(&i, "report pdf"), vec!["Documents/Report 2026.pdf"]);
        assert_eq!(paths(&i, "\"report 2026\""), vec!["Documents/Report 2026.pdf"]);
    }

    #[test]
    fn normalisation_insensitive() {
        let mut i = Index::new("u", 1);
        i.add(ROOT, "Cafe\u{301}.txt", false, 1, 0); // decomposed
        assert_eq!(paths(&i, "café").len(), 1); // composed query
        assert_eq!(paths(&i, "CAFÉ").len(), 1);
    }

    #[test]
    fn filters() {
        let i = sample();
        assert_eq!(paths(&i, "ext:jpg"), vec!["Pictures/IMG_001.JPG"]);
        assert_eq!(paths(&i, "ext:.png,txt").len(), 3);
        assert_eq!(paths(&i, "report size:>1mb"), vec!["Documents/Report 2026.pdf"]);
        assert_eq!(paths(&i, "size:<1kb file:").len(), 3);
        let mut dirs = paths(&i, "folder:");
        dirs.sort();
        assert_eq!(dirs, vec!["Documents", "Pictures", "Pictures/report"]);
        assert_eq!(paths(&i, "report date:>2025-01-01"), vec!["Documents/Report 2026.pdf"]);
        assert_eq!(paths(&i, "report file: date:<2021-01-01"), vec!["Documents/report-old.txt"]);
        assert_eq!(paths(&i, "date:2026-05-05"), vec!["Documents/notes.txt"]);
    }

    #[test]
    fn wildcards() {
        let i = sample();
        assert_eq!(paths(&i, "img_*.jpg"), vec!["Pictures/IMG_001.JPG"]);
        assert_eq!(paths(&i, "no?es.txt"), vec!["Documents/notes.txt"]);
        assert!(paths(&i, "*.xyz").is_empty());
    }

    #[test]
    fn empty_query_and_limit() {
        let i = sample();
        assert!(paths(&i, "   ").is_empty());
        assert_eq!(i.search(&Query::parse("t"), 2).len(), 2);
    }

    #[test]
    fn remove_find_graft() {
        let mut i = sample();
        let docs = i.find("Documents").unwrap();
        i.remove(docs);
        assert!(paths(&i, "report").iter().all(|p| p.starts_with("Pictures")));
        assert!(i.find("Documents").is_none());
        assert_eq!(i.count(), 4);

        let mut frag = Index::new("u", 0);
        let sub = frag.add(ROOT, "sub", true, 0, 0);
        frag.add(sub, "deep.txt", false, 5, 0);
        let pics = i.find("Pictures").unwrap();
        i.graft(pics, &frag);
        assert_eq!(paths(&i, "deep"), vec!["Pictures/sub/deep.txt"]);
        assert_eq!(i.find("Pictures/sub/deep.txt").map(|id| i.path(id)).as_deref(), Some("Pictures/sub/deep.txt"));
    }

    #[test]
    fn save_load_roundtrip_drops_removed() {
        let mut i = sample();
        let docs = i.find("Documents").unwrap();
        i.remove(docs);
        let p = std::env::temp_dir().join(format!("blk-idx-test-{}.bin", std::process::id()));
        i.save(&p).unwrap();
        let j = Index::load(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        assert_eq!((j.uuid.as_str(), j.xid), ("u", 7));
        assert_eq!(j.count(), i.count());
        assert_eq!(paths(&j, "report"), paths(&i, "report"));
        assert_eq!(paths(&j, "café"), paths(&i, "café"));
    }

    #[test]
    fn corrupt_file_is_rejected() {
        let p = std::env::temp_dir().join(format!("blk-idx-bad-{}.bin", std::process::id()));
        std::fs::write(&p, b"BLKIDX1\0garbage").unwrap();
        assert!(Index::load(&p).is_err());
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn walk_builds_tree() {
        // folder 1 -> {a (dir 2), b.txt}; folder 2 -> {c.txt}
        let kids = |ino: u64| -> Result<Vec<Child>, ()> {
            Ok(match ino {
                1 => vec![
                    Child { ino: 2, name: "a".into(), is_dir: true, size: 0, mtime: 0 },
                    Child { ino: 3, name: "b.txt".into(), is_dir: false, size: 1, mtime: 0 },
                ],
                2 => vec![Child { ino: 4, name: "c.txt".into(), is_dir: false, size: 2, mtime: 0 }],
                _ => vec![],
            })
        };
        let i = Index::walk("u", 1, 1, kids, |_| {}).unwrap();
        assert_eq!(i.count(), 3);
        assert_eq!(paths(&i, "c.txt"), vec!["a/c.txt"]);
    }

    #[test]
    fn civil_days() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
    }

    fn sorted(i: &Index, q: &str, key: &str, desc: bool, limit: usize) -> (usize, Vec<String>) {
        let r = i.search_sorted(&Query::parse(q), SortSpec::parse(key, desc), limit);
        (r.total, r.hits.into_iter().map(|h| h.path).collect())
    }

    #[test]
    fn sort_every_key_both_ways_with_total() {
        let i = sample();
        // name: folded order; desc reverses
        let (t, by_name) = sorted(&i, "t", "name", false, 50);
        assert_eq!(t, by_name.len());
        let names: Vec<&str> = by_name.iter().map(|p| p.rsplit('/').next().unwrap()).collect();
        let mut want = names.clone();
        want.sort_by_key(|n| fold(n));
        assert_eq!(names, want);
        let (_, desc) = sorted(&i, "t", "name", true, 50);
        assert_eq!(desc, by_name.iter().rev().cloned().collect::<Vec<_>>());
        // size: biggest first when desc
        assert_eq!(sorted(&i, "file: size:>0", "size", true, 2).1, vec!["Pictures/IMG_001.JPG", "Documents/Report 2026.pdf"]);
        // date: oldest first
        assert_eq!(sorted(&i, "report file:", "date", false, 5).1, vec!["Documents/report-old.txt", "Documents/Report 2026.pdf"]);
        // ext groups by extension, then name
        assert_eq!(sorted(&i, "file: ", "ext", false, 10).1, vec!["Pictures/IMG_001.JPG", "Documents/Report 2026.pdf", "Pictures/Café.png", "Documents/notes.txt", "Documents/report-old.txt"]);
        // path: folded full path
        let (_, by_path) = sorted(&i, "file: ", "path", false, 10);
        let mut want = by_path.clone();
        want.sort_by_key(|p| fold(p));
        assert_eq!(by_path, want);
        // limit cuts the list but total keeps counting
        let (t, few) = sorted(&i, "t", "size", true, 2);
        assert_eq!((t, few.len()), (sorted(&i, "t", "rank", false, 50).0, 2));
        // unknown key = rank = the old search order
        assert_eq!(sorted(&i, "report", "bogus", false, 50).1, paths(&i, "report"));
    }

    #[test]
    fn cmp_hits_matches_index_order() {
        let i = sample();
        for key in ["name", "path", "size", "date", "ext", "rank"] {
            for desc in [false, true] {
                let spec = SortSpec::parse(key, desc);
                let hits = i.search_sorted(&Query::parse("t"), spec, 50).hits;
                let mut again = hits.clone();
                again.sort_by(|a, b| spec.cmp_hits(a, b));
                assert_eq!(hits, again, "{key} desc={desc}");
            }
        }
    }

    /// The memmem scan must find exactly what testing every item finds, for words that sit anywhere in a name,
    /// repeat inside one name, or cross where two folded names meet.
    #[test]
    fn fast_scan_agrees_with_full_scan() {
        let mut i = Index::new("u", 1);
        let d = i.add(ROOT, "abab", true, 0, 0);
        let mut n = 12345u64;
        for k in 0..3000 {
            n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let name = format!("{}{}{}", ["ab", "ba", "aa", "Zü", "x"][(n >> 33) as usize % 5], k % 7, ["ab", "ba.txt", "", "ABAB"][(n >> 40) as usize % 4]);
            i.add(if k % 3 == 0 { d } else { ROOT }, &name, k % 11 == 0, k as u64, 0);
        }
        i.remove(d);
        for q in ["ab", "abab", "ba", "ab ba", "a b", "zü", "0ab", "x1", "ba.txt", "ABAB", "b", "ab* ", "ab ext:txt", "zz", "ab d:", "d: zü", "x1 ab* ", "d:\\ ba"] {
            let query = Query::parse(q);
            for root in ["", "D:"] {
                let mut fast = i.collect(&query, true, root);
                let mut slow = i.collect(&query, false, root);
                fast.sort();
                slow.sort();
                assert_eq!(fast, slow, "query {q:?} root {root:?}");
            }
        }
        // a query word spanning the end of one name and the start of the next must not match
        let mut j = Index::new("u", 1);
        j.add(ROOT, "xxab", false, 1, 0);
        j.add(ROOT, "cdyy", false, 1, 0);
        assert!(paths(&j, "abcd").is_empty());
    }

    #[test]
    fn nul_in_a_name_does_not_break_the_blob() {
        let mut i = Index::new("u", 1);
        i.add(ROOT, "a\0b", false, 1, 0);
        i.add(ROOT, "plain", false, 1, 0);
        assert_eq!(paths(&i, "plain"), vec!["plain"]);
        assert_eq!(i.name(1), "a\0b");
    }

    /// 1M synthetic names: `cargo test --release -p totality-index -- --ignored search_1m --nocapture`
    #[test]
    #[ignore]
    fn search_1m_names_under_50ms() {
        let words = ["report", "invoice", "holiday", "photo", "backup", "project", "draft", "final", "notes", "archive", "src", "build", "lib", "data", "temp"];
        let exts = ["txt", "pdf", "jpg", "png", "rs", "md", "zip", "docx"];
        let mut i = Index::new("u", 1);
        let mut n = 99u64;
        let mut dirs = vec![ROOT];
        for k in 0..1_000_000u32 {
            n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let r = (n >> 24) as usize;
            if k % 20 == 0 {
                let p = dirs[r % dirs.len()];
                dirs.push(i.add(p, &format!("{}-{}", words[r % 15], k), true, 0, 0));
            } else {
                let p = dirs[(r >> 3) % dirs.len()];
                i.add(p, &format!("{}_{}_{}.{}", words[r % 15], words[(r >> 5) % 15], k, exts[(r >> 9) % 8]), false, r as u64 % 100_000, k as i64);
            }
        }
        let queries = ["report", "invoice 2024", "zzzzqq", "photo ext:jpg", "backup_notes", "a", "draft final", "x", "build", "holiday_data", "lib", "src", "temp ext:md", "archive pdf", "notes", "data", "project", "draft", "final", "report_photo"];
        let mut times = Vec::new();
        for q in queries.iter().cycle().take(20) {
            let query = Query::parse(q);
            let t = std::time::Instant::now();
            let r = i.search_sorted(&query, SortSpec::default(), 200);
            times.push((t.elapsed().as_secs_f64() * 1000.0, r.total));
        }
        let mut ms: Vec<f64> = times.iter().map(|t| t.0).collect();
        ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("1M names: median {:.1} ms, p90 {:.1} ms, max {:.1} ms", ms[10], ms[18], ms[19]);
        for (q, t) in queries.iter().zip(&times) {
            println!("  {q:20} {:6.1} ms  total {}", t.0, t.1);
        }
        assert!(ms[10] < 50.0, "median {:.1} ms", ms[10]);
    }

    fn tree() -> Index {
        let mut i = Index::new("u", 1);
        let a = i.add(ROOT, "a", true, 0, 0);
        let b = i.add(a, "b", true, 0, 0);
        i.add(b, "deep.txt", false, 10, 100);
        i.add(a, "top.txt", false, 5, 50);
        i.add(ROOT, "z", true, 0, 0);
        i
    }

    fn all(i: &Index) -> Vec<String> {
        let mut v: Vec<String> = (1..i.parent.len() as u32).filter(|&id| i.alive(id as usize)).map(|id| i.path(id)).collect();
        v.sort();
        v
    }

    #[test]
    fn insert_is_idempotent_and_refreshes_meta() {
        let mut i = tree();
        let a = i.find("a").unwrap();
        let n = i.count();
        let id = i.insert(a, "top.txt", false, 99, 77); // same name: no duplicate
        assert_eq!(i.count(), n);
        assert_eq!(i.meta(id), (99, 77));
        i.insert(a, "TOP.TXT", false, 1, 1); // case-insensitive too
        assert_eq!(i.count(), n);
        // a file replaced by a folder of the same name
        i.insert(a, "top.txt", true, 0, 0);
        assert!(i.is_dir(i.find("a/top.txt").unwrap()));
        assert_eq!(i.count(), n);
        assert_eq!(paths(&i, "top"), vec!["a/top.txt"]);
    }

    #[test]
    fn delete_then_recreate_same_name() {
        let mut i = tree();
        let id = i.find("a/b/deep.txt").unwrap();
        i.remove(id);
        assert!(paths(&i, "deep").is_empty());
        let b = i.find("a/b").unwrap();
        i.insert(b, "deep.txt", false, 3, 3);
        assert_eq!(paths(&i, "deep"), vec!["a/b/deep.txt"]);
        assert_eq!(i.dead_count(), 1);
    }

    #[test]
    fn rename_folder_with_children_and_move_across() {
        let mut i = tree();
        let b = i.find("a/b").unwrap();
        let nb = i.rename_move(b, i.find("a").unwrap(), "renamed").unwrap();
        assert_eq!(all(&i), vec!["a", "a/renamed", "a/renamed/deep.txt", "a/top.txt", "z"]);
        assert_eq!(i.meta(i.find("a/renamed/deep.txt").unwrap()), (10, 100)); // metadata survives
        assert_eq!(i.path(nb), "a/renamed");
        // move a folder (with its subtree) under another parent that has a HIGHER id than its old children
        let a = i.find("a").unwrap();
        let z = i.find("z").unwrap();
        i.rename_move(a, z, "moved").unwrap();
        assert_eq!(all(&i), vec!["z", "z/moved", "z/moved/renamed", "z/moved/renamed/deep.txt", "z/moved/top.txt"]);
        assert_eq!(paths(&i, "deep"), vec!["z/moved/renamed/deep.txt"]);
        // invariant: every parent id is lower than its child's (what save/load verifies)
        let f = std::env::temp_dir().join(format!("blk-idx-mv-{}.bin", std::process::id()));
        i.save(&f).unwrap();
        let j = Index::load(&f).unwrap();
        std::fs::remove_file(&f).unwrap();
        assert_eq!(all(&j), all(&i));
        // a folder cannot be moved into itself; the root cannot move; unknown ids are refused
        let m = i.find("z/moved").unwrap();
        assert!(i.rename_move(m, i.find("z/moved/renamed").unwrap(), "x").is_none());
        assert!(i.rename_move(ROOT, m, "x").is_none());
    }

    #[test]
    fn rename_file_to_a_new_name_is_found_by_the_new_one_only() {
        let mut i = tree();
        let f = i.find("a/top.txt").unwrap();
        i.rename_move(f, i.find("z").unwrap(), "Moved File.md").unwrap();
        assert!(paths(&i, "top.txt").is_empty());
        assert_eq!(paths(&i, "moved file"), vec!["z/Moved File.md"]);
        assert_eq!(paths(&i, "ext:md"), vec!["z/Moved File.md"]);
    }

    #[test]
    fn compact_drops_dead_and_keeps_search_results() {
        let mut i = tree();
        for k in 0..50 {
            let z = i.find("z").unwrap();
            i.insert(z, &format!("tmp{k}.log"), false, k, 0);
        }
        let z = i.find("z").unwrap();
        for k in 0..45 {
            let id = i.child(z, &format!("tmp{k}.log")).unwrap();
            i.remove(id);
        }
        let before = (all(&i), paths(&i, "tmp"));
        assert_eq!(i.dead_count(), 45);
        i.compact();
        assert_eq!(i.dead_count(), 0);
        assert_eq!((all(&i), paths(&i, "tmp")), before);
        assert_eq!(i.count(), all(&i).len());
        assert_eq!(i.meta(i.find("z/tmp47.log").unwrap()).0, 47);
        i.insert(i.find("z").unwrap(), "after.txt", false, 1, 1); // still usable
        assert_eq!(paths(&i, "after"), vec!["z/after.txt"]);
    }

    /// Live updates look names up per event: finding a path in a 1M-item index must not scan the index.
    #[test]
    fn find_is_fast_in_a_big_index() {
        let mut i = Index::new("u", 1);
        let mut dirs = vec![ROOT];
        for k in 0..300_000u32 {
            let p = dirs[(k as usize * 7919) % dirs.len()];
            let id = i.add(p, &format!("n{k}"), k % 5 == 0, 1, 1);
            if k % 5 == 0 {
                dirs.push(id);
            }
        }
        let target = i.path((i.parent.len() - 1) as u32);
        let t = std::time::Instant::now();
        for _ in 0..2000 {
            assert!(i.find(&target).is_some());
        }
        let per = t.elapsed().as_secs_f64() * 1e6 / 2000.0;
        println!("find: {per:.1} us per lookup in {} items", i.count());
        assert!(per < 500.0, "{per} us");
    }

    #[test]
    fn merge_does_not_duplicate_and_big_folder_inserts_use_the_cache() {
        let mut i = tree();
        let a = i.find("a").unwrap();
        // a folder walked after some of its files were already inserted by events
        i.insert(a, "new", true, 0, 0);
        let new = i.find("a/new").unwrap();
        i.insert(new, "one.txt", false, 1, 1);
        let mut frag = Index::new("", 0);
        frag.add(ROOT, "one.txt", false, 11, 11);
        frag.add(ROOT, "two.txt", false, 22, 22);
        let sub = frag.add(ROOT, "sub", true, 0, 0);
        frag.add(sub, "deep.md", false, 5, 5);
        i.merge(new, &frag);
        assert_eq!(all(&i).iter().filter(|p| p.starts_with("a/new/")).count(), 4);
        assert_eq!(i.meta(i.find("a/new/one.txt").unwrap()), (11, 11)); // refreshed, not duplicated
        assert_eq!(paths(&i, "deep.md"), vec!["a/new/sub/deep.md"]);

        // 3000 inserts into one folder, with repeats: the table makes each lookup O(1) and stays consistent
        let big = i.insert(ROOT, "big", true, 0, 0);
        for k in 0..3000u64 {
            i.insert(big, &format!("f{k}.dat"), false, k, 0);
        }
        for k in (0..3000u64).step_by(3) {
            i.insert(big, &format!("F{k}.DAT"), false, k + 1, 0); // same names, other case
        }
        assert_eq!(all(&i).iter().filter(|p| p.starts_with("big/")).count(), 3000);
        let victim = i.child(big, "f6.dat").unwrap();
        i.remove(victim);
        i.insert(big, "f6.dat", false, 9, 9); // re-created after removal: a fresh item, not the dead one
        assert_eq!(i.meta(i.child(big, "f6.dat").unwrap()), (9, 9));
        assert_eq!(all(&i).iter().filter(|p| p.starts_with("big/")).count(), 3000);
        i.drop_child_cache();
        assert_eq!(i.meta(i.child(big, "f6.dat").unwrap()), (9, 9));
    }

    #[test]
    fn sizes_beyond_4gib_and_odd_dates_survive_every_operation() {
        const GIB: u64 = 1 << 30;
        let mut i = Index::new("u", 1);
        let d = i.add(ROOT, "vm", true, 0, 0);
        let a = i.add(d, "disk-a.img", false, 10 * GIB, 1_700_000_000);
        let b = i.add(d, "disk-b.img", false, 5 * GIB, -50); // before 1970: clamped
        let c = i.add(d, "small.txt", false, 123, 4_000_000_000);
        i.compute_folder_sizes();
        assert_eq!(i.meta(a).0, 10 * GIB);
        assert_eq!(i.meta(d).0, 15 * GIB + 123, "folder totals above 4 GiB");
        assert_eq!((i.meta(b).1, i.meta(c).1), (0, 4_000_000_000));
        // a big file shrinks, a small one grows past the limit
        i.set_meta(a, 7, 1);
        i.set_meta(c, 6 * GIB, 1);
        assert_eq!((i.meta(a).0, i.meta(c).0, i.meta(d).0), (7, 6 * GIB, 11 * GIB + 7));
        assert_eq!(paths(&i, "size:>4gb").len(), 3); // vm (11 GiB), disk-b, small.txt
        // exactly u32::MAX bytes is a legal size too
        i.set_meta(a, u32::MAX as u64, 1);
        assert_eq!(i.meta(a).0, u32::MAX as u64);
        // save / load keeps them
        let f = std::env::temp_dir().join(format!("totality-big-{}.bin", std::process::id()));
        i.save(&f).unwrap();
        let j = Index::load(&f).unwrap();
        let _ = std::fs::remove_file(&f);
        assert_eq!((j.meta(b).0, j.meta(c).0, j.meta(d).0), (5 * GIB, 6 * GIB, i.meta(d).0));
        // removing a big file takes it out of the folder total
        let mut k = j;
        k.remove(b);
        assert_eq!(k.meta(d).0, i.meta(d).0 - 5 * GIB);
    }

    #[test]
    fn reserve_hint_does_not_change_results() {
        let i = sample();
        let mut j = Index::new(i.uuid.clone(), i.xid);
        j.reserve(i.capacity_hint());
        assert!(j.memory_bytes() >= i.memory_bytes() / 2);
        assert_eq!(j.count(), 0);
    }
}
