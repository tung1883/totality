//! The signature search with user-defined types: alternatives, extra and excluded bytes, size bounds.
use totality_recover::carve::{carve_with, parse_types, CarveMap, FileType};
use totality_recover::source::MemSource;

const C: usize = 512;

fn disk(clusters: usize) -> Vec<u8> {
    vec![0u8; C * clusters]
}

fn map(n: u64) -> CarveMap {
    CarveMap { start: 0, cluster: C as u64, count: n, used: vec![0u8; (n as usize).div_ceil(8)] }
}

fn run(d: Vec<u8>, types: &str) -> Vec<(String, u64)> {
    let n = (d.len() / C) as u64;
    let types = parse_types(types).unwrap();
    carve_with(&mut MemSource(d), &map(n), &types, &mut |_, _| true).unwrap().into_iter().map(|f| (f.path, f.size)).collect()
}

fn put(d: &mut [u8], cluster: usize, bytes: &[u8]) {
    d[cluster * C..cluster * C + bytes.len()].copy_from_slice(bytes);
}

#[test]
fn an_alternative_start_is_found() {
    let mut d = disk(32);
    put(&mut d, 2, b"AAAA");
    put(&mut d, 9, b"BBBB");
    let found = run(d, "ext=x magic=41414141 or=0:42424242 size=1K");
    assert_eq!(found.len(), 2);
}

#[test]
fn an_extra_required_signature_is_enforced() {
    let mut d = disk(32);
    put(&mut d, 2, b"HEADxxxxVER1");
    put(&mut d, 9, b"HEADxxxxVER2");
    let found = run(d, "ext=x magic=48454144 and=8:56455231 size=1K");
    assert_eq!(found.len(), 1);
    assert!(found[0].0.contains("000001"));
}

#[test]
fn an_excluded_signature_rules_out_look_alikes() {
    let mut d = disk(32);
    put(&mut d, 2, b"HEADgood");
    put(&mut d, 9, b"HEADfake");
    let found = run(d, "ext=x magic=48454144 not=4:66616B65 size=1K");
    assert_eq!(found.len(), 1);
    let mut d = disk(32);
    put(&mut d, 2, b"HEADfake");
    assert!(run(d, "ext=x magic=48454144 not=4:66616B65 size=1K").is_empty());
}

#[test]
fn a_hit_shorter_than_the_minimum_is_dropped() {
    let mut d = disk(32);
    put(&mut d, 2, b"HEAD0123456789012345678TAIL");
    // the file is 28 bytes long (to its footer), so min=100 drops it
    assert!(run(d.clone(), "ext=x magic=48454144 footer=5441494C min=100").is_empty());
    assert_eq!(run(d, "ext=x magic=48454144 footer=5441494C min=10").len(), 1);
}

#[test]
fn an_offset_beyond_the_first_4096_bytes_is_refused_when_parsing() {
    // a signature may reach 4096 bytes into a file, no further
    assert!(parse_types("ext=x magic=00 and=600:00 size=1K").is_ok());
    assert!(parse_types("ext=x magic=00 and=4096:00 size=1K").is_err());
    assert!(parse_types("ext=x magic=00 not=4095:0000 size=1K").is_err());
    assert!(parse_types("ext=x magic=0000 at=4095 size=1K").is_err());
    assert!(parse_types("ext=x magic=00 at=4095 size=1K").is_ok());
    assert!(parse_types("ext=x magic=00 and=4 size=1K").is_err());
    assert!(parse_types("ext=x magic=00 and=a:00 size=1K").is_err());
    assert!(parse_types("ext=x magic=00 min=10 max=5 size=1K").is_err());
}

#[test]
fn several_conditions_combine() {
    let mut d = disk(32);
    put(&mut d, 3, b"RIFFxxxxWAVE");
    put(&mut d, 6, b"RIFFxxxxAVI ");
    put(&mut d, 9, b"RIFFxxxxWAVEnope");
    let found = run(d, "ext=wav magic=52494646 and=8:57415645 not=12:6E6F7065 size=1K");
    assert_eq!(found.len(), 1);
    assert!(found[0].0.contains("wav"));
}

