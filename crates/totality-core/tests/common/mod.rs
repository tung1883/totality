//! Where the disk images come from. A test that needs one fails without it, so that a run without
//! images cannot look like a run that checked something. `APFS_SKIP_IMAGES=1` skips them on purpose.
//! `tools/make-test-images.sh` makes the images.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

pub fn folder() -> PathBuf {
    std::env::var_os("APFS_TEST_DIR").map_or_else(|| PathBuf::from(r"D:\VM"), PathBuf::from)
}

fn missing(what: &str) {
    if std::env::var_os("APFS_SKIP_IMAGES").is_some() {
        eprintln!("skipped: {what}");
        return;
    }
    panic!("{what}. Make the images with tools/make-test-images.sh and point APFS_TEST_DIR at them, or set APFS_SKIP_IMAGES=1 to skip these tests");
}

/// The image called `name`; `None` only when skipping was asked for.
pub fn image(name: &str) -> Option<PathBuf> {
    let path = folder().join(name);
    if path.exists() {
        return Some(path);
    }
    missing(&format!("{} is missing", path.display()));
    None
}

/// Hands a written image to an outside checker: copies it into `APFS_KEEP_DIR` if that is set.
pub fn keep(image: &Path, name: &str) {
    let Some(folder) = std::env::var_os("APFS_KEEP_DIR") else { return };
    // a test that already failed must not fail a second time while unwinding
    if let Err(e) = std::fs::copy(image, Path::new(&folder).join(format!("{name}.img"))) {
        eprintln!("could not keep {name}.img: {e}");
    }
}
