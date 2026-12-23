//! `totality-cli recover list|copy`: deleted files of an NTFS volume. Read-only on the source.
use std::path::{Path, PathBuf};
use totality_recover::volume::Volume as AnyVolume;
use totality_recover::source::{FileSource, Slice};
use totality_recover::verify::Verdict;
use totality_recover::{Found, Rating};

type Volume = AnyVolume<Slice<FileSource>>;

struct Options {
    mode: String,
    source: String,
    partition: Option<usize>,
    all: bool,
    deep: bool,
    carve: bool,
    resume: bool,
    types: Option<PathBuf>,
    checkpoint: Option<PathBuf>,
    offset: u64,
    length: u64,
    save_scan: Option<PathBuf>,
    load_scan: Option<PathBuf>,
    filter: Option<String>,
    ratings: Vec<Rating>,
    out: Option<PathBuf>,
}

fn parse_number(v: &str) -> Option<u64> {
    match v.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => v.parse().ok(),
    }
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut it = args.iter();
    let mode = it.next().cloned().ok_or("say what to do: list or copy")?;
    if !matches!(mode.as_str(), "list" | "copy" | "image" | "hex" | "map") {
        return Err(format!("unknown mode '{mode}': use list, copy, image, hex or map"));
    }
    let mut o = Options { mode, source: String::new(), partition: None, all: false, deep: false, carve: false, resume: false, types: None, checkpoint: None, offset: 0, length: 512, save_scan: None, load_scan: None, filter: None, ratings: vec![Rating::Intact, Rating::Likely, Rating::Partly], out: None };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--image" => o.source = it.next().cloned().ok_or("--image needs a path")?,
            "--disk" => {
                let n = it.next().ok_or("--disk needs a number")?;
                o.source = format!(r"\\.\PhysicalDrive{n}");
            }
            "--partition" => o.partition = Some(it.next().and_then(|v| v.parse().ok()).ok_or("--partition needs a number")?),
            "--all" => o.all = true,
            "--deep" => o.deep = true,
            "--carve" => o.carve = true,
            "--resume" => o.resume = true,
            "--types" => o.types = Some(PathBuf::from(it.next().ok_or("--types needs a file")?)),
            "--checkpoint" => o.checkpoint = Some(PathBuf::from(it.next().ok_or("--checkpoint needs a file")?)),
            "--offset" => o.offset = it.next().and_then(|v| parse_number(v)).ok_or("--offset needs a number (decimal or 0x...)")?,
            "--length" => o.length = it.next().and_then(|v| parse_number(v)).ok_or("--length needs a number (decimal or 0x...)")?,
            "--save-scan" => o.save_scan = Some(PathBuf::from(it.next().ok_or("--save-scan needs a file")?)),
            "--load-scan" => o.load_scan = Some(PathBuf::from(it.next().ok_or("--load-scan needs a file")?)),
            "--filter" => o.filter = Some(it.next().cloned().ok_or("--filter needs text")?.to_lowercase()),
            "--out" => o.out = Some(PathBuf::from(it.next().ok_or("--out needs a folder")?)),
            "--rating" => {
                o.ratings.clear();
                for w in it.next().ok_or("--rating needs a list")?.split(',') {
                    o.ratings.push(match w {
                        "intact" => Rating::Intact,
                        "likely" => Rating::Likely,
                        "partly" => Rating::Partly,
                        "overwritten" => Rating::Overwritten,
                        "unknown" => Rating::Unknown,
                        other => return Err(format!("unknown rating '{other}'")),
                    });
                }
            }
            other => return Err(format!("unknown option '{other}'")),
        }
    }
    if o.source.is_empty() {
        return Err("name the source with --image PATH or --disk N".into());
    }
    if o.mode == "copy" && o.out.is_none() {
        return Err("copy needs --out DIR (a folder on another drive than the source)".into());
    }
    if o.mode == "image" && o.out.is_none() {
        return Err("image needs --out FILE (a file on another drive than the source)".into());
    }
    Ok(o)
}

fn open(o: &Options) -> Result<Volume, String> {
    totality_recover::volume::open_path(&o.source, o.partition).map_err(|e| e.to_string())
}