#[test]
fn the_matcher_alone() {
    let mut t = FileType::new("x", b"AB");
    t.and.push(totality_recover::carve::Pattern::exact(4, b"CD"));
    t.not.push(totality_recover::carve::Pattern::exact(6, b"!"));
    assert!(t.matches(b"AB..CD."));
    assert!(!t.matches(b"AB..CD!"));
    assert!(!t.matches(b"AB..XX."));
    assert!(!t.matches(b"A"));
}

// ---- built-in types whose length is in the file ----

use totality_recover::carve::carve;

fn built_in(d: Vec<u8>) -> Vec<(String, u64)> {
    let n = (d.len() / C) as u64;
    carve(&mut MemSource(d), &map(n), &mut |_, _| true).unwrap().into_iter().map(|f| (f.path, f.size)).collect()
}

fn filler(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) | 1).collect()
}

fn bmp(size: usize) -> Vec<u8> {
    let mut b = vec![0u8; size];
    b[..2].copy_from_slice(b"BM");
    b[2..6].copy_from_slice(&(size as u32).to_le_bytes());
    b[10..14].copy_from_slice(&54u32.to_le_bytes());
    b[14..18].copy_from_slice(&40u32.to_le_bytes());
    b[54..].copy_from_slice(&filler(size - 54, 3));
    b
}

fn riff(kind: &[u8; 4], payload: usize) -> Vec<u8> {
    let mut b = b"RIFF".to_vec();
    b.extend_from_slice(&((4 + payload) as u32).to_le_bytes());
    b.extend_from_slice(kind);
    b.extend(filler(payload, 5));
    b
}

fn mp4(brand: &[u8; 4], moov: usize, mdat: usize) -> Vec<u8> {
    let mut b = Vec::new();
    let mut put = |ty: &[u8; 4], body: Vec<u8>| {
        b.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
        b.extend_from_slice(ty);
        b.extend(body);
    };
    let mut ft = brand.to_vec();
    ft.extend_from_slice(&[0, 0, 2, 0]);
    ft.extend_from_slice(brand);
    put(b"ftyp", ft);
    put(b"moov", filler(moov, 7));
    put(b"mdat", filler(mdat, 9));
    b
}

fn sqlite(page: u16, pages: u32) -> Vec<u8> {
    let mut b = vec![0u8; page as usize * pages as usize];
    b[..16].copy_from_slice(b"SQLite format 3\0");
    b[16..18].copy_from_slice(&page.to_be_bytes());
    b[24..28].copy_from_slice(&7u32.to_be_bytes());
    b[28..32].copy_from_slice(&pages.to_be_bytes());
    b[92..96].copy_from_slice(&7u32.to_be_bytes());
    for (i, x) in b.iter_mut().enumerate().skip(100) {
        *x = (i % 251) as u8 | 1;
    }
    b
}

fn ogg(pages: usize) -> Vec<u8> {
    let mut b = Vec::new();
    for p in 0..pages {
        b.extend_from_slice(b"OggS");
        b.push(0);
        b.push(if p + 1 == pages { 4 } else { 0 });
        b.extend_from_slice(&[0u8; 20]);
        b.push(2);
        b.extend_from_slice(&[100, 50]);
        b.extend(filler(150, p as u8));
    }
    b
}

