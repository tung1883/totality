//! `totality-cli recover list|copy`: deleted files of an NTFS volume. Read-only on the source.
use std::path::{Path, PathBuf};
use totality_recover::volume::Volume as AnyVolume;
use totality_recover::fat::FatTable;
use totality_recover::raid::{Layout, Raid};
use totality_recover::source::{FileSource, Slice, Source};
use totality_recover::verify::Verdict;
use totality_recover::{Found, Rating};

type Volume = AnyVolume<Box<dyn Source>>;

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
    /// the disks of a RAID set (None for a missing one) and how it was made
    raid: Option<Vec<Option<String>>>,
    stripe: u64,
    layout: Layout,
    order: Option<Vec<usize>>,
    delay: u64,
    data_offset: u64,
    /// `image`: how many times the disk is gone over, and whether it is read from its end
    passes: u32,
    reverse: bool,
    /// NTFS: list alternate data streams too
    streams: bool,
    /// use the Nth volume of `recover volumes` (1 is the best) instead of the first that opens
    volume: Option<usize>,
    /// APFS: look at the volume as it was after this transaction (see `recover versions`)
    version: Option<u64>,
    /// `sectors`: how to list, which ranges, which unreadable stretches to intersect with
    bytes_unit: bool,
    sector_size: u64,
    ranges: Option<String>,
    bad_log: Option<PathBuf>,
    csv: bool,
    /// FAT only: which copy of the allocation table to follow
    fat: FatTable,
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
    if !matches!(mode.as_str(), "list" | "copy" | "image" | "hex" | "map" | "raid-detect" | "volumes" | "sectors" | "versions") {
        return Err(format!("unknown mode '{mode}': use list, copy, sectors, volumes, versions, image, hex, map or raid-detect"));
    }
    let mut o = Options { mode, source: String::new(), partition: None, all: false, deep: false, carve: false, resume: false, types: None, checkpoint: None, offset: 0, length: 512, save_scan: None, load_scan: None, filter: None, ratings: vec![Rating::Intact, Rating::Likely, Rating::Partly], out: None, raid: None, stripe: 64 << 10, layout: Layout::Raid5LeftSymmetric, order: None, delay: 1, data_offset: 0, passes: 1, reverse: false, streams: false, volume: None, version: None, bytes_unit: false, sector_size: 512, ranges: None, bad_log: None, csv: false, fat: FatTable::Auto };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--raid" => o.raid = Some(it.next().ok_or("--raid needs the disks, separated by commas ('-' for a missing one)")?.split(',').map(|p| (p != "-").then(|| p.to_string())).collect()),
            "--stripe" => {
                let v = it.next().ok_or("--stripe needs a size such as 64K")?;
                let (num, mult) = match v.chars().last() {
                    Some('K' | 'k') => (&v[..v.len() - 1], 1u64 << 10),
                    Some('M' | 'm') => (&v[..v.len() - 1], 1 << 20),
                    _ => (v.as_str(), 1),
                };
                o.stripe = num.parse::<u64>().map_err(|_| format!("'{v}' is not a size"))? * mult;
            }
            "--layout" => {
                let name = it.next().map(|s| s.as_str()).unwrap_or("");
                o.layout = Layout::from_name(name).ok_or_else(|| format!("--layout is one of {}", ["raid0", "raid1", "jbod", "raid4", "left-symmetric", "left-asymmetric", "right-symmetric", "right-asymmetric", "raid6-left-symmetric", "raid6-left-asymmetric", "raid6-right-symmetric", "raid6-right-asymmetric"].join(", ")))?;
            }
            "--delay" => o.delay = it.next().and_then(|v| v.parse().ok()).filter(|&d| d >= 1).ok_or("--delay needs a number of rows, 1 or more")?,
            "--data-offset" => {
                let v = it.next().ok_or("--data-offset needs a size such as 1M")?;
                let (num, mult) = match v.chars().last() {
                    Some('K' | 'k') => (&v[..v.len() - 1], 1u64 << 10),
                    Some('M' | 'm') => (&v[..v.len() - 1], 1 << 20),
                    _ => (v.as_str(), 1),
                };
                o.data_offset = num.parse::<u64>().map_err(|_| format!("'{v}' is not a size"))? * mult;
            }
            "--order" => o.order = Some(it.next().ok_or("--order needs numbers such as 2,0,1")?.split(',').map(|n| n.parse().map_err(|_| format!("'{n}' is not a disk number"))).collect::<Result<_, _>>()?),
            "--passes" => o.passes = it.next().and_then(|v| v.parse().ok()).filter(|&n| (1..=20).contains(&n)).ok_or("--passes is a number from 1 to 20")?,
            "--reverse" => o.reverse = true,
            "--streams" => o.streams = true,
            "--volume" => o.volume = Some(it.next().and_then(|v| v.parse().ok()).filter(|&n| n >= 1).ok_or("--volume needs the number of a volume from `recover volumes`, 1 or more")?),
            "--version" => o.version = Some(it.next().and_then(|v| v.parse().ok()).ok_or("--version needs a transaction number from `recover versions`")?),
            "--unit" => match it.next().map(|s| s.as_str()) {
                Some("sectors") => o.bytes_unit = false,
                Some("bytes") => o.bytes_unit = true,
                _ => return Err("--unit is sectors or bytes".into()),
            },
            "--sector-size" => o.sector_size = it.next().and_then(|v| v.parse().ok()).filter(|&n: &u64| n.is_power_of_two() && n >= 512).ok_or("--sector-size is a power of two, 512 or more")?,
            "--ranges" => o.ranges = Some(it.next().cloned().ok_or("--ranges needs A-B,C-D,... (in the unit chosen)")?),
            "--bad-log" => o.bad_log = Some(PathBuf::from(it.next().ok_or("--bad-log needs the .bad.txt file `image` wrote")?)),
            "--format" => match it.next().map(|s| s.as_str()) {
                Some("csv") => o.csv = true,
                Some("text") => o.csv = false,
                _ => return Err("--format is text or csv".into()),
            },
            "--fat" => {
                o.fat = match it.next().map(|s| s.as_str()) {
                    Some("1") => FatTable::First,
                    Some("2") => FatTable::Second,
                    Some("auto") => FatTable::Auto,
                    _ => return Err("--fat is 1, 2 or auto".into()),
                }
            }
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
    if o.source.is_empty() && o.raid.is_none() {
        return Err("name the source with --image PATH, --disk N or --raid DISK,DISK,...".into());
    }
    if o.mode == "raid-detect" && o.raid.is_none() {
        return Err("raid-detect needs --raid DISK,DISK,...".into());
    }
    if o.raid.is_some() && matches!(o.mode.as_str(), "image") {
        return Err("a RAID set cannot be imaged by this command: image the disks one by one".into());
    }
    if o.mode == "copy" && o.out.is_none() {
        return Err("copy needs --out DIR (a folder on another drive than the source)".into());
    }
    if o.mode == "image" && o.out.is_none() {
        return Err("image needs --out FILE (a file on another drive than the source)".into());
    }
    Ok(o)
}

