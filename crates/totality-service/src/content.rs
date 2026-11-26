//! Searching inside files (`content:text`): run on demand over the files the other parts of the query leave, in the
//! background, with progress and matches streamed to the UI as `search:content` events. Nothing is indexed.
use super::*;
use std::io::Read;

/// Files are read up to this many bytes (a Mac file larger than this is skipped).
pub const MAX_READ: u64 = 64 * 1024 * 1024;
/// Without any other condition, content search refuses to start on more files than this.
pub const CAP_BARE: usize = 5_000;
/// With a name, extension, folder, size or date condition, up to this many files are looked into.
pub const CAP_FILTERED: usize = 100_000;

/// The text of a file's bytes, or `None` when it looks binary. UTF-8 (with or without BOM) and UTF-16 with a BOM
/// are read; anything else with a NUL byte in its first 8 KB is binary.
pub fn decode_text(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return Some(String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return Some(String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>()));
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// Does the file hold `needle_lower` (already lower case)? Case-insensitive; binary and unreadable files do not.
fn file_has(svc: &Service, hit: &SearchHit, needle_lower: &str) -> bool {
    // a PC drive, or a folder registered as a test location (`dir:...`), is read in place
    let local: Option<PathBuf> = match parse_loc(&hit.location) {
        Ok(Loc::Pc(drive)) => Service::pc_path(&drive, &hit.path).ok(),
        _ => svc.inner.dir_roots.lock().unwrap().get(&hit.location).map(|root| root.join(hit.path.replace('/', "\\"))),
    };
    let bytes = match local {
        Some(p) => {
            let Ok(f) = std::fs::File::open(p) else { return false };
            let mut v = Vec::new();
            if f.take(MAX_READ).read_to_end(&mut v).is_err() {
                return false;
            }
            v
        }
        None => match svc.read_bytes(&hit.location, &hit.path, MAX_READ) {
            Ok(v) => v,
            Err(_) => return false,
        },
    };
    decode_text(&bytes).is_some_and(|t| t.to_lowercase().contains(needle_lower))
}

impl Service {
    /// `content:` query: the candidates are the files the rest of the query leaves. Returns the page the UI shows
    /// first (candidate count, no hits yet, `content_job`); the matches follow as events.
    pub(crate) fn content_page(&self, q: &Query, text: &str, slots: Vec<(String, Arc<Slot>)>, spec: SortSpec) -> SearchPage {
        let cap = if q.has_filters() || q.has_name_terms() { CAP_FILTERED } else { CAP_BARE };
        let labels_ranges = |h: &totality_index::Hit, loc: &str| SearchHit { location: loc.to_string(), path: h.path.clone(), name: h.name.clone(), is_dir: h.is_dir, size: h.size, mtime: h.mtime, ranges: q.highlight(&h.name).into_iter().map(|(a, b)| [a, b]).collect() };
        let mut total = 0usize;
        let mut files: Vec<SearchHit> = Vec::new();
        for (loc, slot) in &slots {
            if let Some(idx) = slot.idx.read().unwrap().as_ref() {
                let r = idx.search_sorted_in(q, spec, cap + 1, crate::index_root(loc));
                total += r.total;
                files.extend(r.hits.iter().filter(|h| !h.is_dir).map(|h| labels_ranges(h, loc)));
            }
        }
        if total > cap {
            let how = if q.has_filters() || q.has_name_terms() { "narrow it with a stricter name, ext:, folder:, size: or date:" } else { "add a file name part, ext:, parent:, size: or date: so fewer files have to be opened" };
            return SearchPage { total, hits: Vec::new(), error: Some(format!("{total} items match the rest of the search, too many to look inside; {how}")), content_job: None };
        }
        if files.is_empty() {
            return SearchPage { total: 0, hits: Vec::new(), error: None, content_job: None };
        }
        let job = self.inner.next_job.fetch_add(1, Ordering::SeqCst);
        let cancel = CancelToken::new();
        self.inner.jobs.lock().unwrap().insert(job, cancel.clone());
        let (svc, needle) = (self.clone(), text.to_lowercase());
        let n = files.len();
        std::thread::spawn(move || svc.run_content_search(job, files, needle, cancel));
        SearchPage { total: n, hits: Vec::new(), error: None, content_job: Some(job) }
    }

    fn run_content_search(&self, job: u64, files: Vec<SearchHit>, needle: String, cancel: CancelToken) {
        let total = files.len();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let scanned = std::sync::atomic::AtomicUsize::new(0);
        let found: Mutex<Vec<SearchHit>> = Mutex::new(Vec::new());
        let mut matches = 0usize;
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    if i >= total || cancel.is_cancelled() {
                        return;
                    }
                    if file_has(self, &files[i], &needle) {
                        found.lock().unwrap().push(files[i].clone());
                    }
                    scanned.fetch_add(1, Ordering::SeqCst);
                });
            }
            // report about every 100 ms until every worker is done
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
                let batch: Vec<SearchHit> = std::mem::take(&mut *found.lock().unwrap());
                matches += batch.len();
                let done = cancel.is_cancelled() || scanned.load(Ordering::SeqCst) >= total;
                if !batch.is_empty() || !done {
                    self.emit("search:content", json!({"job": job, "scanned": scanned.load(Ordering::SeqCst), "total": total, "matches": matches, "hits": batch, "done": false}));
                }
                if done {
                    break;
                }
            }
        });
        let rest: Vec<SearchHit> = std::mem::take(&mut *found.lock().unwrap());
        matches += rest.len();
        self.inner.jobs.lock().unwrap().remove(&job);
        self.emit("search:content", json!({"job": job, "scanned": scanned.load(Ordering::SeqCst), "total": total, "matches": matches, "hits": rest, "done": true, "cancelled": cancel.is_cancelled()}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_decoding_and_binary_detection() {
        assert_eq!(decode_text(b"hello").as_deref(), Some("hello"));
        assert_eq!(decode_text(b"\xEF\xBB\xBFhi there").as_deref(), Some("hi there")); // UTF-8 BOM dropped
        let le: Vec<u8> = [0xFF, 0xFE].into_iter().chain("h\u{e9}llo".encode_utf16().flat_map(|u| u.to_le_bytes())).collect();
        assert_eq!(decode_text(&le).as_deref(), Some("h\u{e9}llo"));
        let be: Vec<u8> = [0xFE, 0xFF].into_iter().chain("w\u{f6}rld".encode_utf16().flat_map(|u| u.to_be_bytes())).collect();
        assert_eq!(decode_text(&be).as_deref(), Some("w\u{f6}rld"));
        assert_eq!(decode_text(b"abc\0def"), None); // a NUL in the first 8 KB: binary
        let mut late = vec![b'a'; 9000];
        late.push(0);
        assert!(decode_text(&late).is_some()); // a NUL after the first 8 KB does not make it binary
        assert_eq!(decode_text(b"\xFF\xFE").as_deref(), Some("")); // an empty UTF-16 file
        assert_eq!(decode_text(b"").as_deref(), Some(""));
    }
}