fn pe(sections: &[(usize, usize)]) -> Vec<u8> {
    let mut b = vec![0u8; 0x200];
    b[..2].copy_from_slice(b"MZ");
    b[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    b[0x80..0x84].copy_from_slice(b"PE\0\0");
    b[0x86..0x88].copy_from_slice(&(sections.len() as u16).to_le_bytes());
    b[0x94..0x96].copy_from_slice(&240u16.to_le_bytes());
    let mut end = 0x400usize;
    for (i, &(_, raw)) in sections.iter().enumerate() {
        let s = 0x80 + 24 + 240 + i * 40;
        b[s + 16..s + 20].copy_from_slice(&(raw as u32).to_le_bytes());
        b[s + 20..s + 24].copy_from_slice(&(end as u32).to_le_bytes());
        end += raw;
    }
    b.resize(0x400, 0);
    b.extend(filler(end - 0x400, 11));
    b
}

fn on_disk(files: &[(usize, Vec<u8>)]) -> Vec<u8> {
    let mut d = disk(400);
    for (c, f) in files {
        put(&mut d, *c, f);
    }
    d
}

#[test]
fn new_built_in_types_are_found_with_their_exact_length() {
    let files = vec![(2usize, bmp(3000)), (20, riff(b"WAVE", 5000)), (40, riff(b"AVI ", 7000)), (60, riff(b"WEBP", 1002)), (80, mp4(b"isom", 3000, 9000)), (120, mp4(b"qt  ", 200, 700)), (140, mp4(b"heic", 100, 100)), (150, sqlite(1024, 5)), (170, ogg(4)), (180, pe(&[(0, 1500), (0, 2500)]))];
    let want: Vec<(String, u64)> = files.iter().map(|(_, f)| (String::new(), f.len() as u64)).collect();
    let found = built_in(on_disk(&files));
    assert_eq!(found.len(), files.len(), "{found:?}");
    for ((_, size), (path, got)) in want.iter().zip(&found) {
        assert_eq!(size, got, "{path}");
    }
    let exts: Vec<&str> = found.iter().map(|f| f.0.rsplit('.').next().unwrap()).collect();
    assert_eq!(exts, ["bmp", "wav", "avi", "webp", "mp4", "mov", "heic", "sqlite", "ogg", "exe"]);
}

#[test]
fn a_riff_length_is_taken_as_the_header_says() {
    let f = riff(b"WAVE", 1002);
    let found = built_in(on_disk(&[(2, f.clone())]));
    assert_eq!(found[0].1, f.len() as u64);
}

#[test]
fn look_alikes_are_not_files() {
    // two-letter starts and random data that happen to begin like a file
    let mut junk = Vec::new();
    for (i, magic) in [&b"BM"[..], b"MZ", b"RIFF", b"OggS"].iter().enumerate() {
        let mut j = filler(4000, i as u8);
        j[..magic.len()].copy_from_slice(magic);
        junk.push((2 + i * 10, j));
    }
    let mut ft = filler(4000, 1);
    ft[4..8].copy_from_slice(b"ftyp");
    junk.push((60, ft));
    let mut sq = filler(4000, 2);
    sq[..16].copy_from_slice(b"SQLite format 3\0");
    junk.push((80, sq));
    assert!(built_in(on_disk(&junk)).is_empty());
}

#[test]
fn a_bad_check_makes_a_type_refuse() {
    let mut b = bmp(3000);
    b[6] = 1; // the reserved words must be zero
    assert!(built_in(on_disk(&[(2, b)])).is_empty());
    let mut s = sqlite(1024, 5);
    s[92..96].copy_from_slice(&9u32.to_be_bytes()); // the counter does not agree: the page count cannot be trusted
    assert!(built_in(on_disk(&[(2, s)])).is_empty());
    let mut w = riff(b"WAVE", 100);
    w[4..8].copy_from_slice(&1_000_000u32.to_le_bytes()); // longer than anything that follows
    assert!(built_in(on_disk(&[(2, w)])).is_empty());
}

#[test]
fn an_ogg_stream_without_its_last_page_is_not_whole() {
    let o = ogg(4);
    // the whole last page is missing: what follows the last page that is there is not an Ogg page
    assert!(built_in(on_disk(&[(2, o[..o.len() - (27 + 2 + 150)].to_vec())])).is_empty());
    assert_eq!(built_in(on_disk(&[(2, o.clone())]))[0].1, o.len() as u64);
}

#[test]
fn a_file_longer_than_the_free_space_is_not_reported() {
    // a header that promises more than the free clusters that follow it can hold
    let mut b = bmp(3000);
    b[2..6].copy_from_slice(&(10_000_000u32).to_le_bytes());
    assert!(built_in(on_disk(&[(2, b)])).is_empty());
}

#[test]
fn a_two_letter_start_never_reads_far_ahead() {
    // "MZ" at the start of ten thousand clusters must stay cheap: the header decides before any of the file is read
    struct Counting(MemSource, std::cell::Cell<u64>);
    impl totality_recover::source::Source for Counting {
        fn len(&self) -> u64 {
            self.0.len()
        }
        fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
            self.1.set(self.1.get() + buf.len() as u64);
            self.0.read_at(off, buf)
        }
    }
    use totality_recover::source::Source;
    let mut d = disk(10_000);
    for c in (0..10_000).step_by(2) {
        d[c * C..c * C + 2].copy_from_slice(b"MZ");
        d[c * C + 2] = 1;
    }
    let total = d.len() as u64;
    let mut src = Counting(MemSource(d), std::cell::Cell::new(0));
    let n = 10_000u64;
    let found = carve(&mut src, &map(n), &mut |_, _| true).unwrap();
    assert!(found.is_empty());
    assert!(src.1.get() < total * 3, "read {} bytes for a {total} byte disk", src.1.get());
    let _ = src.len();
}