fn selected<'a>(o: &Options, items: &'a [Found]) -> Vec<&'a Found> {
    items
        .iter()
        .filter(|f| !f.is_dir && (o.all || f.deleted))
        .filter(|f| o.filter.as_ref().is_none_or(|t| f.path.to_lowercase().contains(t)))
        .filter(|f| o.mode == "list" && o.all || o.ratings.contains(&f.rating))
        .collect()
}

fn safe(path: &str) -> PathBuf {
    let mut p = PathBuf::new();
    for part in path.split('/').filter(|s| !s.is_empty() && *s != "." && *s != "..") {
        p.push(part.chars().map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\') || (c as u32) < 32 { '_' } else { c }).collect::<String>());
    }
    p
}

fn image(o: &Options) -> i32 {
    use totality_recover::source::Source;
    let out = o.out.as_deref().unwrap();
    if let Some(why) = totality_recover::safety::same_disk(&o.source, out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))) {
        eprintln!("error: {why}");
        return 2;
    }
    let src = match FileSource::open(&o.source) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot open {}: {e}", o.source);
            return 1;
        }
    };
    // a partition of a disk can be imaged alone
    let mut whole: Box<dyn Source> = Box::new(src);
    if let Some(n) = o.partition {
        let mut probe = FileSource::open(&o.source).unwrap();
        match totality_recover::source::gpt_partitions(&mut probe).into_iter().find(|p| p.index == n) {
            Some(p) => whole = Box::new(Slice::new(FileSource::open(&o.source).unwrap(), p.offset, p.len)),
            None => {
                eprintln!("error: the disk has no partition {n}");
                return 1;
            }
        }
    }
    let mut last = 101;
    let result = totality_recover::image::copy_image(&mut *whole, out, o.resume, &mut |done, total| {
        let pct = done * 100 / total.max(1);
        if pct != last {
            last = pct;
            eprint!("\rcopying: {pct:3}%");
        }
        true
    });
    eprintln!();
    match result {
        Ok(r) => {
            let log = out.with_extension("bad.txt");
            if r.bad.is_empty() {
                eprintln!("copied {} bytes (from byte {}), no unreadable sectors", r.written, r.started_at);
                0
            } else {
                let _ = std::fs::write(&log, totality_recover::image::bad_log(&r));
                eprintln!("copied {} bytes; {} bytes could not be read and are zeros in the image; the list is in {}", r.written, r.bad_bytes(), log.display());
                1
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// `recover hex`: the bytes at a place on the disk, or on the chosen partition.
fn hex(o: &Options) -> i32 {
    use totality_recover::source::Source;
    let mut whole: Box<dyn Source> = match FileSource::open(&o.source) {
        Ok(s) => Box::new(s),
        Err(e) => {
            eprintln!("error: cannot open {}: {e}", o.source);
            return 1;
        }
    };
    if let Some(n) = o.partition {
        let mut probe = FileSource::open(&o.source).unwrap();
        match totality_recover::source::gpt_partitions(&mut probe).into_iter().find(|p| p.index == n) {
            Some(p) => whole = Box::new(Slice::new(FileSource::open(&o.source).unwrap(), p.offset, p.len)),
            None => {
                eprintln!("error: the disk has no partition {n}");
                return 1;
            }
        }
    }
    match totality_recover::view::hexdump(&mut *whole, o.offset, o.length) {
        Ok(t) => {
            print!("{t}");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

pub fn run(args: &[String]) -> i32 {
    let o = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    if o.mode == "image" {
        return image(&o);
    }
    if o.mode == "hex" {
        return hex(&o);
    }
    if let Some(out) = o.out.as_deref() {
        if let Some(why) = totality_recover::safety::same_disk(&o.source, out) {
            eprintln!("error: {why}");
            return 2;
        }
    }
    let mut vol = match open(&o) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    eprintln!("{} volume", vol.kind());
    if let Some(file) = &o.checkpoint {
        vol.set_checkpoint(file, std::time::Duration::from_secs(120));
    }
    let types = match &o.types {
        Some(file) => match std::fs::read_to_string(file).map_err(|e| e.to_string()).and_then(|t| totality_recover::carve::parse_types(&t)) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("error: {}: {e}", file.display());
                return 2;
            }
        },
        None => Vec::new(),
    };
    if o.mode == "map" {
        if vol.kind() == "APFS" {
            if let Err(e) = vol.scan(false, &mut |_, _| true) {
                eprintln!("error: {e}");
                return 1;
            }
        }
        return match vol.usage() {
            Ok(map) => {
                print!("{}", totality_recover::view::usage_map(&map, 64));
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        };
    }
    let mut scan = if let Some(file) = &o.load_scan {
        match std::fs::File::open(file).and_then(|f| totality_recover::save::load(std::io::BufReader::new(f))) {
            Ok(s) => {
                eprintln!("using the saved scan {}", file.display());
                s
            }
            Err(e) => {
                eprintln!("error: cannot read the saved scan: {e}");
                return 1;
            }
        }
    } else {
        let long = o.deep || vol.kind() == "APFS";
        let mut last = 101;
        let result = vol.scan(o.deep, &mut |done, total| {
            let pct = done * 100 / total.max(1);
            if long && pct != last {
                last = pct;
                eprint!("\rsearching the whole volume: {pct:3}%");
            }
            true
        });
        if long {
            eprintln!();
        }
        let mut scan = match result {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: reading the file table failed: {e}");
                return 1;
            }
        };
        if o.carve {
            match vol.carve_with(&types, &mut |done, total| {
            eprint!("\rsearching free space by file signature: {:3}%", done * 100 / total.max(1));
            true
        }) {
                Ok(found) => {
                    eprintln!("\n{} file(s) found by signature", found.len());
                    scan.items.extend(found);
                }
                Err(e) => eprintln!("\nsignature search failed: {e}"),
            }
        }
        if let Some(file) = &o.save_scan {
            match std::fs::File::create(file).and_then(|f| totality_recover::save::save(&scan, &mut std::io::BufWriter::new(f))) {
                Ok(()) => eprintln!("scan saved to {}", file.display()),
                Err(e) => eprintln!("warning: the scan could not be saved: {e}"),
            }
        }
        scan
    };
    eprintln!("{} file records read, {} damaged and skipped", scan.records, scan.damaged_records);
    scan.items.shrink_to_fit();
    let items = selected(&o, &scan.items);
    if o.mode == "list" {
        for f in &items {
            println!("{:<11} {:>12}  {}{}", f.rating.word(), f.size, f.path, if f.note.is_empty() { String::new() } else { format!("   [{}]", f.note) });
        }
        eprintln!("{} file(s)", items.len());
        return 0;
    }
    let out = o.out.as_deref().unwrap_or(Path::new("."));
    if let Some(why) = totality_recover::safety::same_disk(&o.source, out) {
        eprintln!("error: {why}");
        return 2;
    }
    let (mut copied, mut partial, mut failed, mut damaged) = (0, 0, 0, 0);
    for f in items {
        let dest = out.join(safe(&f.path));
        match vol.recover(f, &dest) {
            Ok(r) if r.missing == 0 => {
                let check = match &r.verdict {
                    Verdict::Damaged(why) => {
                        damaged += 1;
                        format!("  DAMAGED: {why}")
                    }
                    Verdict::Suspect(why) => {
                        damaged += 1;
                        format!("  SUSPECT: {why}")
                    }
                    Verdict::Good => "  (checked inside: whole)".to_string(),
                    Verdict::Unchecked => String::new(),
                };
                copied += 1;
                println!("ok      {:<11} {}{}", f.rating.word(), f.path, check);
            }
            Ok(r) => {
                partial += 1;
                println!("PARTIAL {:<11} {}  ({} bytes could not be read)", f.rating.word(), f.path, r.missing);
            }
            Err(e) => {
                failed += 1;
                println!("FAILED  {:<11} {}  ({e})", f.rating.word(), f.path);
            }
        }
    }
    eprintln!("copied {copied} ({damaged} of them damaged inside), partly read {partial}, failed {failed}");
    if partial + failed + damaged == 0 {
        0
    } else {
        1
    }
}