/// The volume, and where it starts on the source (for the sector lists).
fn open(o: &Options) -> Result<(Volume, u64), String> {
    if let Some(disks) = &o.raid {
        let order = o.order.clone().unwrap_or_else(|| (0..disks.len()).collect());
        return totality_recover::volume::open_raid(disks, Raid { layout: o.layout, stripe: o.stripe, order, delay: o.delay, data_offset: o.data_offset }).map(|v| (v, 0)).map_err(|e| e.to_string());
    }
    if let Some(n) = o.volume {
        let list = totality_recover::volume::candidates(&o.source, false).map_err(|e| e.to_string())?;
        let c = list.get(n - 1).ok_or_else(|| format!("there are only {} volumes (see `recover volumes`)", list.len()))?;
        let path = o.source.clone();
        return totality_recover::volume::open_at(&|| FileSource::open(&path).map(|s| Box::new(s) as Box<dyn Source>), c.offset, c.len).map(|v| (v, c.offset)).map_err(|e| e.to_string());
    }
    totality_recover::volume::open_path_based(&o.source, o.partition).map_err(|e| e.to_string())
}

fn selected<'a>(o: &Options, items: &'a [Found]) -> Vec<&'a Found> {
    items
        .iter()
        .filter(|f| !f.is_dir && (o.all || f.deleted))
        .filter(|f| o.filter.as_ref().is_none_or(|t| f.path.to_lowercase().contains(t)))
        .filter(|f| matches!(o.mode.as_str(), "list" | "sectors") && o.all || o.ratings.contains(&f.rating))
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
    let result = totality_recover::image::copy_image_with(&mut *whole, out, o.resume, totality_recover::image::ImageOptions { passes: o.passes, reverse: o.reverse }, &mut |done, total| {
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

/// `recover versions`: the states an APFS volume was in, newest first, with how many files each lists.
fn versions(vol: &mut Volume) -> i32 {
    if vol.kind() != "APFS" {
        eprintln!("only APFS keeps earlier states of its file tree to look at; this is {}", vol.kind());
        return 1;
    }
    let list = match vol.versions(&mut |_, _| true) {
        Ok(l) if !l.is_empty() => l,
        Ok(_) => {
            eprintln!("no earlier states found");
            return 1;
        }
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    println!("{:>12}  {:>7}  {:>7}", "transaction", "files", "folders");
    for &x in list.iter().take(30) {
        match vol.scan_at(x, &mut |_, _| true) {
            Ok(s) => println!("{x:>12}  {:>7}  {:>7}", s.items.iter().filter(|f| !f.is_dir && !f.deleted).count(), s.items.iter().filter(|f| f.is_dir && !f.deleted).count()),
            Err(e) => println!("{x:>12}  ({e})"),
        }
    }
    eprintln!("use --version TRANSACTION with list, copy or sectors to work on one of these states");
    0
}

/// `recover volumes`: what is on the disk and how good each volume looks.
fn volumes(o: &Options) -> i32 {
    eprintln!("opening and measuring every volume found{}", if o.deep { " (every 4 KB: this reads the whole disk)" } else { "" });
    match totality_recover::volume::candidates(&o.source, o.deep) {
        Ok(list) if !list.is_empty() => {
            println!("{:>2}  {:>14} {:>12}  {:<8} {:>8} {:>10}", "#", "starts at", "size", "kind", "items", "verified");
            for (i, c) in list.iter().enumerate() {
                let q = &c.quality;
                let verified = if q.sampled == 0 { "-".to_string() } else { format!("{} of {}", q.verified, q.sampled) };
                println!("{:>2}  {:>14} {:>12}  {:<8} {:>8} {:>10}", i + 1, c.offset, c.len, c.kind, if q.opened { q.items.to_string() } else { "-".into() }, verified);
            }
            eprintln!("use --volume N with list, copy, map or sectors to work on one of them");
            0
        }
        Ok(_) => {
            eprintln!("no volume found");
            1
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// `recover sectors`: where each selected file lies on the disk (or image), as sectors or bytes, optionally only inside some ranges and
/// only the files that touch unreadable stretches from the bad-sector log of `image`.
fn sectors(o: &Options, vol: &Volume, base: u64, items: &[&Found]) -> i32 {
    use totality_recover::fragments::{format_csv, format_text, parse_bad_log, parse_ranges, within, Row, Unit};
    let unit = if o.bytes_unit { Unit::Bytes } else { Unit::Sectors(o.sector_size) };
    let ranges = match o.ranges.as_deref().map(|r| parse_ranges(r, o.sector_size, o.bytes_unit)) {
        Some(Ok(r)) => Some(r),
        Some(Err(e)) => {
            eprintln!("error: --ranges: {e}");
            return 2;
        }
        None => None,
    };
    let bad = match &o.bad_log {
        Some(f) => match std::fs::read_to_string(f).map_err(|e| e.to_string()).and_then(|t| parse_bad_log(&t)) {
            Ok(b) => Some(b),
            Err(e) => {
                eprintln!("error: {}: {e}", f.display());
                return 2;
            }
        },
        None => None,
    };
    let mut rows = Vec::new();
    let mut skipped = 0;
    for f in items {
        let mut frags = match vol.fragments(f) {
            Ok(v) => v,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        for fr in &mut frags {
            fr.offset += base;
        }
        if let Some(r) = &ranges {
            frags = within(&frags, r);
        }
        if let Some(b) = &bad {
            frags = within(&frags, b);
        }
        if (ranges.is_some() || bad.is_some()) && frags.is_empty() {
            continue;
        }
        rows.push(Row { path: f.path.clone(), size: f.size, fragments: frags });
    }
    print!("{}", if o.csv { format_csv(&rows, unit) } else { format_text(&rows, unit) });
    eprintln!("{} file(s){}", rows.len(), if skipped > 0 { format!(", {skipped} left out (their data cannot be copied by this version)") } else { String::new() });
    0
}

/// Tries the likely settings of a RAID set and prints the best ones; the first line is what to give to `--stripe`, `--layout` and `--order`.
fn raid_detect(o: &Options) -> i32 {
    let disks = o.raid.as_ref().unwrap();
    eprintln!("trying the likely settings of {} disks; this reads the start of every disk many times", disks.len());
    match totality_recover::volume::detect_raid(disks) {
        Ok(ranked) if !ranked.is_empty() => {
            for (cfg, score) in ranked.iter().take(5) {
                let layout = cfg.layout.name();
                let order: Vec<String> = cfg.order.iter().map(|n| n.to_string()).collect();
                println!("score {score:>5}  --layout {layout} --stripe {}K --order {}{}", cfg.stripe >> 10, order.join(","), if cfg.data_offset > 0 { format!(" --data-offset {}K", cfg.data_offset >> 10) } else { String::new() });
            }
            0
        }
        Ok(_) => {
            eprintln!("no setting gave a volume that could be read; check the disks and their number");
            1
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// `recover make-type --ext a,b --samples DIR [--out FILE]` and `recover test-type --types FILE --file PATH`: signatures for the search by file type.
fn type_tools(args: &[String]) -> i32 {
    use totality_recover::carve;
    let mut it = args.iter();
    let mode = it.next().map(|s| s.as_str()).unwrap_or("");
    let (mut ext, mut dir, mut out, mut types, mut file) = (None, None, None, None, None);
    while let Some(a) = it.next() {
        let v = it.next().cloned();
        match (a.as_str(), v) {
            ("--ext", Some(v)) => ext = Some(v),
            ("--samples", Some(v)) => dir = Some(PathBuf::from(v)),
            ("--out", Some(v)) => out = Some(PathBuf::from(v)),
            ("--types", Some(v)) => types = Some(PathBuf::from(v)),
            ("--file", Some(v)) => file = Some(PathBuf::from(v)),
            (other, _) => {
                eprintln!("error: unknown option or missing value: {other}");
                return 2;
            }
        }
    }
    if mode == "make-type" {
        let (Some(ext), Some(dir)) = (ext, dir) else {
            eprintln!("error: make-type needs --ext NAME[,NAME] and --samples DIR");
            return 2;
        };
        let mut samples: Vec<Vec<u8>> = Vec::new();
        match std::fs::read_dir(&dir) {
            Ok(rd) => {
                for e in rd.flatten().filter(|e| e.path().is_file()) {
                    // only the start and the end of a sample matter; a big file is read whole all the same (samples are meant to be small)
                    match std::fs::read(e.path()) {
                        Ok(b) => samples.push(b),
                        Err(e) => eprintln!("warning: {e}"),
                    }
                }
            }
            Err(e) => {
                eprintln!("error: {}: {e}", dir.display());
                return 1;
            }
        }
        let refs: Vec<&[u8]> = samples.iter().map(|s| s.as_slice()).collect();
        let first_ext = ext.split(',').next().unwrap_or("").to_string();
        return match carve::signature_from_samples(&refs, &first_ext) {
            Ok(t) => {
                let line = t.to_line();
                println!("{line}");
                if let Some(out) = out {
                    if let Err(e) = std::fs::write(&out, format!("{line}\n")) {
                        eprintln!("error: {}: {e}", out.display());
                        return 1;
                    }
                    eprintln!("written to {}", out.display());
                }
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        };
    }
    let (Some(types), Some(file)) = (types, file) else {
        eprintln!("error: test-type needs --types FILE and --file PATH");
        return 2;
    };
    let parsed = match std::fs::read_to_string(&types).map_err(|e| e.to_string()).and_then(|t| carve::parse_types(&t)) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: {}: {e}", types.display());
            return 2;
        }
    };
    let data = match std::fs::read(&file) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: {}: {e}", file.display());
            return 1;
        }
    };
    let mut any = false;
    for t in &parsed {
        let r = carve::test_type(t, &data, 512);
        let verdict = match (r.matched, r.length) {
            (true, Some(l)) if l == data.len() => format!("matches, and the file ends where the type says ({l} bytes)"),
            (true, Some(l)) => format!("matches; the type would end the file at byte {l} of {}", data.len()),
            (true, None) => "its start matches, but no end was found (footer missing, or shorter than min)".to_string(),
            _ => "does not match the start of the file".to_string(),
        };
        any |= r.matched && r.length.is_some();
        println!("{:<8} {verdict}", t.ext);
    }
    if any { 0 } else { 1 }
}

pub fn run(args: &[String]) -> i32 {
    if matches!(args.first().map(|s| s.as_str()), Some("make-type" | "test-type")) {
        return type_tools(args);
    }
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
    if o.mode == "raid-detect" {
        return raid_detect(&o);
    }
    if o.mode == "volumes" {
        return volumes(&o);
    }
    if let Some(out) = o.out.as_deref() {
        let sources: Vec<&str> = match &o.raid {
            Some(disks) => disks.iter().flatten().map(|s| s.as_str()).collect(),
            None => vec![o.source.as_str()],
        };
        for s in sources {
            if let Some(why) = totality_recover::safety::same_disk(s, out) {
                eprintln!("error: {why}");
                return 2;
            }
        }
    }
    let (mut vol, base) = match open(&o) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    eprintln!("{} volume", vol.kind());
    if o.mode == "versions" {
        return versions(&mut vol);
    }
    vol.set_streams(o.streams);
    if let Err(e) = vol.set_fat_table(o.fat) {
        eprintln!("error: {e}");
        return 2;
    }
    if let Some(report) = vol.fat_report() {
        eprintln!("{report}");
    }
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
        let mut report = |done: u64, total: u64| {
            let pct = done * 100 / total.max(1);
            if long && pct != last {
                last = pct;
                eprint!("\rsearching the whole volume: {pct:3}%");
            }
            true
        };
        let result = match o.version {
            Some(x) => vol.scan_at(x, &mut report),
            None => vol.scan(o.deep, &mut report),
        };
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
    if o.mode == "sectors" {
        return sectors(&o, &vol, base, &items);
    }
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
