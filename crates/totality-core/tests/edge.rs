//! Plan §8.2.7 edge cases and §8.2.8 fuzz. Self-consistency only: structure check + content read-back
//! after every batch (apfsck from the dev VM is the independent oracle and is run separately).
use totality_core::common::{hex, HashSink};
use totality_core::device::FileDevice;
use totality_core::fs::Fs;
use totality_core::ROOT_INO;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn dir() -> String {
    std::env::var("APFS_TEST_DIR").unwrap_or_else(|_| r"D:\VM".into())
}

struct W {
    tmp: PathBuf,
    img: PathBuf,
}

impl W {
    fn new(tag: &str, base: &str) -> Option<W> {
        let b = Path::new(&dir()).join(base);
        if !b.exists() {
            return None;
        }
        let tmp = std::env::temp_dir().join(format!("apfs-edge-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let img = tmp.join("t.img");
        std::fs::copy(b, &img).unwrap();
        Some(W { tmp, img })
    }
    fn fs(&self) -> Fs<FileDevice> {
        Fs::open(FileDevice::open(&self.img, true).unwrap(), self.tmp.join("t.undo")).unwrap()
    }
    fn src(&self, name: &str, data: &[u8]) -> PathBuf {
        let p = self.tmp.join("src").join(name.replace('/', "_"));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, data).unwrap();
        p
    }
}

impl Drop for W {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.tmp).ok();
    }
}

fn hash_of(fs: &mut Fs<FileDevice>, ino: u64) -> String {
    let mut h = HashSink::new();
    fs.read_file(ino, &mut h).unwrap();
    hex(&h.finish())
}

fn sha(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex(&Sha256::digest(data))
}

#[test]
fn names_sizes_and_case() {
    for base in ["d_default.img", "d_z.img"] {
        let Some(w) = W::new("names", base) else { return };
        let mut fs = w.fs();
        let case_insensitive = fs.vol.case_fold;
        // 255-byte names are fine, 256 is refused
        let long = "n".repeat(255);
        let f = w.src("long", b"x");
        fs.create_file(ROOT_INO, &long, &f, None).unwrap();
        assert!(fs.create_file(ROOT_INO, &"n".repeat(256), &f, None).is_err());
        // empty file, exactly one block, one block + 1
        for (name, len) in [("empty", 0usize), ("one", 4096), ("one_plus", 4097), ("twelve", 4096 * 12)] {
            let data: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
            let ino = fs.create_file(ROOT_INO, name, &w.src(name, &data), None).unwrap();
            assert_eq!(fs.inode(ino).unwrap().unwrap().size as usize, len);
            assert_eq!(hash_of(&mut fs, ino), sha(&data), "{base}: {name}");
        }
        // Unicode: NFC and NFD spellings of the same name
        let (nfc, nfd) = ("caf\u{e9}.txt", "cafe\u{301}.txt");
        let ino = fs.create_file(ROOT_INO, nfc, &w.src("u", b"unicode"), None).unwrap();
        let hit = fs.lookup(ROOT_INO, nfd).unwrap();
        if fs.vol.hashed {
            assert_eq!(hit.map(|h| h.0), Some(ino), "{base}: normalization-insensitive volume must find the NFD spelling");
        } else {
            assert!(hit.is_none(), "{base}: unhashed volume is normalization-sensitive");
        }
        // case-insensitive duplicates
        fs.create_file(ROOT_INO, "ReadMe.TXT", &f, None).unwrap();
        let up = fs.lookup(ROOT_INO, "README.txt").unwrap();
        assert_eq!(up.is_some(), case_insensitive, "{base}: case lookup");
        if case_insensitive {
            assert!(fs.create_file(ROOT_INO, "README.txt", &f, None).is_err());
        } else {
            fs.create_file(ROOT_INO, "README.txt", &f, None).unwrap();
        }
        // CJK + emoji
        fs.create_file(ROOT_INO, "漫画 \u{1F4DA}.txt", &w.src("cjk", b"cjk"), None).unwrap();
        fs.commit().unwrap();
        let mut fs = w.fs();
        assert!(fs.check().unwrap().is_empty(), "{base}: {:?}", fs.check());
        assert!(fs.lookup(ROOT_INO, "漫画 \u{1F4DA}.txt").unwrap().is_some());
        assert!(fs.lookup(ROOT_INO, &long).unwrap().is_some());
    }
}

