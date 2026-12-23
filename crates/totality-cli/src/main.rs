#[cfg(windows)]
mod ntfs_compare;
#[cfg(windows)]
mod pipe_search;
mod recover_cmd;

use totality_core::btree::{BTree, SKey};
use totality_core::checksum::check_cksum;
use totality_core::check::walk_tree;
use totality_core::device::{BlockDevice, FileDevice};
use totality_core::fs::Fs;
use totality_core::volume::{off, Volume};
use totality_core::{rd, Result, INODE_MAINTAIN_DIR_STATS, R_DIR_STATS, ROOT_INO};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;

const USAGE: &str = "usage:
  totality-cli disks                                   list physical disks (read-only query)
  totality-cli inspect (--image PATH | --disk N [--partition P])
  totality-cli ls  <source> [FOLDER]
  totality-cli get <source> SRC DEST                   (SRC is a file on the volume)
  totality-cli put <source> LOCAL [DEST_FOLDER] [--now NS]   (WRITES; on a disk also needs --i-have-a-backup)
  totality-cli rm  <source> VOLUME_PATH [--now NS]           (WRITES; same rule)
  totality-cli search <source> QUERY...                  index the volume and search it (words, \"phrase\", ext:, size:, date:, folder:, file:)
  totality-cli search --pipe [--json] [--limit N] [--scope everywhere|pc|mac] [--sort name|path|size|date|ext] [--desc] QUERY...
                                                   ask a RUNNING Totality (all PC drives and Mac disks it indexes); exit 0 results, 1 none, 2 Totality not running
  totality-cli recover list|copy (--image PATH | --disk N) [--partition P] [--fat 1|2|auto] [--deep] [--carve] [--types FILE] [--checkpoint FILE] [--save-scan FILE | --load-scan FILE] [--all] [--filter TEXT] [--rating intact,likely,partly,overwritten,unknown] [--out DIR]
                                                   lists deleted files with a rating of how much is still there, or copies them to DIR (never writes to the source).
                                                   NTFS, FAT, exFAT, ext2/3/4, HFS+, btrfs, APFS; --deep also searches the whole volume for what the file system no longer lists;
                                                   --fat chooses the copy of a FAT volume's allocation table (default: the better one)
  totality-cli recover list|copy --raid DISK,DISK,... [--layout left-symmetric|left-asymmetric|right-symmetric|right-asymmetric|raid0|raid1] [--stripe 64K] [--order 1,2,0] ...
                                                   the same on a RAID set made of disk images or disks ('-' for a missing disk)
  totality-cli recover volumes (--image PATH | --disk N) [--deep]
                                                   lists the volumes on a disk with how good each looks (files found, how many sampled files come out whole); --volume N picks one in the other commands
  totality-cli recover versions (--image PATH | --disk N)
                                                   APFS: the earlier states of the volume (a transaction number each, with its file count); --version N with list, copy or sectors works on one
  totality-cli recover sectors (--image PATH | --disk N | --raid ...) [--volume N] [--all] [--filter TEXT] [--unit sectors|bytes] [--sector-size 512] [--ranges A-B,...] [--bad-log FILE.bad.txt] [--format text|csv]
                                                   where each file lies on the disk: for a partial clone, or only the files touching some sectors or the unreadable stretches of an image copy
  totality-cli recover raid-detect --raid DISK,DISK,...
                                                   tries the likely settings of a RAID set and prints the best ones
  totality-cli recover make-type --ext NAME[,NAME] --samples DIR [--out FILE]
                                                   makes a file type for the signature search from sample files (the common start, the common end)
  totality-cli recover test-type --types FILE --file PATH
                                                   says whether the types in FILE match a file and where they would end it
  totality-cli recover hex (--image PATH | --disk N) [--partition P] [--offset N] [--length N]
                                                   shows the bytes at a place (numbers decimal or 0x...), read-only
  totality-cli recover map (--image PATH | --disk N) [--partition P] [--deep]
                                                   shows which parts of the volume are in use
  totality-cli recover scan|recover ... --streams: NTFS also lists alternate data streams as file:stream
  totality-cli recover image (--image PATH | --disk N) [--partition P] --out FILE [--resume | --passes N [--reverse]]
                                                   copies a disk or partition into an image file, reading around damage: unreadable sectors become zeros and are listed in FILE.bad.txt; --resume continues a stopped copy; --passes N goes over a failing drive N times (bad stretches are left for the later passes, which retry them more often), --reverse reads from the end of the disk and then against the direction of the pass before
  totality-cli ntfs-compare <drive>                    scan a PC drive from its NTFS file table and by walking, then compare (administrator shell)
<source> is --image PATH or --disk N [--partition P]; disks need an elevated shell.";

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn run() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let cmd = args.remove(0);
    if cmd == "recover" {
        std::process::exit(recover_cmd::run(&args));
    }
    #[cfg(windows)]
    if cmd == "ntfs-compare" {
        std::process::exit(ntfs_compare::run(&args));
    }
    #[cfg(windows)]
    if cmd == "search" && args.iter().any(|a| a == "--pipe") {
        std::process::exit(pipe_search::run(&args));
    }
    let (mut image, mut disk, mut part, mut now, mut backup) = (None, None, 2u32, None, false);
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--image" => image = it.next(),
            "--disk" => disk = it.next().and_then(|v| v.parse::<u32>().ok()),
            "--partition" => part = it.next().and_then(|v| v.parse().ok()).unwrap_or(part),
            "--now" => now = it.next().and_then(|v| v.parse::<u64>().ok()),
            "--i-have-a-backup" => backup = true,
            _ => rest.push(a),
        }
    }
    let writes = matches!(cmd.as_str(), "put" | "rm");
    if cmd == "disks" {
        return list_disks();
    }
    if let Some(image) = image {
        let dev = FileDevice::open(&image, writes)?;
        return exec(&cmd, dev, format!("{image}.undo").into(), rest, now);
    }
    let Some(disk) = disk else { usage() };
    disk_exec(&cmd, disk, part, writes, backup, rest, now)
}

