//! The search syntax ([`Query::parse`]) and the matching of a query against an [`Index`].
//!
//! ```text
//! words and "phrases"      all must match (AND), any case; `*` `?` wildcards match the whole name
//! ext:jpg,png              extension            folder: / file:     only folders / only files
//! size:>10mb  size:1mb..4gb  date:>2026-01-01  date:2025-03..2025-06  len:>40   (also dm: for date:)
//! attrib:h  attrib:hs  attrib:!r    hidden, system, read-only, d = folder   (! or - negates the next letter)
//! parent:docs/work         items directly in that folder       infolder:docs   anywhere below it
//! regex:^img_\d+           a regular expression on the name    path:docs/x   match the full path
//! case:Foo  ww:test  diacritics:café   case-sensitive, whole word, accent-sensitive
//! nocase: noww: noregex: nopath: nodiacritics:   switch a modifier off again
//! content:"some text"      text inside the files (run by the service on the other matches)
//! ```
//! A modifier on its own (`case:`) applies to the terms after it; written in front of a term (`case:Foo`) it applies
//! to that term only. A term with a `/` or `\` in it matches the path. By default names are matched ignoring case and
//! accents (`cafe` finds `Café`).
use crate::{fold, fold_keep, Index, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM, DIR, NONE};
use regex::Regex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cmp {
    Lt,
    Le,
    Eq,
    Ge,
    Gt,
}