#[test]
fn the_ranges_in_use_are_left_alone() {
    let d = on_disk(&[(2, bmp(3000))]);
    let mut m = map(400);
    m.used[0] = 0b100; // cluster 2 is in use
    let found = carve(&mut MemSource(d), &m, &mut |_, _| true).unwrap();
    assert!(found.is_empty());
}

// ---- looking inside what was recovered ----

use totality_recover::verify::{verify_bytes, Verdict};

#[test]
fn whole_files_of_the_new_types_verify() {
    for (name, f) in [("a.bmp", bmp(3000)), ("a.wav", riff(b"WAVE", 5000)), ("a.mp4", mp4(b"isom", 3000, 9000)), ("a.db", sqlite(1024, 5)), ("a.ogg", ogg(3)), ("a.exe", pe(&[(0, 1500)]))] {
        assert_eq!(verify_bytes(&f, name), Verdict::Good, "{name}");
    }
}

#[test]
fn cut_or_extended_files_of_the_new_types_are_damaged() {
    for (name, f) in [("a.bmp", bmp(3000)), ("a.wav", riff(b"WAVE", 5000)), ("a.mp4", mp4(b"isom", 3000, 9000)), ("a.db", sqlite(1024, 5)), ("a.ogg", ogg(3))] {
        let cut = &f[..f.len() - 100];
        assert!(matches!(verify_bytes(cut, name), Verdict::Damaged(_)), "{name} cut");
        let mut longer = f.clone();
        longer.extend_from_slice(&[7u8; 100]);
        assert!(matches!(verify_bytes(&longer, name), Verdict::Damaged(_)), "{name} extended");
    }
}

#[test]
fn a_program_with_data_after_its_sections_is_not_called_damaged() {
    let mut f = pe(&[(0, 1500)]);
    f.extend_from_slice(&[9u8; 4000]); // an installer's payload
    assert_eq!(verify_bytes(&f, "setup.exe"), Verdict::Unchecked);
    assert!(matches!(verify_bytes(&f[..f.len() - 5000], "setup.exe"), Verdict::Damaged(_)));
}

#[test]
fn a_name_alone_does_not_make_a_file_checked() {
    assert_eq!(verify_bytes(b"not a bitmap at all", "x.bmp"), Verdict::Unchecked);
    assert_eq!(verify_bytes(b"MZ but short", "x.txt"), Verdict::Good, "text is text");
}

