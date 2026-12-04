//! Image-based tests, over every *.img in APFS_TEST_DIR (default D:\VM).
mod common;

use totality_core::device::FileDevice;
use totality_core::fs::Fs;
use totality_core::node::{build_node, parse_node};
use totality_core::{rd, Result};
use std::path::PathBuf;

fn images() -> Vec<PathBuf> {
    // the two named images make an empty or missing folder fail instead of passing with nothing checked
    if common::image("d_default.img").is_none() || common::image("d_z.img").is_none() {
        return vec![];
    }
    let mut v: Vec<PathBuf> = std::fs::read_dir(common::folder())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "img"))
        .filter(|p| std::fs::File::open(p).and_then(|mut f| { use std::io::{Read, Seek}; let mut b=[0u8;4]; f.seek(std::io::SeekFrom::Start(32))?; f.read_exact(&mut b)?; Ok(b == *b"NXSB") }).unwrap_or(false))
        .collect();
    v.sort();
    v
}

fn open(p: &PathBuf) -> Result<Fs<FileDevice>> {
    Fs::open(FileDevice::open(p, false)?, p.with_extension("img.undo"))
}

/// 8.2.1: every node of every tree parses, rebuilds, and re-parses to identical records.
#[test]
fn node_roundtrip_all_images() {
    let imgs = images();
    for p in &imgs {
        let mut fs = open(p).unwrap();
        let bs = fs.bs;
        let trees = [
            ("fs", fs.vol.fs.root, fs.vol.fs.info.clone(), fs.vol.fs.aligned, true),
            ("ext", fs.vol.ext.root, fs.vol.ext.info.clone(), fs.vol.ext.aligned, false),
            ("omap", fs.vol.omap.root, fs.vol.omap.info.clone(), fs.vol.omap.aligned, false),
            ("comap", fs.cont.omap.root, fs.cont.omap.info.clone(), fs.cont.omap.aligned, false),
        ];
        let mut nodes = 0;
        for (name, root, info, aligned, virt) in trees {
            let tree = match name {
                "fs" => &fs.vol.fs,
                "ext" => &fs.vol.ext,
                "omap" => &fs.vol.omap,
                _ => &fs.cont.omap,
            };
            let mut stack = vec![root];
            let mut todo = Vec::new();
            while let Some(bno) = stack.pop() {
                let raw = fs.tx.read(bno).unwrap();
                let node = parse_node(bno, &raw, &info).unwrap();
                if !node.leaf() {
                    for (_, v) in &node.recs {
                        let id = rd::u64(v, 0).unwrap();
                        stack.push(if virt { tree.resolve_child(&mut fs.tx, id).unwrap() } else { id });
                    }
                }
                todo.push(node);
            }
            for node in todo {
                let rebuilt = build_node(&node, &info, bs, aligned)
                    .unwrap_or_else(|| panic!("{}: {name} node {} no longer fits", p.display(), node.bno));
                let again = parse_node(node.bno, &rebuilt, &info).unwrap();
                assert_eq!(again.recs, node.recs, "{}: {name} node {}", p.display(), node.bno);
                assert!(totality_core::checksum::check_cksum(&rebuilt));
                nodes += 1;
            }
        }
        eprintln!("{}: {nodes} nodes round-trip", p.display());
    }
}

/// Every file on every image reads back to exactly `size` bytes.
#[test]
fn read_all_files_correct_length() {
    for p in images() {
        let mut fs = open(&p).unwrap();
        let mut stack = vec![totality_core::ROOT_INO];
        let mut files = 0;
        while let Some(dir) = stack.pop() {
            for e in fs.listdir(dir).unwrap() {
                if e.is_dir {
                    stack.push(e.ino);
                    continue;
                }
                let info = fs.inode(e.ino).unwrap().unwrap();
                let mut buf = Count(0);
                match fs.read_file(e.ino, &mut buf) {
                    Ok(()) => assert_eq!(buf.0, info.size, "{}: {}", p.display(), e.name),
                    Err(err) if err.is_unsupported() => {}
                    Err(err) => panic!("{}: {}: {err}", p.display(), e.name),
                }
                files += 1;
            }
        }
        eprintln!("{}: {files} files read", p.display());
    }
}

struct Count(u64);
impl std::io::Write for Count {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0 += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
