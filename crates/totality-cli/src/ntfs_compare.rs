//! `totality-cli ntfs-compare <drive>`: scan a drive from its `$MFT` and by walking it, then compare. Needs an
//! elevated shell. Exit code 0 = the item sets differ by under 0.5 %, 1 = more, 2 = not elevated / not NTFS.
use totality_index::Index;
use totality_win::ntfs::{self, NtfsError};
use totality_win::walk::{self, WalkOptions};
use std::collections::HashSet;
use std::path::Path;
use std::time::Instant;

const SAMPLE: usize = 2000;
const SHOW: usize = 25;

fn mb(b: u64) -> String {
    format!("{} MB", b / (1 << 20))
}

fn paths(ix: &Index) -> HashSet<String> {
    (1..=ix.count() as u32).map(|i| ix.path(i).to_lowercase()).collect()
}

fn show(title: &str, mut only: Vec<&String>) {
    only.sort();
    // the topmost missing items explain the rest: everything below a missing folder is missing too
    let set: HashSet<&str> = only.iter().map(|p| p.as_str()).collect();
    let tops: Vec<&&String> = only.iter().filter(|p| p.rfind('/').is_none_or(|i| !set.contains(&p[..i]))).collect();
    println!("{title}: {} topmost (parent not itself missing):", tops.len());
    for p in tops.iter().take(SHOW) {
        println!("    top {p}");
    }
    let dollar = only.iter().filter(|p| p.split('/').any(|c| c.starts_with('$'))).count();
    println!("{title}: {} paths ({dollar} with a `$` component: metafiles or excluded system folders)", only.len());
    for p in only.iter().take(SHOW) {
        println!("    {p}");
    }
    if only.len() > SHOW {
        println!("    ... {} more", only.len() - SHOW);
    }
}

/// 20 scans cancelled mid-way: no handle may leak and each cancel must be answered quickly.
fn leak_check(letter: &str) -> i32 {
    let opts = WalkOptions::default();
    let before = totality_win::handle_count();
    let mut worst = 0u128;
    for round in 0..20 {
        let started = Instant::now();
        let due = std::time::Duration::from_millis(200 + 20 * round);
        // ms (since `started`) at which the scan first saw the cancel request; 0 = not yet
        let asked = std::sync::atomic::AtomicU64::new(0);
        let cancelled = || {
            let ms = started.elapsed().as_millis() as u64;
            if started.elapsed() >= due {
                let _ = asked.compare_exchange(0, ms.max(1), std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed);
                true
            } else {
                false
            }
        };
        let r = ntfs::scan(letter, "leak", 1, &opts, &cancelled, &|_| {});
        match r {
            Err(NtfsError::Cancelled) => {}
            other => {
                println!("round {round}: expected Cancelled, got {:?}", other.map(|i| i.count()));
                return 1;
            }
        }
        worst = worst.max((started.elapsed().as_millis() as u64).saturating_sub(asked.load(std::sync::atomic::Ordering::Relaxed)) as u128);
    }
    let after = totality_win::handle_count();
    println!("leak check: 20 cancelled scans, handles {before} -> {after}, slowest cancel {worst} ms");
    if after <= before + 2 && worst < 1000 {
        println!("RESULT: OK");
        0
    } else {
        println!("RESULT: HANDLE LEAK OR SLOW CANCEL");
        1
    }
}