// ---- a file longer than the first read window ----

#[test]
fn a_file_larger_than_the_first_window_is_found_with_its_exact_size() {
    // the window starts at 1 MiB and grows fourfold: a 3 MiB file needs the second step, a 5 MiB one the third
    for size in [3usize << 20, 5 << 20] {
        let f = totality_recover::testkit::png(size, 9);
        let mut d = disk(2048 * 2); // 4 MiB of 512-byte clusters is too small: use more below
        d.resize(16 << 20, 0);
        d[C * 4..C * 4 + f.len()].copy_from_slice(&f);
        let found = built_in(d);
        assert_eq!(found.len(), 1, "{size}: {found:?}");
        assert_eq!(found[0].1, size as u64);
    }
}

#[test]
fn a_signature_that_never_ends_costs_one_pass_over_the_free_space() {
    use totality_recover::source::Source;
    struct Counting(MemSource, std::rc::Rc<std::cell::Cell<u64>>);
    impl Source for Counting {
        fn len(&self) -> u64 {
            self.0.len()
        }
        fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
            self.1.set(self.1.get() + buf.len() as u64);
            self.0.read_at(off, buf)
        }
    }
    // a PNG start followed by noise that never forms a valid file
    let mut d = vec![0u8; 8 << 20];
    d[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    for (i, b) in d[8..].iter_mut().enumerate() {
        *b = (i as u32).wrapping_mul(2654435761) as u8 | 1;
    }
    let n = (d.len() / C) as u64;
    let read = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut src = Counting(MemSource(d), read.clone());
    assert!(carve(&mut src, &map(n), &mut |_, _| true).unwrap().is_empty());
    // windows of 1, 4 and 16 MiB, then the whole 8 MiB: bounded by about twice the free space plus the scan itself
    assert!(read.get() <= 4 * (8 << 20), "read {} bytes", read.get());
}

// ---- wildcards, masks, offsets, until=next, signatures from samples ----

use totality_recover::carve::{signature_from_samples, test_type, Pattern};

/// Like `run`, but with a cluster map where clusters from `used_from` on are in use.
fn run_limited(d: Vec<u8>, types: &str, used_from: usize) -> Vec<(String, u64)> {
    let n = (d.len() / C) as u64;
    let mut m = map(n);
    for c in used_from..n as usize {
        m.used[c / 8] |= 1 << (c % 8);
    }
    let types = parse_types(types).unwrap();
    carve_with(&mut MemSource(d), &m, &types, &mut |_, _| true).unwrap().into_iter().map(|f| (f.path, f.size)).collect()
}

#[test]
fn a_wildcard_matches_any_byte() {
    let mut d = disk(40);
    put(&mut d, 2, b"ABC");
    put(&mut d, 5, b"AXC");
    put(&mut d, 8, b"ABD");
    assert_eq!(run(d, "ext=w magic=41??43 size=1K").len(), 2);
}

#[test]
fn a_mask_fixes_only_the_bits_it_names() {
    let mut d = disk(40);
    put(&mut d, 2, b"BTYP"); // 0x42
    put(&mut d, 5, b"CTYP"); // 0x43: differs in the bit the mask leaves free
    put(&mut d, 8, b"ATYP"); // 0x41
    put(&mut d, 11, b"@TYP"); // 0x40
    let found = run(d, "ext=m magic=42&FE545950 size=1K");
    assert_eq!(found.len(), 2, "{found:?}");
}

#[test]
fn an_offset_range_matches_at_both_ends_and_not_outside() {
    let mut d = disk(60);
    for (cluster, at) in [(2usize, 10usize), (6, 20), (10, 9), (14, 21), (18, 15)] {
        put(&mut d, cluster, &vec![1u8; at]);
        d[cluster * C + at..cluster * C + at + 5].copy_from_slice(b"MAGIC");
    }
    let found = run(d, "ext=o magic=4D41474943 at=10..20 size=1K");
    assert_eq!(found.len(), 3, "offsets 10, 15 and 20 are in the range, 9 and 21 are not: {found:?}");
}