impl Cmp {
    fn test(self, a: i128, b: i128) -> bool {
        match self {
            Cmp::Lt => a < b,
            Cmp::Le => a <= b,
            Cmp::Eq => a == b,
            Cmp::Ge => a >= b,
            Cmp::Gt => a > b,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Mods {
    case: bool,
    ww: bool,
    regex: bool,
    path: bool,
    diacritics: bool,
}

fn apply_mod(m: &mut Mods, name: &str) -> bool {
    match name {
        "case" => m.case = true,
        "nocase" => m.case = false,
        "ww" => m.ww = true,
        "noww" => m.ww = false,
        "regex" => m.regex = true,
        "noregex" => m.regex = false,
        "path" => m.path = true,
        "nopath" => m.path = false,
        "diacritics" => m.diacritics = true,
        "nodiacritics" => m.diacritics = false,
        _ => return false,
    }
    true
}

#[derive(Clone, Debug)]
enum Matcher {
    /// the needle folded the way names are in the blob (no case, no accents)
    Sub(String),
    /// pattern folded like the blob, and as typed (for `case:`)
    Glob(Vec<char>, Vec<char>),
    Regex(Regex),
}

#[derive(Clone, Debug)]
struct Term {
    m: Matcher,
    /// as typed (path separators as `/`)
    raw: String,
    /// folded with accents kept (for `diacritics:`)
    keep: String,
    mods: Mods,
    on_path: bool,
}

/// A folder given by the user: `docs/work`, or with a drive `C:\Users\me`.
#[derive(Clone, Debug)]
struct PathSpec {
    drive: Option<String>,
    path: String,
}

/// A parsed search, see the module documentation.
#[derive(Clone, Debug, Default)]
pub struct Query {
    terms: Vec<Term>,
    /// folded suffixes like ".jpg"
    ext: Vec<String>,
    size: Vec<(Cmp, u64)>,
    /// accepted [from, to) seconds
    date: Vec<(i64, i64)>,
    len: Vec<(Cmp, u64)>,
    only_dirs: Option<bool>,
    attr_all: u8,
    attr_none: u8,
    parent: Option<PathSpec>,
    infolder: Option<PathSpec>,
    content: Option<String>,
    error: Option<String>,
}

/// Remove the combining marks from already folded (NFD) text.
pub(crate) fn is_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

fn tokenize(s: &str) -> Vec<(String, bool)> {
    let (mut toks, mut cur, mut quoted, mut lit) = (Vec::<(String, bool)>::new(), String::new(), false, false);
    for c in s.chars() {
        match c {
            '"' => {
                if cur.is_empty() && !quoted {
                    lit = true; // a token that starts with a quote is a phrase, never a keyword
                }
                quoted = !quoted;
            }
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    toks.push((std::mem::take(&mut cur), lit));
                }
                lit = false;
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        toks.push((cur, lit));
    }
    toks
}

fn parse_path_spec(v: &str) -> Option<PathSpec> {
    let v = v.trim().replace('\\', "/");
    let v = v.trim_matches('/');
    if v.is_empty() {
        return None;
    }
    let b = v.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Some(PathSpec { drive: Some(v[..2].to_uppercase()), path: v[2..].trim_matches('/').to_string() });
    }
    Some(PathSpec { drive: None, path: v.to_string() })
}

impl Query {
    pub fn parse(s: &str) -> Query {
        let mut q = Query::default();
        let mut mods = Mods::default();
        for (t, lit) in tokenize(s) {
            if !lit {
                if let Some((name, rest)) = t.split_once(':') {
                    let name = name.to_lowercase();
                    if q.filter(&name, rest, &mut mods) {
                        continue;
                    }
                    let mut local = mods;
                    if apply_mod(&mut local, &name) {
                        if rest.is_empty() {
                            mods = local; // `case:` alone: the terms after it
                        } else {
                            q.term(rest, local, false); // `case:Foo`: this term only
                        }
                        continue;
                    }
                }
            }
            q.term(&t, mods, lit);
        }
        q
    }

    /// A keyword filter (`ext:`, `size:` ...). False when `name` is not one.
    fn filter(&mut self, name: &str, rest: &str, mods: &mut Mods) -> bool {
        match name {
            "folder" | "file" => {
                self.only_dirs = Some(name == "folder");
                if !rest.is_empty() {
                    self.term(rest, *mods, false);
                }
            }
            "ext" => {
                for e in rest.split(',').map(|e| e.trim().trim_start_matches('.')).filter(|e| !e.is_empty()) {
                    self.ext.push(format!(".{}", fold(e)));
                }
            }
            "size" => match parse_size_range(rest) {
                Some(c) => self.size.extend(c),
                None if !rest.is_empty() => self.error = Some(format!("not a size: {rest} (try size:>10mb or size:1mb..4gb)")),
                None => {}
            },
            "date" | "dm" => match parse_date_range(rest) {
                Some(r) => self.date.push(r),
                None if !rest.is_empty() => self.error = Some(format!("not a date: {rest} (try date:>2026-01-01 or date:2025-03..2025-06)")),
                None => {}
            },
            "len" => match parse_num_range(rest) {
                Some(c) => self.len.extend(c),
                None if !rest.is_empty() => self.error = Some(format!("not a length: {rest} (try len:>30 or len:5..10)")),
                None => {}
            },
            "attrib" => {
                let mut neg = false;
                for c in rest.chars() {
                    let bit = match c.to_ascii_lowercase() {
                        '!' | '-' => {
                            neg = true;
                            continue;
                        }
                        'h' => ATTR_HIDDEN,
                        's' => ATTR_SYSTEM,
                        'r' => ATTR_READONLY,
                        'd' => DIR,
                        _ => {
                            self.error = Some(format!("unknown attribute letter {c:?} (h hidden, s system, r read-only, d folder)"));
                            return true;
                        }
                    };
                    if std::mem::take(&mut neg) {
                        self.attr_none |= bit;
                    } else {
                        self.attr_all |= bit;
                    }
                }
            }
            "parent" => self.parent = parse_path_spec(rest),
            "infolder" => self.infolder = parse_path_spec(rest),
            "content" => {
                if !rest.is_empty() {
                    self.content = Some(rest.to_string());
                }
            }
            _ => return false,
        }
        let _ = mods;
        true
    }

    fn term(&mut self, text: &str, mods: Mods, lit: bool) {
        let on_path = mods.path || (!mods.regex && text.contains(['/', '\\']));
        let raw = if on_path && !mods.regex { text.replace('\\', "/") } else { text.to_string() };
        let keep = fold_keep(&raw);
        let m = if mods.regex {
            match regex::RegexBuilder::new(&raw).case_insensitive(!mods.case).size_limit(8 << 20).dfa_size_limit(16 << 20).build() {
                Ok(re) => Matcher::Regex(re),
                Err(e) => {
                    let msg = e.to_string();
                    let line = msg.lines().rev().find(|l| l.trim_start().starts_with("error:")).map(|l| l.trim_start().trim_start_matches("error:").trim().to_string()).unwrap_or_else(|| msg.lines().next().unwrap_or("invalid").to_string());
                    self.error = Some(format!("regular expression error: {line}"));
                    return;
                }
            }
        } else if !lit && raw.contains(['*', '?']) {
            Matcher::Glob(fold(&raw).chars().collect(), raw.chars().collect())
        } else {
            let s = fold(&raw);
            if s.is_empty() {
                return;
            }
            Matcher::Sub(s)
        };
        self.terms.push(Term { m, raw, keep, mods, on_path });
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty() && !self.has_filters() && self.content.is_none()
    }

    /// Any condition other than words: extension, size, date, length, kind, attributes, folder.
    pub fn has_filters(&self) -> bool {
        !self.ext.is_empty() || !self.size.is_empty() || !self.date.is_empty() || !self.len.is_empty() || self.only_dirs.is_some() || self.attr_all != 0 || self.attr_none != 0 || self.parent.is_some() || self.infolder.is_some()
    }

    /// Something is wrong with the query text (a bad regular expression, size, date ...): show this instead of results.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The text to look for inside files (`content:`), if any.
    pub fn content(&self) -> Option<&str> {
        self.content.as_deref()
    }

    /// Is the query about names/paths at all (as opposed to content only)?
    pub fn has_name_terms(&self) -> bool {
        !self.terms.is_empty()
    }

    /// May this query be run on the index of `location` (`pc:C:`, `disk:1:2`, ...)? A `parent:`/`infolder:` path that
    /// names a drive (`C:\Users`) only applies to that drive.
    pub fn accepts_drive(&self, location: &str) -> bool {
        [&self.parent, &self.infolder].into_iter().flatten().all(|p| match &p.drive {
            None => true,
            Some(d) => location.strip_prefix("pc:").is_some_and(|l| l.eq_ignore_ascii_case(d)),
        })
    }

    /// Character ranges `(from, to)` of `name` the name terms matched, merged and sorted (for highlighting).
    pub fn highlight(&self, name: &str) -> Vec<(u32, u32)> {
        let chars: Vec<(usize, char)> = name.char_indices().collect();
        let to_char = |b: usize| chars.partition_point(|&(i, _)| i < b);
        let mut r: Vec<(usize, usize)> = Vec::new();
        for t in self.terms.iter().filter(|t| !t.on_path) {
            match &t.m {
                Matcher::Regex(re) => {
                    for m in re.find_iter(name).filter(|m| m.start() < m.end()) {
                        r.push((to_char(m.start()), to_char(m.end())));
                    }
                }
                Matcher::Sub(s) if t.mods.case => {
                    let _ = s;
                    for (p, _) in name.match_indices(t.raw.as_str()) {
                        r.push((to_char(p), to_char(p + t.raw.len())));
                    }
                }
                Matcher::Sub(s) => {
                    // fold character by character, remembering which original character each folded one came from
                    let keep = t.mods.diacritics;
                    let needle: &str = if keep { &t.keep } else { s };
                    let (mut f, mut map) = (String::new(), Vec::<usize>::new());
                    for (ci, (_, c)) in chars.iter().enumerate() {
                        let one = c.to_string();
                        for fc in (if keep { fold_keep(&one) } else { fold(&one) }).chars() {
                            f.push(fc);
                            map.push(ci);
                        }
                    }
                    let n = needle.chars().count();
                    for (p, _) in f.match_indices(needle) {
                        let a = f[..p].chars().count();
                        // accent-sensitive: `cafe` does not match the start of `cafe` + a combining mark
                        if keep && f[p + needle.len()..].chars().next().is_some_and(is_mark) {
                            continue;
                        }
                        if n > 0 && a + n <= map.len() {
                            r.push((map[a], map[a + n - 1] + 1));
                        }
                    }
                }
                Matcher::Glob(..) => {}
            }
        }
        r.sort_unstable();
        let mut out: Vec<(u32, u32)> = Vec::new();
        for (a, b) in r {
            match out.last_mut() {
                Some(l) if a as u32 <= l.1 => l.1 = l.1.max(b as u32),
                _ => out.push((a as u32, b as u32)),
            }
        }
        out
    }
}

// -- number, size and date parsing ----------------------------------------------------------------------------
fn parse_op(v: &str) -> (Cmp, &str) {
    for (p, c) in [(">=", Cmp::Ge), ("<=", Cmp::Le), (">", Cmp::Gt), ("<", Cmp::Lt), ("=", Cmp::Eq)] {
        if let Some(r) = v.strip_prefix(p) {
            return (c, r);
        }
    }
    (Cmp::Eq, v)
}

fn parse_size_one(v: &str) -> Option<u64> {
    let r = v.trim().to_lowercase();
    let end = r.find(|ch: char| !(ch.is_ascii_digit() || ch == '.')).unwrap_or(r.len());
    let n: f64 = r[..end].parse().ok()?;
    let mul: f64 = match r[end..].trim() {
        "" | "b" => 1.0,
        "k" | "kb" => 1024.0,
        "m" | "mb" => 1024.0 * 1024.0,
        "g" | "gb" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" => 1024.0f64.powi(4),
        _ => return None,
    };
    Some((n * mul) as u64)
}

/// `>10mb`, `<=1kb`, `=0`, `5mb`, or a range `1mb..10mb` (both ends included).
fn parse_size_range(v: &str) -> Option<Vec<(Cmp, u64)>> {
    if let Some((a, b)) = v.split_once("..") {
        let mut out = Vec::new();
        if !a.trim().is_empty() {
            out.push((Cmp::Ge, parse_size_one(a)?));
        }
        if !b.trim().is_empty() {
            out.push((Cmp::Le, parse_size_one(b)?));
        }
        return (!out.is_empty()).then_some(out);
    }
    let (c, r) = parse_op(v);
    Some(vec![(c, parse_size_one(r)?)])
}

fn parse_num_range(v: &str) -> Option<Vec<(Cmp, u64)>> {
    if let Some((a, b)) = v.split_once("..") {
        let mut out = Vec::new();
        if !a.trim().is_empty() {
            out.push((Cmp::Ge, a.trim().parse().ok()?));
        }
        if !b.trim().is_empty() {
            out.push((Cmp::Le, b.trim().parse().ok()?));
        }
        return (!out.is_empty()).then_some(out);
    }
    let (c, r) = parse_op(v);
    Some(vec![(c, r.trim().parse().ok()?)])
}

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// `[start, end)` seconds of the year (`2026`), month (`2026-05`) or day (`2026-05-05`) named by `v`.
fn date_period(v: &str) -> Option<(i64, i64)> {
    let parts: Vec<&str> = v.trim().split('-').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let y: i64 = parts[0].parse().ok()?;
    let m: i64 = parts.get(1).map_or(Some(1), |s| s.parse().ok())?;
    let d: i64 = parts.get(2).map_or(Some(1), |s| s.parse().ok())?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let start = days_from_civil(y, m, d) * 86400;
    let end = match parts.len() {
        3 => start + 86400,
        2 => days_from_civil(if m == 12 { y + 1 } else { y }, if m == 12 { 1 } else { m + 1 }, 1) * 86400,
        _ => days_from_civil(y + 1, 1, 1) * 86400,
    };
    Some((start, end))
}

/// `2026-05-05`, `>2026`, `<=2025-12`, or a range `2025-03..2025-06` (from the start of the first to the end of the last).
fn parse_date_range(v: &str) -> Option<(i64, i64)> {
    if let Some((a, b)) = v.split_once("..") {
        let from = if a.trim().is_empty() { i64::MIN } else { date_period(a)?.0 };
        let to = if b.trim().is_empty() { i64::MAX } else { date_period(b)?.1 };
        return Some((from, to));
    }
    let (c, r) = parse_op(v);
    let (start, end) = date_period(r)?;
    Some(match c {
        Cmp::Gt => (end, i64::MAX),
        Cmp::Ge => (start, i64::MAX),
        Cmp::Lt => (i64::MIN, start),
        Cmp::Le => (i64::MIN, end),
        Cmp::Eq => (start, end),
    })
}

fn glob(p: &[char], s: &[char]) -> bool {
    let (mut pi, mut si, mut star, mut mark) = (0usize, 0usize, usize::MAX, 0usize);
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = pi;
            mark = si;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

// -- matching ---------------------------------------------------------------------------------------------------
/// Reusable buffers of one search: the characters of a name (for wildcards) and the path of the item being tested.
#[derive(Default)]
pub(crate) struct Scratch {
    chars: Vec<char>,
    ids: Vec<u32>,
    path_folded: String,
    path_orig: String,
    built_for: usize,
}

impl Scratch {
    fn path(&mut self, ix: &Index, i: usize) {
        if self.built_for == i && !self.path_orig.is_empty() {
            return;
        }
        self.ids.clear();
        let mut c = i as u32;
        while c != 0 && c != NONE {
            self.ids.push(c);
            c = ix.parent[c as usize];
        }
        self.path_folded.clear();
        self.path_orig.clear();
        for &id in self.ids.iter().rev() {
            if !self.path_orig.is_empty() {
                self.path_folded.push('/');
                self.path_orig.push('/');
            }
            self.path_folded.push_str(ix.folded_name(id as usize));
            self.path_orig.push_str(ix.name(id));
        }
        self.built_for = i;
    }
}

/// Folders resolved once per search.
pub(crate) struct Plan<'a> {
    q: &'a Query,
    parent: Option<u32>,
    infolder: Option<u32>,
    /// per term: for a plain path term, "this item or a folder above it has the term's longest component in its name",
    /// worked out for all items in one pass. Without a separator in the term that settles the match; with one it only
    /// rules items out, so the (expensive) full path is built just for the few that are left.
    under: Vec<Option<(Vec<bool>, bool)>>,
}

impl Term {
    /// Does the term match item `i`? The position of the match in the folded name (for ranking) when it does.
    fn matches(&self, ix: &Index, i: usize, sc: &mut Scratch) -> Option<usize> {
        if self.on_path {
            sc.path(ix, i);
        }
        let (f, o): (&str, &str) = if self.on_path { (&sc.path_folded, &sc.path_orig) } else { (ix.folded_name(i), ix.name(i as u32)) };
        match &self.m {
            Matcher::Regex(re) => re.is_match(o).then_some(0),
            Matcher::Glob(folded, raw) => {
                let (pat, text) = if self.mods.case { (raw, o) } else { (folded, f) };
                sc.chars.clear();
                sc.chars.extend(text.chars());
                glob(pat, &sc.chars).then_some(0)
            }
            Matcher::Sub(s) => {
                // the common case: plain words on the folded name
                if !self.mods.case && !self.mods.diacritics && !self.mods.ww {
                    return f.find(s.as_str());
                }
                let owned;
                let (hay, needle): (&str, &str) = if self.mods.case {
                    (o, &self.raw)
                } else if self.mods.diacritics {
                    if o.is_ascii() {
                        // no accents in the name: it can only match a needle without accents, and then the plain folded name is the text
                        if self.keep != *s {
                            return None;
                        }
                        (f, s)
                    } else {
                        owned = fold_keep(o);
                        (&owned, &self.keep)
                    }
                } else {
                    (f, s)
                };
                // accent-sensitive: the match may not run into a combining mark (`cafe` is not the start of `cafe` + acute)
                let marks = self.mods.diacritics && !self.mods.case;
                hay.match_indices(needle).map(|(p, _)| p).find(|&p| {
                    let (before, after) = (hay[..p].chars().next_back(), hay[p + needle.len()..].chars().next());
                    (!marks || !after.is_some_and(is_mark)) && (!self.mods.ww || (!before.is_some_and(is_word) && !after.is_some_and(is_word)))
                })
            }
        }
    }
}

impl Index {
    pub(crate) fn plan<'a>(&self, q: &'a Query) -> Option<Plan<'a>> {
        let parent = match &q.parent {
            Some(p) => Some(self.find(&p.path).filter(|&id| self.is_dir(id))?),
            None => None,
        };
        let infolder = match &q.infolder {
            Some(p) => Some(self.find(&p.path).filter(|&id| self.is_dir(id))?),
            None => None,
        };
        let under = q
            .terms
            .iter()
            .map(|t| match &t.m {
                Matcher::Sub(s) if t.on_path && !t.mods.case && !t.mods.diacritics && !t.mods.ww && !s.contains('\0') => {
                    // every part of the term sits inside one folder or file name, so the longest part must be in some name
                    let longest = s.split('/').max_by_key(|c| c.len()).unwrap_or("");
                    (!longest.is_empty()).then(|| (self.under_word(longest), !s.contains('/')))
                }
                _ => None,
            })
            .collect();
        Some(Plan { q, parent, infolder, under })
    }

