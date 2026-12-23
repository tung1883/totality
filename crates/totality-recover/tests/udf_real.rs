//! UDF volumes made by Windows' own image builder (`tools/lab/make-udf.ps1`, UDF 1.02, 1.50 and 2.01). Set `LAB_DIR` to the folder that holds
//! them; without it the tests do nothing, like the other lab tests. A deletion is simulated by patching the folder entry of a real volume.
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use totality_recover::source::{FileSource, MemSource};
use totality_recover::udf::Udf;
use totality_recover::{Data, Found, Rating};

fn lab() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LAB_DIR")?);
    dir.join("udf.manifest.txt").exists().then_some(dir)
}

/// (path with forward slashes, size, sha256) of every file the images hold.
fn manifest(dir: &std::path::Path) -> Vec<(String, u64, String)> {
    std::fs::read_to_string(dir.join("udf.manifest.txt"))
        .unwrap()
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut p = l.trim_end().rsplitn(3, ' ');
            let (hash, size, path) = (p.next().unwrap().to_string(), p.next().unwrap().parse().unwrap(), p.next().unwrap().replace('\\', "/"));
            (path, size, hash)
        })
        .collect()
}

fn recovered(v: &mut Udf<MemSource>, f: &Found) -> Vec<u8> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let p = std::env::temp_dir().join(format!("totality-udf-real-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    v.recover(f, &p).unwrap();
    let b = std::fs::read(&p).unwrap();
    let _ = std::fs::remove_file(&p);
    b
}

fn sha(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}

#[test]
fn every_file_of_every_revision_comes_back_identical() {
    let Some(dir) = lab() else { return };
    let want = manifest(&dir);
    assert!(want.len() >= 6);
    for rev in ["102", "150", "201"] {
        let img = std::fs::read(dir.join(format!("udf-{rev}.iso"))).unwrap();
        let mut v = Udf::open(MemSource(img)).unwrap();
        let scan = v.scan().unwrap();
        for (path, size, hash) in &want {
            let f = scan.items.iter().find(|f| &f.path == path).unwrap_or_else(|| panic!("UDF {rev}: {path} not listed among {:?}", scan.items.iter().map(|f| &f.path).collect::<Vec<_>>())).clone();
            assert!(!f.deleted, "UDF {rev}: {path}");
            assert_eq!((f.size, f.rating), (*size, Rating::Intact), "UDF {rev}: {path}");
            assert_eq!(&sha(&recovered(&mut v, &f)), hash, "UDF {rev}: {path}");
        }
        // folders too, and nothing that is not in the manifest but the folders
        assert!(scan.items.iter().filter(|f| !f.is_dir).count() == want.len(), "UDF {rev}");
    }
}

#[test]
fn windows_stores_even_a_small_file_in_an_extent() {
    // the builder never stores a file inside its entry, so inline data (UDF's allocation type 3) is covered by the built volumes only
    let Some(dir) = lab() else { return };
    let img = std::fs::read(dir.join("udf-201.iso")).unwrap();
    let scan = Udf::open(MemSource(img)).unwrap().scan().unwrap();
    for p in ["small.bin", "docs/deep/big.bin"] {
        assert!(matches!(scan.items.iter().find(|f| f.path == p).unwrap().data, Data::Runs(_)), "{p}");
    }
}

#[test]
fn the_volume_opens_from_a_file_through_the_common_door() {
    let Some(dir) = lab() else { return };
    let path = dir.join("udf-150.iso");
    let mut v = totality_recover::volume::open_path(path.to_str().unwrap(), None).unwrap();
    assert_eq!(v.kind(), "UDF");
    let scan = v.scan(false, &mut |_, _| true).unwrap();
    assert!(scan.items.iter().any(|f| f.path == "docs/deep/big.bin"));
    let _ = FileSource::open(&path).unwrap();
}

/// Sets the deleted flag in the folder entry of `name` (and with `zero_pointer` clears its pointer): what a program that deletes in place does.
fn patch_entry(img: &mut [u8], name: &str, zero_pointer: bool) {
    let mut pattern8 = vec![8u8];
    pattern8.extend_from_slice(name.as_bytes());
    let mut pattern16 = vec![16u8];
    pattern16.extend(name.encode_utf16().flat_map(|u| u.to_be_bytes()));
    for pattern in [pattern8, pattern16] {
        let Some(at) = img.windows(pattern.len()).position(|w| w == &pattern[..]) else { continue };
        let fid = at - 38; // no implementation use in these entries
        if u16::from_le_bytes([img[fid], img[fid + 1]]) == 257 && img[fid + 19] as usize == pattern.len() {
            img[fid + 18] |= 4;
            if zero_pointer {
                img[fid + 20..fid + 28].fill(0);
            }
            return;
        }
    }
    panic!("no folder entry named {name}");
}

#[test]
fn a_deleted_entry_of_a_real_volume_gives_the_file_back() {
    let Some(dir) = lab() else { return };
    let want = manifest(&dir);
    let (_, _, hash) = want.iter().find(|w| w.0 == "readme.txt").unwrap();
    let mut img = std::fs::read(dir.join("udf-201.iso")).unwrap();
    patch_entry(&mut img, "readme.txt", false);
    let mut v = Udf::open(MemSource(img.clone())).unwrap();
    let scan = v.scan().unwrap();
    let f = scan.items.iter().find(|f| f.path == "readme.txt").unwrap().clone();
    assert!(f.deleted);
    assert_eq!(&sha(&recovered(&mut v, &f)), hash);
    // with the pointer gone, only the name is left
    let mut img = std::fs::read(dir.join("udf-201.iso")).unwrap();
    patch_entry(&mut img, "readme.txt", true);
    let scan = Udf::open(MemSource(img)).unwrap().scan().unwrap();
    let f = scan.items.iter().find(|f| f.path == "readme.txt").unwrap();
    assert!(f.deleted && matches!(f.data, Data::Unsupported(_)));
}

#[test]
fn a_deleted_folder_entry_of_a_real_volume_gives_the_files_inside_as_deleted() {
    let Some(dir) = lab() else { return };
    let want = manifest(&dir);
    let mut img = std::fs::read(dir.join("udf-102.iso")).unwrap();
    patch_entry(&mut img, "docs", false);
    let mut v = Udf::open(MemSource(img)).unwrap();
    let scan = v.scan().unwrap();
    for (path, _, hash) in want.iter().filter(|w| w.0.starts_with("docs/")) {
        let f = scan.items.iter().find(|f| &f.path == path).unwrap_or_else(|| panic!("{path}")).clone();
        assert!(f.deleted, "{path}");
        assert_eq!(&sha(&recovered(&mut v, &f)), hash, "{path}");
    }
}

#[test]
fn real_volumes_survive_damage() {
    let Some(dir) = lab() else { return };
    let img = std::fs::read(dir.join("udf-150.iso")).unwrap();
    // the structures: anchor, descriptors, file set, root and the first folders (sectors 288 to 302)
    for sector in [256usize, 32, 33, 34, 35, 288, 289, 290, 291, 292, 293, 294, 295] {
        for i in (0..2048).step_by(37) {
            let mut b = img.clone();
            b[sector * 2048 + i] ^= 0xFF;
            if let Ok(mut v) = Udf::open(MemSource(b)) {
                let _ = v.scan_deep(&mut |_, _| true);
            }
        }
    }
}