#[test]
fn a_signature_deep_in_the_first_4096_bytes_is_found() {
    // the cluster is 512 bytes: the signature lies in the 5th cluster of the file's start
    let mut d = disk(60);
    d[2 * C + 3000..2 * C + 3004].copy_from_slice(b"DEEP");
    d[2 * C..2 * C + 4].copy_from_slice(b"HEAD");
    assert_eq!(run(d.clone(), "ext=d magic=48454144 and=3000:44454550 size=2K").len(), 1);
    assert!(run(d, "ext=d magic=48454144 and=3001:44454550 size=2K").is_empty());
}

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

#[test]
fn until_next_stops_at_the_next_reliable_signature() {
    let mut d = disk(80);
    put(&mut d, 2, b"XYZ1 file body");
    put(&mut d, 12, PNG_MAGIC); // a built-in signature with eight different bytes
    put(&mut d, 12, &totality_recover::testkit::png(3000, 1));
    let found = run(d, "ext=x magic=58595A31 until=next max=1M");
    let x = found.iter().find(|f| f.0.contains("/x/")).expect("the x file");
    assert_eq!(x.1, 10 * C as u64, "from cluster 2 to cluster 12");
    assert!(found.iter().any(|f| f.0.contains("/png/")), "the PNG itself is found too");
}

#[test]
fn until_next_runs_to_the_end_of_the_free_space_when_nothing_follows() {
    let mut d = disk(80);
    put(&mut d, 2, b"XYZ1 file body");
    let found = run_limited(d, "ext=x magic=58595A31 until=next max=1M", 30);
    assert_eq!(found[0].1, 28 * C as u64, "clusters 2 to 29: the file stops where the free space does");
}

#[test]
fn until_next_never_goes_beyond_max() {
    let mut d = disk(200);
    put(&mut d, 2, b"XYZ1 file body");
    let found = run(d, "ext=x magic=58595A31 until=next max=4K");
    assert_eq!(found[0].1, 4096);
}

#[test]
fn until_next_ignores_a_signature_that_is_not_reliable() {
    let mut d = disk(80);
    put(&mut d, 2, b"XYZ1 file body");
    put(&mut d, 8, b"UU"); // a two-byte signature of another type: too likely to turn up by chance
    let found = run_limited(d, "ext=x magic=58595A31 until=next max=1M\next=u magic=5555 size=1K", 40);
    let x = found.iter().find(|f| f.0.contains("/x/")).unwrap();
    assert_eq!(x.1, 38 * C as u64, "the unreliable signature at cluster 8 does not end it");
    assert_eq!(found.len(), 1, "and what lies inside a file is part of it, not another file: {found:?}");
}

#[test]
fn a_reliable_flag_can_make_or_break_the_rule() {
    let mut d = disk(80);
    put(&mut d, 2, b"XYZ1 file body");
    put(&mut d, 8, b"UU");
    // marked reliable by hand: now it does end the file
    let found = run_limited(d.clone(), "ext=x magic=58595A31 until=next max=1M\next=u magic=5555 size=1K reliable=yes", 40);
    assert_eq!(found.iter().find(|f| f.0.contains("/x/")).unwrap().1, 6 * C as u64);
    // marked unreliable by hand: a long signature no longer ends files
    d[12 * C..12 * C + PNG_MAGIC.len()].copy_from_slice(PNG_MAGIC);
    let found = run_limited(d, "ext=x magic=58595A31 until=next max=1M\next=n magic=0102030405 size=1K reliable=no", 40);
    assert!(found.iter().any(|f| f.0.contains("/x/")));
}

