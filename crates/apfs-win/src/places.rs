//! Folders Explorer pins at the top of its navigation pane: the standard user folders, plus cloud folders
//! (MEGA, OneDrive, Dropbox...) that register themselves in the registry.
use std::path::PathBuf;
use windows_sys::core::GUID;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_SZ};
use windows_sys::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Videos};

#[derive(Clone)]
pub struct Place {
    pub label: String,
    pub path: PathBuf,
    /// "folder" for the standard ones, "cloud" for sync folders
    pub kind: &'static str,
    /// the app's own icon (cloud folders), when it registers one
    pub icon: Option<crate::shell::Rgba>,
}

fn known(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let mut p: *mut u16 = std::ptr::null_mut();
        if SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut p) < 0 || p.is_null() {
            return None;
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
        CoTaskMemFree(p as *const _);
        Some(PathBuf::from(s))
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn open(root: HKEY, sub: &str) -> Option<HKEY> {
    let mut h: HKEY = std::ptr::null_mut();
    (RegOpenKeyExW(root, wide(sub).as_ptr(), 0, KEY_READ, &mut h) == 0).then_some(h)
}

/// A string (or DWORD, as text) value; `None` when missing.
unsafe fn value(h: HKEY, name: &str) -> Option<String> {
    let (mut ty, mut len) = (0u32, 0u32);
    let n = wide(name);
    if RegQueryValueExW(h, n.as_ptr(), std::ptr::null(), &mut ty, std::ptr::null_mut(), &mut len) != 0 || len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize + 2];
    if RegQueryValueExW(h, n.as_ptr(), std::ptr::null(), &mut ty, buf.as_mut_ptr(), &mut len) != 0 {
        return None;
    }
    match ty {
        REG_DWORD if len >= 4 => Some(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]).to_string()),
        REG_SZ | REG_EXPAND_SZ => {
            let w: Vec<u16> = buf[..len as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            let s = String::from_utf16_lossy(&w);
            Some(s.trim_end_matches('\0').to_string())
        }
        _ => None,
    }
}

/// `"C:\x\app.exe,-3"` (quotes and %VARS% allowed) -> its icon.
fn icon_from(spec: &str) -> Option<crate::shell::Rgba> {
    let mut s = spec.trim().to_string();
    while let (Some(a), Some(b)) = (s.find('%'), s.rfind('%')) {
        let Some(end) = s[a + 1..].find('%').map(|e| a + 1 + e) else { break };
        if end <= a || b <= a {
            break;
        }
        let val = std::env::var(&s[a + 1..end]).unwrap_or_default();
        s.replace_range(a..=end, &val);
    }
    let (file, idx) = match s.rsplit_once(',') {
        Some((f, i)) if i.trim().parse::<i32>().is_ok() => (f.to_string(), i.trim().parse().unwrap_or(0)),
        _ => (s.clone(), 0),
    };
    crate::shell::file_icon_at(file.trim_matches('"'), idx)
}

/// Cloud folders pinned to Explorer's navigation pane: (name, folder, icon).
fn pinned_folders() -> Vec<(String, PathBuf, Option<crate::shell::Rgba>)> {
    let mut out = Vec::new();
    unsafe {
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            let Some(clsid) = open(root, "Software\\Classes\\CLSID") else { continue };
            let mut i = 0u32;
            loop {
                let mut name = [0u16; 256];
                let mut len = name.len() as u32;
                if RegEnumKeyExW(clsid, i, name.as_mut_ptr(), &mut len, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
                    break;
                }
                i += 1;
                let key = String::from_utf16_lossy(&name[..len as usize]);
                let Some(k) = open(clsid, &key) else { continue };
                if value(k, "System.IsPinnedToNameSpaceTree").as_deref() == Some("1") {
                    if let (Some(label), Some(bag)) = (value(k, ""), open(k, "Instance\\InitPropertyBag")) {
                        if let Some(target) = value(bag, "TargetFolderPath") {
                            let target = PathBuf::from(target);
                            if !label.is_empty() && target.is_dir() && !out.iter().any(|(_, p, _): &(String, PathBuf, Option<crate::shell::Rgba>)| *p == target) {
                                let icon = open(k, "DefaultIcon").and_then(|d| {
                                    let v = value(d, "");
                                    RegCloseKey(d);
                                    v
                                }).and_then(|v| icon_from(&v));
                                out.push((label, target, icon));
                            }
                        }
                        RegCloseKey(bag);
                    }
                }
                RegCloseKey(k);
            }
            RegCloseKey(clsid);
        }
    }
    out
}

/// Cloud folders first-class, then the standard folders (only those that exist).
pub fn quick_access() -> Vec<Place> {
    let mut out: Vec<Place> = pinned_folders().into_iter().map(|(label, path, icon)| Place { label, path, kind: "cloud", icon }).collect();
    for (label, id) in [("Desktop", &FOLDERID_Desktop), ("Downloads", &FOLDERID_Downloads), ("Documents", &FOLDERID_Documents), ("Pictures", &FOLDERID_Pictures), ("Music", &FOLDERID_Music), ("Videos", &FOLDERID_Videos)] {
        if let Some(path) = known(id).filter(|p| p.is_dir()) {
            out.push(Place { label: label.into(), path, kind: "folder", icon: None });
        }
    }
    out
}