#[cfg(windows)]
fn list_disks() -> Result<()> {
    for d in totality_win::list_disks() {
        println!(
            "disk {}: {} {:.1} GB{}{}",
            d.number,
            if d.name.is_empty() { "(unnamed)" } else { &d.name },
            d.size as f64 / 1e9,
            if d.usb { " [USB]" } else { "" },
            if totality_win::is_admin() { "" } else { " (partition info needs an elevated shell)" }
        );
        for p in &d.partitions {
            println!(
                "    partition {}: offset {} size {:.2} GB{}",
                p.number,
                p.offset,
                p.length as f64 / 1e9,
                if p.gpt_apfs { "  <- APFS" } else { "" }
            );
        }
    }
    match totality_win::winfsp_install_dir() {
        Some(d) => println!("WinFsp: installed ({})", d.display()),
        None => println!("WinFsp: not installed (Mount as drive stays disabled)"),
    }
    Ok(())
}

#[cfg(not(windows))]
fn list_disks() -> Result<()> {
    Err(totality_core::Error::apfs("disk access is Windows-only"))
}

#[cfg(windows)]
fn disk_exec(cmd: &str, disk: u32, part: u32, writes: bool, backup: bool, rest: Vec<String>, now: Option<u64>) -> Result<()> {
    if writes && !backup {
        return Err(totality_core::Error::apfs(
            "writing to a physical disk needs --i-have-a-backup (the real-disk path is untested until you run the checklist)",
        ));
    }
    let dev = totality_win::RawDevice::open(disk, part, writes)?;
    std::fs::create_dir_all(totality_win::app_dir())?;
    exec(cmd, dev, totality_win::disk_journal(disk), rest, now)
}

#[cfg(not(windows))]
fn disk_exec(_: &str, _: u32, _: u32, _: bool, _: bool, _: Vec<String>, _: Option<u64>) -> Result<()> {
    Err(totality_core::Error::apfs("disk access is Windows-only; use --image"))
}