#[test]
fn large_directory_10k_files() {
    let Some(w) = W::new("big", "d_default.img") else { return };
    let mut fs = w.fs();
    let f = w.src("tiny", b"t");
    let dir = fs.mkdir(ROOT_INO, "many", None).unwrap();
    for i in 0..10_500 {
        fs.create_file(dir, &format!("f{i:06}.txt"), &f, None).unwrap();
    }
    fs.commit().unwrap();
    let mut fs = w.fs();
    assert!(fs.check().unwrap().is_empty());
    let ls = fs.listdir(dir).unwrap();
    assert_eq!(ls.len(), 10_500);
    assert!(fs.lookup(dir, "f005000.txt").unwrap().is_some());
    assert!(fs.lookup(dir, "f010499.txt").unwrap().is_some());
    // delete everything in it again; the tree must shrink back cleanly
    fs.delete_path("/many").unwrap();
    fs.commit().unwrap();
    let mut fs = w.fs();
    assert!(fs.check().unwrap().is_empty());
}

/// Tiny deterministic PRNG so failures reproduce.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn fuzz_random_operations() {
    for (base, seed) in [("d_default.img", 0x9E3779B97F4A7C15u64), ("d_z.img", 0xD1B54A32D192ED03)] {
        let Some(w) = W::new("fuzz", base) else { return };
        let mut rng = Rng(seed);
        let mut fs = w.fs();
        // model: path -> content hash (files) ; dirs tracked separately
        let mut files: BTreeMap<String, String> = BTreeMap::new();
        let mut dirs: Vec<String> = vec![String::new()];
        let names = ["alpha", "Beta", "gamma.txt", "δelta", "e\u{301}psilon.bin", "ZETA", "eta eta", "θ.dat"];
        for batch in 0..12 {
            for _ in 0..25 {
                let d = dirs[rng.below(dirs.len())].clone();
                let name = format!("{}{}", names[rng.below(names.len())], rng.below(40));
                let path = if d.is_empty() { name.clone() } else { format!("{d}/{name}") };
                match rng.below(10) {
                    0..=5 => {
                        // create or overwrite a file
                        let len = [0usize, 1, 100, 4095, 4096, 4097, 70_000, 300_000][rng.below(8)];
                        let data: Vec<u8> = (0..len).map(|i| (i as u64 ^ rng.next()) as u8).collect();
                        let src = w.src("fz", &data);
                        let parent = fs.resolve(&d).unwrap();
                        if let Some((ino, is_dir)) = fs.lookup(parent, &name).unwrap() {
                            if is_dir {
                                continue;
                            }
                            fs.delete_file(parent, &name, ino).unwrap();
                        }
                        fs.create_file(parent, &name, &src, None).unwrap();
                        let key = files.keys().find(|k| k.to_lowercase() == path.to_lowercase() && fs.vol.case_fold).cloned().unwrap_or(path.clone());
                        files.insert(key, sha(&data));
                    }
                    6..=7 => {
                        let parent = fs.resolve(&d).unwrap();
                        if fs.lookup(parent, &name).unwrap().is_none() {
                            fs.mkdir(parent, &name, None).unwrap();
                            dirs.push(path);
                        }
                    }
                    _ => {
                        // delete a random existing file or folder
                        let victims: Vec<String> = files.keys().cloned().collect();
                        if victims.is_empty() {
                            continue;
                        }
                        let v = victims[rng.below(victims.len())].clone();
                        fs.delete_path(&format!("/{v}")).unwrap();
                        files.remove(&v);
                    }
                }
            }
            fs.commit().unwrap();
            fs = w.fs(); // reopen from disk
            let problems = fs.check().unwrap();
            assert!(problems.is_empty(), "{base} batch {batch}: {problems:?}");
            for (path, want) in &files {
                let (_, _, ino, is_dir) = fs.resolve_any(path).unwrap_or_else(|e| panic!("{base} batch {batch}: {path}: {e}"));
                assert!(!is_dir);
                assert_eq!(&hash_of(&mut fs, ino), want, "{base} batch {batch}: {path}");
            }
        }
        eprintln!("{base}: fuzz ok, {} files tracked", files.len());
    }
}