    /// For every item: does its own name contain `word`, or the name of any folder above it? (parents come first)
    fn under_word(&self, word: &str) -> Vec<bool> {
        let mut hit = vec![false; self.parent.len()];
        let finder = memchr::memmem::Finder::new(word.as_bytes());
        for off in finder.find_iter(self.folded.as_bytes()) {
            hit[self.fold_off.partition_point(|&o| o as usize <= off) - 1] = true;
        }
        for i in 1..self.parent.len() {
            let p = self.parent[i];
            if p != NONE && hit[p as usize] {
                hit[i] = true;
            }
        }
        hit
    }

    /// Every item matching `q` as `(rank, id)`. With `fast`, one substring scan over the whole folded-name blob
    /// finds the candidates of the longest plain word; otherwise every item is tested (also used to cross-check).
    pub(crate) fn collect(&self, q: &Query, fast: bool) -> Vec<(u64, u32)> {
        if q.error.is_some() {
            return Vec::new();
        }
        let Some(plan) = self.plan(q) else { return Vec::new() }; // a parent: / infolder: folder that does not exist
        let mut sc = Scratch::default();
        let mut found: Vec<(u64, u32)> = Vec::new();
        let driver = q
            .terms
            .iter()
            .filter(|t| !t.on_path)
            .filter_map(|t| if let Matcher::Sub(s) = &t.m { Some(s) } else { None })
            .filter(|s| !s.is_empty() && !s.contains('\0'))
            .max_by_key(|s| s.len());
        match driver {
            Some(word) if fast => {
                // names are separated by NUL in the blob, so a hit can never straddle two names; the blob has no case and
                // no accents, so it also finds the candidates of `case:` and `diacritics:` terms (checked by `test`)
                let finder = memchr::memmem::Finder::new(word.as_bytes());
                let blob = self.folded.as_bytes();
                let mut last = usize::MAX;
                for off in finder.find_iter(blob) {
                    let i = self.fold_off.partition_point(|&o| o as usize <= off) - 1;
                    if i == last || i == 0 {
                        continue;
                    }
                    last = i;
                    if let Some(rank) = self.test(i, &plan, &mut sc) {
                        found.push((rank, i as u32));
                    }
                }
            }
            _ => {
                for i in 1..self.parent.len() {
                    if let Some(rank) = self.test(i, &plan, &mut sc) {
                        found.push((rank, i as u32));
                    }
                }
            }
        }
        found
    }

