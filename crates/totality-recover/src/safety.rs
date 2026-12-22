//! Keeps recovered files off the disk they come from: writing to the source can overwrite the very data being rescued.
use std::path::Path;

/// The physical disk number that holds the drive `path` is on, when Windows can tell.
#[cfg(windows)]
pub fn disk_of_path(path: &Path) -> Option<u32> {
    use std::os::windows::io::AsRawHandle;
    extern "system" {
        fn DeviceIoControl(h: *mut core::ffi::c_void, code: u32, inb: *const u8, insz: u32, out: *mut u8, outsz: u32, ret: *mut u32, ov: *mut u8) -> i32;
    }
    const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
    let abs = std::path::absolute(path).ok()?;
    let text = abs.to_string_lossy().to_string();
    let b = text.as_bytes();
    if b.len() < 2 || b[1] != b':' || !b[0].is_ascii_alphabetic() {
        return None;
    }
    let volume = format!(r"\\.\{}:", b[0] as char);
    let f = std::fs::File::open(volume).ok()?;
    let mut out = [0u8; 1024];
    let mut ret = 0u32;
    let ok = unsafe { DeviceIoControl(f.as_raw_handle() as *mut _, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, std::ptr::null(), 0, out.as_mut_ptr(), out.len() as u32, &mut ret, std::ptr::null_mut()) };
    if ok == 0 || ret < 12 || u32::from_le_bytes(out[0..4].try_into().unwrap()) == 0 {
        return None;
    }
    Some(u32::from_le_bytes(out[8..12].try_into().unwrap()))
}

#[cfg(not(windows))]
pub fn disk_of_path(_: &Path) -> Option<u32> {
    None
}

/// The disk number named by a source such as `\\.\PhysicalDrive3`.
pub fn disk_of_source(source: &str) -> Option<u32> {
    source.strip_prefix(r"\\.\PhysicalDrive").and_then(|n| n.parse().ok())
}

/// The drive letter named by a source such as `\\.\D:`.
fn letter_of_source(source: &str) -> Option<char> {
    let rest = source.strip_prefix(r"\\.\")?;
    let mut c = rest.chars();
    let l = c.next()?;
    (l.is_ascii_alphabetic() && c.next() == Some(':') && c.next().is_none()).then(|| l.to_ascii_uppercase())
}

/// An error text when `out` is on the disk that `source` reads, else `None`.
pub fn same_disk(source: &str, out: &Path) -> Option<String> {
    if let Some(letter) = letter_of_source(source) {
        let abs = std::path::absolute(out).ok()?.to_string_lossy().to_string();
        if abs.chars().next().map(|c| c.to_ascii_uppercase()) == Some(letter) && abs.chars().nth(1) == Some(':') {
            return Some(format!("{} is on {letter}:, the drive being recovered from; choose a folder on another drive", out.display()));
        }
        let disk = disk_of_path(Path::new(&format!("{letter}:\\")))?;
        return (disk_of_path(out) == Some(disk)).then(|| format!("{} is on disk {disk}, the disk being recovered from; choose a folder on another physical disk", out.display()));
    }
    let disk = disk_of_source(source)?;
    (disk_of_path(out) == Some(disk)).then(|| format!("{} is on disk {disk}, the disk being recovered from; choose a folder on another physical disk", out.display()))
}