fn exec<D: BlockDevice>(cmd: &str, dev: D, journal: PathBuf, rest: Vec<String>, now: Option<u64>) -> Result<()> {
    match cmd {
        "inspect" => inspect(dev),
        "ls" => {
            let mut fs = Fs::open(dev, journal)?;
            let ino = fs.resolve(rest.first().map(String::as_str).unwrap_or("/"))?;
            for e in fs.listdir(ino)? {
                let info = fs.inode(e.ino)?;
                let size = info.as_ref().map_or(0, |i| i.size);
                println!("{} {:>12}  {}", if e.is_dir { "d" } else { "-" }, size, e.name);
            }
            Ok(())
        }
        "search" => {
            let query = rest.join(" ");
            let (mut s, _) = totality_transfer::session::Session::open(dev, journal, false, std::env::temp_dir())?;
            let (uuid, xid) = s.identity();
            let idx = totality_index::Index::walk(
                &uuid,
                xid,
                ROOT_INO,
                |ino| {
                    Ok::<_, totality_core::Error>(
                        s.children(ino)?
                            .into_iter()
                            .map(|(i, e)| totality_index::Child { ino: i, is_dir: e.is_dir(), size: e.size, mtime: e.mtime, name: e.name })
                            .collect(),
                    )
                },
                |_| {},
            )?;
            eprintln!("indexed {} items", idx.count());
            for h in idx.search(&totality_index::Query::parse(&query), 200) {
                println!("{} {:>12}  {}", if h.is_dir { "d" } else { "-" }, h.size, h.path);
            }
            Ok(())
        }
        "get" => {
            let [src, dest] = &rest[..] else { usage() };
            let mut fs = Fs::open(dev, journal)?;
            let (_, _, ino, is_dir) = fs.resolve_any(src)?;
            if is_dir {
                return Err(totality_core::Error::apfs("folders are not supported by get yet"));
            }
            let mut out = BufWriter::new(File::create(PathBuf::from(dest))?);
            fs.read_file(ino, &mut out)?;
            Ok(())
        }
        "put" => {
            let (src, dest) = match &rest[..] {
                [s] => (s.as_str(), "/"),
                [s, d] => (s.as_str(), d.as_str()),
                _ => usage(),
            };
            let mut fs = Fs::open(dev, journal)?;
            if let Some(n) = now {
                fs.now = n;
            }
            fs.put_tree(std::path::Path::new(src), dest, &mut |_| {})?;
            fs.commit()?;
            println!("ok");
            Ok(())
        }
        "rm" => {
            let [target] = &rest[..] else { usage() };
            let mut fs = Fs::open(dev, journal)?;
            if let Some(n) = now {
                fs.now = n;
            }
            fs.delete_path(target)?;
            fs.commit()?;
            println!("ok");
            Ok(())
        }
        _ => usage(),
    }
}

fn py_bool(b: bool) -> &'static str {
    if b {
        "True"
    } else {
        "False"
    }
}

fn py_dict(m: &[(String, u64)]) -> String {
    let items: Vec<String> = m.iter().map(|(k, v)| format!("'{k}': {v}")).collect();
    format!("{{{}}}", items.join(", "))
}