    /// The rank of item `i` if it satisfies every part of the query. Cheap conditions first, paths last.
    pub(crate) fn test(&self, i: usize, plan: &Plan, sc: &mut Scratch) -> Option<u64> {
        let q = plan.q;
        if !self.alive(i) {
            return None;
        }
        let fl = self.flags[i];
        let dir = fl & DIR != 0;
        if q.only_dirs == Some(true) && !dir || q.only_dirs == Some(false) && dir {
            return None;
        }
        if fl & q.attr_all != q.attr_all || fl & q.attr_none != 0 {
            return None;
        }
        if !q.size.iter().all(|&(c, v)| c.test(self.size.get(i) as i128, v as i128)) {
            return None;
        }
        if !q.date.iter().all(|r| self.mtime.get(i) >= r.0 && self.mtime.get(i) < r.1) {
            return None;
        }
        if let Some(p) = plan.parent {
            if self.parent[i] != p {
                return None;
            }
        }
        if let Some(p) = plan.infolder {
            let mut c = self.parent[i];
            while c != p {
                if c == NONE || c == 0 {
                    return None;
                }
                c = self.parent[c as usize];
            }
        }
        let f = self.folded_name(i);
        if !q.ext.is_empty() && !q.ext.iter().any(|e| f.ends_with(e.as_str())) {
            return None;
        }
        if !q.len.is_empty() {
            let n = self.name(i as u32).chars().count() as i128;
            if !q.len.iter().all(|&(c, v)| c.test(n, v as i128)) {
                return None;
            }
        }
        let mut quality = 3u64;
        for (n, t) in q.terms.iter().enumerate().filter(|(_, t)| !t.on_path) {
            let pos = t.matches(self, i, sc)?;
            if n == 0 {
                if let Matcher::Sub(s) = &t.m {
                    // ranking looks at the plain folded name: for plain words the match position is already that
                    let plain = !t.mods.case && !t.mods.diacritics && !t.mods.ww;
                    let at = if plain { Some(pos) } else { f.find(s.as_str()) };
                    quality = match at {
                        Some(_) if f.len() == s.len() => 0,
                        Some(0) => 1,
                        Some(p) if !f[..p].chars().next_back().is_some_and(char::is_alphanumeric) => 2,
                        _ => 3,
                    };
                }
            }
        }
        for (n, t) in q.terms.iter().enumerate().filter(|(_, t)| t.on_path) {
            match &plan.under[n] {
                Some((under, exact)) => {
                    if !under[i] {
                        return None;
                    }
                    if !*exact {
                        t.matches(self, i, sc)?; // the word is somewhere above: now check the whole path
                    }
                }
                None => {
                    t.matches(self, i, sc)?;
                }
            }
        }
        Some(quality << 40 | (dir as u64) << 32 | f.len().min(u32::MAX as usize) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SortSpec, ATTR_HIDDEN as H, ATTR_READONLY as RO, ATTR_SYSTEM as SY, ROOT};

    fn day(y: i64, m: i64, d: i64) -> i64 {
        days_from_civil(y, m, d) * 86400
    }

    fn sample() -> Index {
        let mut i = Index::new("t", 1);
        let docs = i.add(ROOT, "docs", true, 0, 0);
        let work = i.add(docs, "work", true, 0, 0);
        i.add(work, "Report1.txt", false, 100, day(2026, 3, 10));
        i.add(work, "report22.TXT", false, 2000, day(2025, 12, 31));
        i.add(work, "my-test.rs", false, 50, day(2026, 1, 1));
        i.add(work, "my_test2.rs", false, 60, day(2026, 1, 2));
        i.add(work, "testing.rs", false, 70, day(2026, 1, 3));
        i.add(work, "test file.txt", false, 1, day(2026, 1, 4));
        i.add_attrs(docs, "café.txt", false, 10, day(2024, 5, 5), H);
        i.add_attrs(docs, "cafe.txt", false, 20, day(2024, 6, 6), SY | RO);
        let pics = i.add(ROOT, "Pictures", true, 0, 0);
        i.add(pics, "IMG_001.JPG", false, 3_000_000, day(2026, 6, 1));
        i.add_attrs(pics, "docs-photo.png", false, 5, day(2023, 2, 2), H);
        i.add(ROOT, "a_very_long_file_name_that_goes_on_and_on.dat", false, 1_000_000_000, day(2020, 1, 1));
        i
    }

    fn names(i: &Index, q: &str) -> Vec<String> {
        let mut v: Vec<String> = i.search(&Query::parse(q), 100).into_iter().map(|h| h.name).collect();
        v.sort();
        v
    }

    fn paths(i: &Index, q: &str) -> Vec<String> {
        let mut v: Vec<String> = i.search(&Query::parse(q), 100).into_iter().map(|h| h.path).collect();
        v.sort();
        v
    }

    #[test]
    fn case_modifier_standalone_and_prefix() {
        let i = sample();
        assert_eq!(names(&i, "report"), ["Report1.txt", "report22.TXT"]);
        assert_eq!(names(&i, "case:Report"), ["Report1.txt"]);
        assert_eq!(names(&i, "case:report"), ["report22.TXT"]);
        assert_eq!(names(&i, "case: Report .txt"), ["Report1.txt"]); // both terms after a standalone case:
        assert_eq!(names(&i, "case: Report nocase: .TXT"), ["Report1.txt"]); // nocase: ends it
        assert_eq!(names(&i, "case:Report .TXT"), ["Report1.txt"]); // the prefix form is for one term only
        assert!(names(&i, "case:REPORT").is_empty());
    }

    #[test]
    fn whole_word_modifier() {
        let i = sample();
        assert_eq!(names(&i, "test"), ["my-test.rs", "my_test2.rs", "test file.txt", "testing.rs"]);
        assert_eq!(names(&i, "ww:test"), ["my-test.rs", "test file.txt"]); // not testing, not my_test2 (`_` and digits are word characters)
        assert_eq!(names(&i, "ww: noww: test").len(), 4);
        assert_eq!(names(&i, "ww:file ww:test"), ["test file.txt"]);
        assert!(names(&i, "ww:tes").is_empty());
    }

    #[test]
    fn accents_are_ignored_unless_asked() {
        let i = sample();
        assert_eq!(names(&i, "cafe"), ["cafe.txt", "café.txt"]);
        assert_eq!(names(&i, "café"), ["cafe.txt", "café.txt"]); // typing the accent does not exclude the plain name either
        assert_eq!(names(&i, "CAFÉ").len(), 2);
        assert_eq!(names(&i, "diacritics:cafe"), ["cafe.txt"]);
        assert_eq!(names(&i, "diacritics:café"), ["café.txt"]);
        assert_eq!(names(&i, "diacritics: nodiacritics: cafe").len(), 2);
        assert_eq!(names(&i, "nodiacritics:cafe").len(), 2);
    }

    #[test]
    fn regex_modifier() {
        let i = sample();
        assert_eq!(names(&i, r"regex:^report\d+\.txt$"), ["Report1.txt", "report22.TXT"]); // case-insensitive by default
        assert_eq!(names(&i, r"regex:^Report\d\.txt$"), ["Report1.txt"]);
        assert!(names(&i, r"case: regex:^report\d+\.txt$").is_empty());
        assert_eq!(names(&i, r"case: regex:^report\d+\.TXT$"), ["report22.TXT"]);
        assert_eq!(names(&i, r"regex:\.rs$ regex:^my"), ["my-test.rs", "my_test2.rs"]); // terms combine with AND
        assert_eq!(names(&i, r#"regex:"t f""#), ["test file.txt"]); // a regex with a space, in quotes
        assert_eq!(names(&i, "regex: ^docs noregex: photo"), ["docs-photo.png"]); // after noregex: a plain word again
        // a regex on the path
        assert_eq!(paths(&i, r"path: regex:^docs/work/my"), ["docs/work/my-test.rs", "docs/work/my_test2.rs"]);
    }

    #[test]
    fn broken_queries_report_an_error_and_find_nothing() {
        let i = sample();
        for (q, want) in [("regex:(", "regular expression"), ("size:abc", "not a size"), ("date:yesterday", "not a date"), ("len:x", "not a length"), ("attrib:q", "unknown attribute")] {
            let parsed = Query::parse(q);
            assert!(parsed.error().is_some_and(|e| e.contains(want)), "{q}: {:?}", parsed.error());
            let r = i.search_sorted(&parsed, SortSpec::default(), 10);
            assert!(r.error.is_some_and(|e| e.contains(want)) && r.hits.is_empty() && r.total == 0, "{q}");
        }
        assert!(Query::parse("regex:^ok").error().is_none());
        // an invalid regex that needs a lot of memory is refused, not run
        assert!(Query::parse("regex:(a{1000}){1000}").error().is_some());
    }

    #[test]
    fn path_matching_with_both_separators() {
        let i = sample();
        let work: Vec<String> = ["Report1.txt", "my-test.rs", "my_test2.rs", "report22.TXT", "test file.txt", "testing.rs", "work"].iter().map(|s| s.to_string()).collect();
        assert_eq!(names(&i, "docs/work"), work); // a separator in the term means the path
        assert_eq!(names(&i, "docs\\work"), work);
        assert_eq!(names(&i, "path:work"), work); // the folder name itself and everything below
        assert_eq!(names(&i, "DOCS/WORK/report").len(), 2);
        assert_eq!(i.search(&Query::parse("path:docs"), 100).len(), 11); // docs, work, 6 files there, 2 cafes, docs-photo.png
        assert_eq!(names(&i, "path: docs nopath: png"), ["docs-photo.png"]); // docs in the path AND png in the name
        assert_eq!(names(&i, "folder: path:docs"), ["docs", "work"]);
        assert_eq!(names(&i, "pictures/img"), ["IMG_001.JPG"]);
        assert!(names(&i, "work/docs").is_empty());
    }

    #[test]
    fn attributes() {
        let i = sample();
        assert_eq!(names(&i, "attrib:h"), ["café.txt", "docs-photo.png"]);
        assert_eq!(names(&i, "attrib:s"), ["cafe.txt"]);
        assert_eq!(names(&i, "attrib:sr"), ["cafe.txt"]);
        assert_eq!(names(&i, "attrib:r"), ["cafe.txt"]);
        assert!(names(&i, "attrib:hs").is_empty());
        assert_eq!(names(&i, "file: attrib:!h").len(), 9); // 11 files, 2 hidden
        assert_eq!(names(&i, "file: attrib:-h attrib:-s").len(), 8);
        assert_eq!(names(&i, "attrib:d"), ["Pictures", "docs", "work"]);
        assert_eq!(names(&i, "attrib:H"), ["café.txt", "docs-photo.png"]); // letters in any case
        assert_eq!(i.attrs(i.find("docs/café.txt").unwrap()), H);
    }

    #[test]
    fn size_date_and_length_filters_with_ranges() {
        let i = sample();
        assert_eq!(names(&i, "size:1kb..1mb"), ["report22.TXT"]);
        assert_eq!(names(&i, "file: size:..60"), ["cafe.txt", "café.txt", "docs-photo.png", "my-test.rs", "my_test2.rs", "test file.txt"]);
        assert_eq!(names(&i, "size:>=2000 size:<=2000"), ["report22.TXT"]);
        assert_eq!(names(&i, "size:>900mb"), ["a_very_long_file_name_that_goes_on_and_on.dat"]);
        assert_eq!(names(&i, "date:2026").len(), 6);
        assert_eq!(names(&i, "date:2025-12"), ["report22.TXT"]);
        assert_eq!(names(&i, "date:2025-12-31"), ["report22.TXT"]);
        assert_eq!(names(&i, "date:2024..2025"), ["cafe.txt", "café.txt", "report22.TXT"]);
        assert_eq!(names(&i, "date:2024-06..2024-06"), ["cafe.txt"]);
        assert_eq!(names(&i, "date:>=2026-03"), ["IMG_001.JPG", "Report1.txt"]);
        assert_eq!(names(&i, "dm:<2021 file:"), ["a_very_long_file_name_that_goes_on_and_on.dat"]);
        assert_eq!(names(&i, "date:>2026-06-01 file:").len(), 0);
        assert_eq!(names(&i, "len:>40"), ["a_very_long_file_name_that_goes_on_and_on.dat"]);
        assert_eq!(names(&i, "len:=8"), ["Pictures", "cafe.txt", "café.txt"]);
        assert_eq!(names(&i, "len:<=4"), ["docs", "work"]);
        assert_eq!(names(&i, "len:13..14"), ["docs-photo.png", "test file.txt"]);
    }

    #[test]
    fn parent_and_infolder() {
        let i = sample();
        assert_eq!(names(&i, "parent:docs"), ["cafe.txt", "café.txt", "work"]);
        assert_eq!(names(&i, "parent:docs/work").len(), 6);
        assert_eq!(names(&i, "parent:docs\\work ext:rs"), ["my-test.rs", "my_test2.rs", "testing.rs"]);
        assert_eq!(names(&i, "infolder:docs").len(), 9); // work, its 6 files, the 2 cafes
        assert_eq!(names(&i, "infolder:docs ext:txt"), ["Report1.txt", "cafe.txt", "café.txt", "report22.TXT", "test file.txt"]);
        assert!(names(&i, "parent:nothing/here").is_empty());
        assert!(names(&i, "infolder:docs/café.txt").is_empty()); // a file is not a folder
        // a drive in the path: the index itself ignores it, the service asks `accepts_drive`
        assert_eq!(names(&i, "parent:C:\\docs").len(), 3);
        let q = Query::parse("parent:C:\\docs");
        assert!(q.accepts_drive("pc:C:") && q.accepts_drive("pc:c:") && !q.accepts_drive("pc:D:") && !q.accepts_drive("disk:1:2"));
        assert!(Query::parse("parent:docs").accepts_drive("pc:D:") && Query::parse("report").accepts_drive("disk:1:2"));
    }

    fn check_totals(i: &Index) {
        let mut c = i.clone();
        c.compute_folder_sizes();
        for id in 0..i.parent.len() {
            if i.alive(id) && i.flags[id] & DIR != 0 {
                assert_eq!(i.size.get(id), c.size.get(id), "folder {:?} total", i.path(id as u32));
            }
        }
    }

    #[test]
    fn folder_sizes_are_totals_and_follow_changes() {
        let mut i = sample();
        assert!(!i.has_folder_sizes());
        i.compute_folder_sizes();
        let size = |i: &Index, p: &str| i.meta(i.find(p).unwrap()).0;
        assert_eq!((size(&i, "docs"), size(&i, "docs/work"), size(&i, "Pictures")), (2311, 2281, 3_000_005));
        assert_eq!(i.meta(ROOT).0, 2311 + 3_000_005 + 1_000_000_000);
        assert_eq!(names(&i, "size:>1mb folder:"), ["Pictures"]); // folders have sizes now, so size: applies to them
        assert_eq!(names(&i, "size:>900mb").len(), 1); // only the big file: the folders are far below that
        let mut by_size = i.search_sorted(&Query::parse("folder:"), SortSpec::parse("size", true), 10).hits.into_iter().map(|h| h.name);
        assert_eq!(by_size.next().as_deref(), Some("Pictures"));

        // live changes keep the totals right
        let work = i.find("docs/work").unwrap();
        let f = i.insert(work, "new.bin", false, 1000, 5);
        assert_eq!((size(&i, "docs"), size(&i, "docs/work")), (3311, 3281));
        i.set_meta(f, 400, 6); // -600
        assert_eq!((size(&i, "docs"), size(&i, "docs/work")), (2711, 2681));
        i.insert(work, "new.bin", false, 450, 7); // same name again: refreshed, not added
        assert_eq!(size(&i, "docs/work"), 2731);
        i.set_meta(i.find("docs").unwrap(), 12345, 9); // a folder's size cannot be set
        assert_eq!(size(&i, "docs"), 2761);
        check_totals(&i);
        i.remove(f);
        assert_eq!((size(&i, "docs"), size(&i, "docs/work")), (2311, 2281));
        // a move: the file leaves one total and joins another
        let r = i.find("docs/work/Report1.txt").unwrap();
        let pics = i.find("Pictures").unwrap();
        i.rename_move(r, pics, "Moved.txt").unwrap();
        assert_eq!((size(&i, "docs"), size(&i, "Pictures")), (2211, 3_000_105));
        // a folder with content moves as a whole
        let w = i.find("docs/work").unwrap();
        i.rename_move(w, pics, "work2").unwrap();
        assert_eq!((size(&i, "docs"), size(&i, "Pictures"), size(&i, "Pictures/work2")), (30, 3_000_105 + 2181, 2181));
        check_totals(&i);
        // new folders start empty and fill up; grafted content adds up
        let mut frag = Index::new("", 0);
        let d = frag.add(ROOT, "sub", true, 0, 0);
        frag.add(d, "x.dat", false, 700, 0);
        let docs = i.find("docs").unwrap();
        i.merge(docs, &frag);
        assert_eq!((size(&i, "docs"), size(&i, "docs/sub")), (730, 700));
        // compaction and a save/load round trip keep the totals and the attributes
        i.remove(i.find("docs/sub/x.dat").unwrap());
        i.compact();
        check_totals(&i);
        assert_eq!(size(&i, "docs"), 30);
        let f = std::env::temp_dir().join(format!("blk-agg-{}.bin", std::process::id()));
        i.save(&f).unwrap();
        let j = Index::load(&f).unwrap();
        std::fs::remove_file(&f).unwrap();
        assert!(j.has_folder_sizes());
        check_totals(&j);
        assert_eq!(size(&j, "docs"), 30);
        assert_eq!(j.attrs(j.find("docs/café.txt").unwrap()), H);
        assert_eq!(j.attrs(j.find("docs/cafe.txt").unwrap()), SY | RO);
        assert_eq!(names(&j, "attrib:h"), ["café.txt", "docs-photo.png"]);
    }

    #[test]
    fn highlight_ranges() {
        let h = |q: &str, n: &str| Query::parse(q).highlight(n);
        assert_eq!(h("report", "Report1.txt"), [(0, 6)]);
        assert_eq!(h("cafe", "Café.txt"), [(0, 4)]); // the accented letter is part of the match
        assert_eq!(h("re port", "Report1"), [(0, 6)]); // touching ranges merge
        assert_eq!(h("t", "test"), [(0, 1), (3, 4)]);
        assert_eq!(h(r"regex:\d+", "report22.TXT"), [(6, 8)]);
        assert_eq!(h("case:Rep", "Report1.txt"), [(0, 3)]);
        assert!(h("case:rep", "Report1.txt").is_empty());
        assert!(h("diacritics:cafe", "Café.txt").is_empty());
        assert_eq!(h("diacritics:cafe", "cafe.txt"), [(0, 4)]);
        assert_eq!(h("ext:txt zzz", "Report1.txt"), Vec::<(u32, u32)>::new());
        assert_eq!(h("é", "Éclair"), [(0, 1)]);
        assert_eq!(h("docs/work", "work"), Vec::<(u32, u32)>::new()); // path terms are not highlighted in the name
        assert_eq!(h("ab", "ñab ab"), [(1, 3), (4, 6)]); // character offsets, not bytes
    }

    #[test]
    fn content_and_phrases_in_the_syntax() {
        let q = Query::parse("content:\"hello world\" ext:txt");
        assert_eq!(q.content(), Some("hello world"));
        assert!(q.has_filters() && !q.has_name_terms() && !q.is_empty());
        let q = Query::parse("content:needle");
        assert_eq!(q.content(), Some("needle"));
        assert!(!q.is_empty() && !q.has_filters());
        // a quoted token is a phrase, never a keyword
        let q = Query::parse("\"content:abc\"");
        assert!(q.content().is_none() && q.has_name_terms());
        assert!(Query::parse("content:").content().is_none());
        assert!(Query::parse("").is_empty() && Query::parse("   ").is_empty());
        // a phrase with a colon inside is just text
        let i = sample();
        assert!(names(&i, "\"size:big\"").is_empty());
    }

    /// `path:word` uses a one-pass shortcut; it must agree with building and searching every path.
    #[test]
    fn path_word_shortcut_agrees_with_real_paths() {
        let i = sample();
        for w in ["docs", "work", "pictures", "report", "xyz", "png", "t"] { // (words without accents: diacritics: only changes how accents count)
            let fast = i.search(&Query::parse(&format!("path:{w}")), 100).len();
            let slow = i.search(&Query::parse(&format!("diacritics: path:{w}")), 100).len(); // modifiers that skip the shortcut
            assert_eq!(fast, slow, "path:{w}");
        }
        assert_eq!(i.search(&Query::parse("path:docs"), 100).len(), 11);
        for t in ["docs/work", "work/my", "pictures/img", "s/work/rep", "docs/", "ocs/wor", "/work"] {
            let fast = i.search(&Query::parse(&format!("path:{t}")), 100).len();
            let slow = i.search(&Query::parse(&format!("diacritics: path:{t}")), 100).len();
            assert_eq!(fast, slow, "path:{t}");
        }
    }

    /// The memmem prefilter must find what testing every item finds, for every modifier.
    #[test]
    fn fast_scan_agrees_with_full_scan_for_modifiers() {
        let i = sample();
        for q in ["test", "case:Test", "case:test", "ww:test", "ww:file", "diacritics:cafe", "diacritics:café", "cafe", "regex:^my", "path:docs work", "txt ww:file", "cafe diacritics: caf", "report ext:txt", "docs/work rs", "case: Report nocase: txt", "len:>9 test", "attrib:h cafe", "parent:docs caf"] {
            let query = Query::parse(q);
            let mut fast = i.collect(&query, true);
            let mut slow = i.collect(&query, false);
            fast.sort();
            slow.sort();
            assert_eq!(fast, slow, "query {q:?}");
        }
    }

    /// Timings of the new syntax on 1M names: `cargo test --release -p block-index -- --ignored syntax_1m --nocapture`
    #[test]
    #[ignore]
    fn syntax_1m_timings() {
        let words = ["report", "invoice", "holiday", "photo", "backup", "project", "draft", "final", "notes", "archive", "src", "build", "lib", "data", "temp"];
        let exts = ["txt", "pdf", "jpg", "png", "rs", "md", "zip", "docx"];
        let mut i = Index::new("u", 1);
        let (mut n, mut dirs) = (99u64, vec![ROOT]);
        for k in 0..1_000_000u32 {
            n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let r = (n >> 24) as usize;
            if k % 20 == 0 {
                let p = dirs[r % dirs.len()];
                dirs.push(i.add(p, &format!("{}-{}", words[r % 15], k), true, 0, 0));
            } else {
                let p = dirs[(r >> 3) % dirs.len()];
                i.add_attrs(p, &format!("{}_{}_{}.{}", words[r % 15], words[(r >> 5) % 15], k, exts[(r >> 9) % 8]), false, r as u64 % 100_000, k as i64 * 3000, if r % 50 == 0 { H } else { 0 });
            }
        }
        i.compute_folder_sizes();
        let queries = ["report", "case:Report", "ww:report", "diacritics:report", "regex:^report_.*\\.pdf$", "regex:\\d{5}\\.txt$", "path:report", "report/photo", "attrib:h", "attrib:h report", "len:>30", "size:1mb..10mb", "date:2026", "parent:report-20", "infolder:report-20", "folder: size:>1mb", "regex:photo ext:jpg", "a"];
        println!("1M names:");
        for q in queries {
            let query = Query::parse(q);
            let t = std::time::Instant::now();
            let r = i.search_sorted(&query, SortSpec::default(), 200);
            println!("  {:34} {:7.1} ms  total {:>8}  {}", q, t.elapsed().as_secs_f64() * 1000.0, r.total, r.error.as_deref().unwrap_or(""));
        }
    }
}