#[test]
fn a_container_is_not_ended_by_what_it_holds() {
    let mut d = disk(80);
    put(&mut d, 2, b"XYZ1 file body");
    put(&mut d, 12, &totality_recover::testkit::png(3000, 1));
    let found = run_limited(d, "ext=x magic=58595A31 until=next max=1M container=yes", 40);
    assert_eq!(found.iter().find(|f| f.0.contains("/x/")).unwrap().1, 38 * C as u64);
}

#[test]
fn a_type_needs_some_way_to_end() {
    let e = parse_types("ext=x magic=00112233").unwrap_err();
    assert!(e.contains("until=next"), "{e}");
    assert!(parse_types("ext=x magic=00112233 until=later").is_err());
}

#[test]
fn malformed_patterns_say_what_is_wrong() {
    for (line, part) in [
        ("ext=x magic=?? size=1", "only wildcards"),
        ("ext=x magic=4G size=1", "not hexadecimal"),
        ("ext=x magic=41&G0 size=1", "mask"),
        ("ext=x magic=41 at=20..10 size=1", "backwards"),
        ("ext=x magic=41 at=ten size=1", "not a number"),
        ("ext=x magic=41 and=5 size=1", "OFFSET"),
        ("ext=x magic=41 and=0..9999:41 size=1", "past the first 4096"),
        ("ext=x magic=41 reliable=maybe size=1", "yes or no"),
    ] {
        let e = parse_types(line).unwrap_err();
        assert!(e.to_lowercase().contains(&part.to_lowercase()), "{line}: {e}");
    }
}

#[test]
fn a_type_prints_as_a_line_that_reads_back_the_same() {
    let text = "ext=cmplx magic=4D41&FE??43 at=2..8 footer=DEADBEEF min=10 max=2097152 or=0..4:ABCD and=12:55 not=20:00??11 reliable=no container=yes";
    let t = parse_types(text).unwrap().remove(0);
    let line = t.to_line();
    assert_eq!(parse_types(&line).unwrap()[0], t, "{line}");
    // and a plain one stays plain
    let plain = parse_types("ext=p magic=41424344 size=100").unwrap().remove(0);
    assert_eq!(plain.to_line(), "ext=p magic=41424344 size=100");
}

fn sample(id: u8, body: usize, tail: &[u8]) -> Vec<u8> {
    let mut s = b"REC1HEAD".to_vec();
    s.extend_from_slice(&[id, id.wrapping_mul(3), id ^ 0x5A, id.wrapping_add(9)]); // differs from file to file
    s.extend_from_slice(b"FMT2");
    s.extend((0..body).map(|i| (i as u8).wrapping_mul(id).wrapping_add(id)));
    s.extend_from_slice(tail);
    s
}

#[test]
fn a_signature_is_made_from_sample_files() {
    let s: Vec<Vec<u8>> = vec![sample(1, 300, b"ENDMARK!"), sample(2, 900, b"ENDMARK!"), sample(3, 500, b"ENDMARK!")];
    let refs: Vec<&[u8]> = s.iter().map(|v| v.as_slice()).collect();
    let t = signature_from_samples(&refs, "rec").unwrap();
    assert_eq!(t.magic.bytes.len(), 16, "the start ends with the last fixed byte: {}", t.to_line());
    assert_eq!(t.magic.mask[8..12], [0, 0, 0, 0], "the four bytes that differ are wildcards");
    assert_eq!(t.footer.as_deref(), Some(&b"ENDMARK!"[..]));
    // it reads back, and it finds a fourth file of the type, of a length none of the samples had
    assert_eq!(parse_types(&t.to_line()).unwrap()[0], t);
    let fourth = sample(77, 1234, b"ENDMARK!");
    let mut d = disk(80);
    put(&mut d, 5, &fourth);
    let found = run(d, &t.to_line());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].1, fourth.len() as u64);
}