fn inspect<D: BlockDevice>(dev: D) -> Result<()> {
    let mut fs = Fs::open(dev, "unused.undo")?;
    let dev_size = fs.tx.dev.len_blocks() * fs.tx.dev.block_size() as u64;
    let (mut problems, mut notes) = (Vec::<String>::new(), Vec::<String>::new());
    let cont_bs = fs.cont.bs;
    println!("container: block size {}, xid {}, size {:.1} GB", cont_bs, fs.cont.xid, dev_size as f64 / 1e9);
    let nx_features = rd::u64(&fs.cont.sb, 48)?;
    let nx_ro = rd::u64(&fs.cont.sb, 56)?;
    let nx_incompat = rd::u64(&fs.cont.sb, 64)?;
    println!(
        "  nx features {:#x} ro {:#x} incompat {:#x}; volumes: {}",
        nx_features,
        nx_ro,
        nx_incompat,
        fs.cont.fs_oids.len()
    );
    let free_by_chunks = fs.space.free_by_chunks()?;
    let mut with_bitmap = 0;
    for i in 0..fs.space.chunks.len() {
        if fs.space.chunk(i)?.bitmap != 0 {
            with_bitmap += 1;
        }
    }
    println!(
        "  space: {:.2} GB free, {} chunks ({} have bitmaps), cibs {}",
        fs.space.free_count as f64 * cont_bs as f64 / 1e9,
        fs.space.chunks.len(),
        with_bitmap,
        fs.space.cib_count
    );
    if free_by_chunks != fs.space.free_count {
        problems.push(format!("free count mismatch: chunks say {free_by_chunks}, spaceman says {}", fs.space.free_count));
    }
    for (bno, buf) in &fs.space.cibs {
        if !check_cksum(buf) {
            problems.push(format!("chunk-info block {bno} bad checksum"));
        }
    }
    if !check_cksum(&fs.space.sm) {
        problems.push("spaceman checksum bad".into());
    }

    for index in 0..fs.cont.fs_oids.len() {
        let vol = match Volume::open(&fs.cont, &mut fs.tx, index) {
            Ok(v) => v,
            Err(e) if e.is_unsupported() => {
                println!("volume {index}: NOT SUPPORTED by the native writer: {e}");
                notes.push(format!("volume {index}: {e}"));
                continue;
            }
            Err(e) => return Err(e),
        };
        fs.vol = vol;
        println!(
            "volume {index}: '{}'  case-insensitive={} hashed-names={}",
            fs.vol.name,
            py_bool(fs.vol.case_fold),
            py_bool(fs.vol.hashed)
        );
        println!(
            "  files {}, folders {}, next inode {}, allocated {:.2} GB",
            fs.vol.u64(off::FILES),
            fs.vol.u64(off::DIRS),
            fs.vol.u64(off::NEXT_OBJ),
            fs.vol.u64(off::FS_ALLOC) as f64 * cont_bs as f64 / 1e9
        );
        // take the trees out briefly so walk_tree can borrow the Fs mutably
        let trees = [
            ("fs", clone_tree(&fs.vol.fs)),
            ("extentref", clone_tree(&fs.vol.ext)),
            ("omap", clone_tree(&fs.vol.omap)),
        ];
        for (tname, t) in &trees {
            let (nodes, recs) = walk_tree(&mut fs.tx, t, tname, &mut problems)?;
            println!("  {tname} tree: {recs} records in {nodes} nodes, flags {:#x}", t.info.flags);
        }
        let root = fs.inode(ROOT_INO)?.ok_or_else(|| totality_core::Error::apfs("root inode missing"))?;
        println!(
            "  root folder: flags {:#x} (dir stats: {}), {} entries",
            root.flags,
            py_bool(root.stats_oid.is_some()),
            root.nlink
        );
        let mut kinds: Vec<(String, u64)> = Vec::new();
        let mut bump = |k: &str| match kinds.iter_mut().find(|(n, _)| n == k) {
            Some((_, c)) => *c += 1,
            None => kinds.push((k.to_string(), 1)),
        };
        let (mut stats_dirs, mut origins) = (0, 0);
        let entries = fs.listdir(ROOT_INO)?;
        for e in &entries {
            let Some(info) = fs.inode(e.ino)? else {
                problems.push(format!("entry '{}' -> missing inode {}", e.name, e.ino));
                continue;
            };
            if info.is_dir {
                bump("dir");
                if info.flags & INODE_MAINTAIN_DIR_STATS != 0 {
                    stats_dirs += 1;
                }
                if info.flags & 0x4 != 0 {
                    origins += 1;
                }
            } else {
                bump("file");
            }
        }
        println!(
            "  root entries: {} ({}); folders with dir-stats: {stats_dirs} (origins {origins}) -> {}",
            entries.len(),
            py_dict(&kinds),
            if stats_dirs > 0 { "native writer updates these" } else { "none at top level" }
        );
        let names: Vec<&str> = entries.iter().take(20).map(|e| e.name.as_str()).collect();
        println!("  top level: {}", names.join(", "));

        let mut types: BTreeMap<u64, u64> = BTreeMap::new();
        let none: Option<&SKey> = None;
        fs.vol.fs.scan_with(&mut fs.tx, none, none, &mut |k, _| {
            *types.entry(rd::u64(k, 0)? >> 60).or_default() += 1;
            Ok(true)
        })?;
        println!("  dir-stats records in volume: {}", types.get(&R_DIR_STATS).copied().unwrap_or(0));
        let label = |t: u64| match t {
            2 => "extent".to_string(),
            3 => "inode".into(),
            4 => "xattr".into(),
            5 => "sibling".into(),
            6 => "dstream_id".into(),
            8 => "file_extent".into(),
            9 => "drec".into(),
            10 => "dir_stats".into(),
            12 => "sibling_map".into(),
            other => other.to_string(),
        };
        let named: Vec<String> = types.iter().map(|(t, c)| format!("'{}': {c}", label(*t))).collect();
        println!("  record types: {{{}}}", named.join(", "));
        if types.contains_key(&5) || types.contains_key(&12) {
            notes.push("volume has hard links: deleting those files is refused, everything else works".into());
        }
    }

    println!();
    for n in &notes {
        println!("note: {n}");
    }
    if !problems.is_empty() {
        println!("PROBLEMS FOUND ({}):", problems.len());
        for p in problems.iter().take(40) {
            println!("  - {p}");
        }
    } else {
        println!("no structural problems found; native read/write layer understands this volume");
    }
    Ok(())
}

fn clone_tree(t: &BTree) -> BTree {
    let mut c = BTree::with_info(t.root, t.info.clone(), t.kind, t.resolve.clone());
    c.aligned = t.aligned;
    c
}