pub fn run(args: &[String]) -> i32 {
    let Some(drive) = args.first() else {
        eprintln!("usage: totality-cli ntfs-compare <drive>   e.g. C:   (run from an administrator shell)");
        return 2;
    };
    if !totality_win::is_admin() {
        eprintln!("ntfs-compare needs an administrator shell (the volume is opened read-only, but Windows requires admin rights for that).");
        return 2;
    }
    let letter = match ntfs::drive_of_root(Path::new(drive)) {
        Some(l) => l,
        None => {
            eprintln!("not a drive: {drive}");
            return 2;
        }
    };
    if args.iter().any(|a| a == "--leak-check") {
        return leak_check(&letter);
    }
    let opts = WalkOptions::default();
    let never = || false;
    let ws0 = totality_win::working_set_bytes();
    println!("== NTFS fast scan of {letter}");
    let (a, st) = match ntfs::scan_with_stats(&letter, "cmp", 1, &opts, &never, &|_| {}) {
        Ok(r) => r,
        Err(NtfsError::NeedsAdmin | NtfsError::NotNtfs) => {
            eprintln!("{letter} cannot be read as NTFS here.");
            return 2;
        }
        Err(e) => {
            eprintln!("NTFS scan failed: {e}");
            return 1;
        }
    };
    println!(
        "items {}  records {} (in use {}, torn {})  read {} in {} ms  parse {} ms  assemble {} ms  TOTAL {} ms  ({:.0} items/s)",
        st.items, st.records, st.in_use, st.corrupt, mb(st.bytes_read), st.read_ms, st.parse_ms, st.assemble_ms, st.total_ms,
        st.items as f64 / (st.total_ms.max(1) as f64 / 1000.0)
    );
    let mut a = a;
    let before = a.memory_bytes() as u64;
    a.shrink();
    println!("index memory: {} as built, {} after shrink()", mb(before), mb(a.memory_bytes() as u64));
    println!("memory: working set {} before, {} after (final index {})", mb(st.working_set_before), mb(st.working_set_after), mb(a.memory_bytes() as u64));

    println!("== walk of {letter}\\");
    let ws1 = totality_win::working_set_bytes();
    let t = Instant::now();
    let b = match walk::walk(Path::new(&format!("{letter}\\")), "cmp", 1, &opts, &never, &|_| {}) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("walk failed: {e}");
            return 1;
        }
    };
    let walk_ms = t.elapsed().as_millis();
    println!("items {}  TOTAL {} ms  ({:.0} items/s)  working set {} -> {}", b.count(), walk_ms, b.count() as f64 / (walk_ms.max(1) as f64 / 1000.0), mb(ws1), mb(totality_win::working_set_bytes()));
    let _ = ws0;

    println!("== comparison");
    let (sa, sb) = (paths(&a), paths(&b));
    let only_a: Vec<&String> = sa.difference(&sb).collect();
    let only_b: Vec<&String> = sb.difference(&sa).collect();
    show("only in the NTFS scan", only_a.clone());
    show("only in the walk", only_b.clone());
    let total = sa.len().max(sb.len()).max(1);
    let diff = only_a.len() + only_b.len();
    let pct = diff as f64 * 100.0 / total as f64;
    println!("difference: {diff} of {total} items = {pct:.3} %");

    // size / mtime / attributes of a random sample of items both found
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (mut seed, mut checked, mut bad_size, mut bad_time, mut bad_attr, mut bad_dir) = (0x9E37_79B9_7F4A_7C15u64, 0, 0, 0, 0, 0);
    let mut examples = Vec::new();
    for _ in 0..SAMPLE * 3 {
        if checked >= SAMPLE {
            break;
        }
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let id = 1 + ((seed >> 33) as u32 % b.count().max(1) as u32);
        let p = b.path(id);
        let Some(ia) = a.find(&p) else { continue };
        checked += 1;
        let ((sz_a, mt_a), (sz_b, mt_b)) = (a.meta(ia), b.meta(id));
        let recent = mt_a.max(mt_b) > now - 600; // being written while the scans ran
        let mut why = Vec::new();
        if a.is_dir(ia) != b.is_dir(id) {
            bad_dir += 1;
            why.push("dir/file");
        }
        if !b.is_dir(id) && sz_a != sz_b && !recent {
            bad_size += 1;
            why.push("size");
        }
        if mt_a != mt_b && !recent {
            bad_time += 1;
            why.push("mtime");
        }
        if a.attrs(ia) != b.attrs(id) {
            bad_attr += 1;
            why.push("attrs");
        }
        if !why.is_empty() && examples.len() < 10 {
            examples.push(format!("    {p}: {} (ntfs size {sz_a} mtime {mt_a} attrs {}; walk size {sz_b} mtime {mt_b} attrs {})", why.join("+"), a.attrs(ia), b.attrs(id)));
        }
    }
    println!("sample of {checked} common paths: {bad_dir} dir/file mismatches, {bad_size} size, {bad_time} mtime, {bad_attr} attribute differences (files changed in the last 10 minutes excluded from size/mtime)");
    for e in examples {
        println!("{e}");
    }
    if pct < 0.5 {
        println!("RESULT: OK");
        0
    } else {
        println!("RESULT: DIFFERENCE TOO LARGE");
        1
    }
}