#[test]
fn samples_of_one_length_give_a_fixed_size_and_unlike_ends_give_until_next() {
    let same: Vec<Vec<u8>> = vec![sample(1, 100, b"aaaa"), sample(2, 100, b"bbbb")];
    let refs: Vec<&[u8]> = same.iter().map(|v| v.as_slice()).collect();
    assert_eq!(signature_from_samples(&refs, "r").unwrap().size, Some(same[0].len() as u64));
    let unlike: Vec<Vec<u8>> = vec![sample(1, 100, b"aaaa"), sample(2, 150, b"bbbb")];
    let refs: Vec<&[u8]> = unlike.iter().map(|v| v.as_slice()).collect();
    let t = signature_from_samples(&refs, "r").unwrap();
    assert!(t.until_next && t.footer.is_none() && t.size.is_none());
}

#[test]
fn samples_that_say_too_little_are_refused() {
    let one = sample(1, 10, b"x");
    assert!(signature_from_samples(&[&one], "r").is_err(), "one sample tells nothing");
    let generic: Vec<Vec<u8>> = vec![vec![0u8; 100], vec![0u8; 200]];
    let refs: Vec<&[u8]> = generic.iter().map(|v| v.as_slice()).collect();
    let e = signature_from_samples(&refs, "z").unwrap_err();
    assert!(e.contains("too generic"), "{e}");
    let unrelated: Vec<Vec<u8>> = vec![b"abcdefgh".to_vec(), b"ZYXWVUTS".to_vec()];
    let refs: Vec<&[u8]> = unrelated.iter().map(|v| v.as_slice()).collect();
    assert!(signature_from_samples(&refs, "z").is_err());
}

#[test]
fn a_type_can_be_tested_on_a_file() {
    let t = parse_types("ext=rec magic=524543314845414 4 footer=454E444D41524B21").unwrap_or_else(|_| parse_types("ext=rec magic=5245433148454144 footer=454E444D41524B21").unwrap()).remove(0);
    let f = sample(9, 300, b"ENDMARK!");
    let r = test_type(&t, &f, 512);
    assert!(r.matched);
    assert_eq!(r.length, Some(f.len()));
    let mut cut = f.clone();
    cut.truncate(100);
    assert!(test_type(&t, &cut, 512).matched);
    assert_eq!(test_type(&t, &cut, 512).length, None, "no footer inside what is there");
    assert!(!test_type(&t, b"something else entirely", 512).matched);
}

#[test]
fn pattern_helpers_behave() {
    let p = Pattern::exact(0, b"ABCD");
    assert_eq!(p.distinct_fixed(), 4);
    assert_eq!(Pattern::exact(0, b"AAAA").distinct_fixed(), 1);
    assert_eq!(p.find(b"xxABCD"), None);
    assert_eq!(Pattern { at: 0, at_max: 4, bytes: b"ABCD".to_vec(), mask: vec![0xFF; 4] }.find(b"xxABCD"), Some(2));
}

#[test]
fn the_signature_search_tells_the_source_what_it_will_read_next() {
    use totality_recover::source::Source;
    struct Hinting {
        inner: MemSource,
        last: std::cell::Cell<Option<(u64, usize)>>,
        hits: std::rc::Rc<std::cell::Cell<u32>>,
    }
    impl Source for Hinting {
        fn len(&self) -> u64 {
            self.inner.len()
        }
        fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
            if buf.len() >= 1 << 20 && self.last.get() == Some((off, buf.len())) {
                self.hits.set(self.hits.get() + 1);
            }
            self.inner.read_at(off, buf)
        }
        fn prefetch(&mut self, off: u64, len: usize) {
            self.last.set(Some((off, len)));
        }
    }
    // 20 MiB of free clusters, searched in pieces of 4 MiB: five reads, four of them hinted
    let hits = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut src = Hinting { inner: MemSource(vec![0u8; 20 << 20]), last: Default::default(), hits: hits.clone() };
    let n = (20 << 20) / C as u64;
    carve(&mut src, &map(n), &mut |_, _| true).unwrap();
    assert_eq!(hits.get(), 4);
}
