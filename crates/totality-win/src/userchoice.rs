//! Setting the default app for a file type, the way Windows Settings does it.
//!
//! Since Windows 8 the choice lives in `HKCU\...\FileExts\<.ext>\UserChoice` as a ProgId plus a `Hash` that ties
//! it to the user, the ProgId and the minute it was written; a choice without a valid hash is thrown away by
//! Windows. The hash is not documented. This is the algorithm worked out by the SetUserFTA tool (Christoph
//! Kolbicz) and its PowerShell port, checked against the choices Windows itself stored on this PC.
//!
//! Windows 10/11 updates since 2024 add a driver (UCPD) that refuses these writes for a few types (.pdf, http,
//! https): then [`set_default`] fails with [`Refused`] and the caller falls back to Windows' own Open with box.
use std::path::Path;
use windows_sys::Win32::Foundation::{LocalFree, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, FILETIME, HANDLE};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_READ, KEY_SET_VALUE, REG_SZ,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const FILE_EXTS: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts";
const EXPERIENCE: &str = "User Choice set via Windows User Experience {D18B6DD5-6124-4341-9318-804003BAFA0B}";

/// Windows (its UCPD driver) does not let programs change the default for this type.
#[derive(Debug)]
pub struct Refused;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The hash Windows keeps next to a UserChoice. `base` = ext + user SID + ProgId + time + experience string.
pub fn hash(base: &str) -> String {
    use md5::Digest;
    let mut data: Vec<u8> = base.to_lowercase().encode_utf16().flat_map(u16::to_le_bytes).collect();
    data.extend_from_slice(&[0, 0]);
    let md5 = md5::Md5::digest(&data);
    let lb = base.encode_utf16().count() * 2 + 2;
    let length = (if lb & 4 == 0 { 1 } else { 0 }) + (lb >> 2) as i64 - 1;
    if length <= 1 {
        return String::new();
    }
    let at = |b: &[u8], i: usize| -> u32 { b.get(i..i + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])) };
    let count = (((length - 2) >> 1) + 1) as usize;
    let (w, hi) = (u32::wrapping_mul, |x: u32| x >> 16);

    let (m1, m2) = ((at(&md5, 0) | 1).wrapping_add(0x69FB0000), (at(&md5, 4) | 1).wrapping_add(0x13DB0000));
    let (mut cache, mut o1, mut o2, mut p) = (0u32, 0u32, 0u32, 0usize);
    for _ in 0..count {
        let r0 = at(&data, p).wrapping_add(o1);
        let r1 = at(&data, p + 4);
        p += 8;
        let r2a = w(r0, m1).wrapping_sub(w(0x10FA9605, hi(r0)));
        let r2b = w(0x79F8A395, r2a).wrapping_add(w(0x689B6B9F, hi(r2a)));
        let r3 = w(0xEA970001, r2b).wrapping_sub(w(0x3C101569, hi(r2b)));
        let r4 = r3.wrapping_add(r1);
        let r5 = cache.wrapping_add(r3);
        let r6a = w(r4, m2).wrapping_sub(w(0x3CE8EC25, hi(r4)));
        let r6b = w(0x59C3AF2D, r6a).wrapping_sub(w(0x2232E0F1, hi(r6a)));
        o1 = w(0x1EC90001, r6b).wrapping_add(w(0x35BD1EC9, hi(r6b)));
        o2 = r5.wrapping_add(o1);
        cache = o2;
    }
    let (a1, a2) = (o1, o2);

    let (m1, m2) = (at(&md5, 0) | 1, at(&md5, 4) | 1);
    let (mut cache, mut o1, mut o2, mut p) = (0u32, 0u32, 0u32, 0usize);
    for _ in 0..count {
        let r0 = at(&data, p).wrapping_add(o1);
        let r1a = w(r0, m1);
        let r1b = w(0xB1110000, r1a).wrapping_sub(w(0x30674EEF, hi(r1a)));
        let r2a = w(0x5B9F0000, r1b).wrapping_sub(w(0x78F7A461, hi(r1b)));
        let r2b = w(0x12CEB96D, hi(r2a)).wrapping_sub(w(0x46930000, r2a));
        let r3 = w(0x1D830000, r2b).wrapping_add(w(0x257E1D83, hi(r2b)));
        let r4a = w(m2, r3.wrapping_add(at(&data, p + 4)));
        let r4b = w(0x16F50000, r4a).wrapping_sub(w(0x5D8BE90B, hi(r4a)));
        let r5a = w(0x96FF0000, r4b).wrapping_sub(w(0x2C7C6901, hi(r4b)));
        let r5b = w(0x2B890000, r5a).wrapping_add(w(0x7C932B89, hi(r5a)));
        o1 = w(0x9F690000, r5b).wrapping_sub(w(0x405B6097, hi(r5b)));
        o2 = o1.wrapping_add(cache).wrapping_add(r3);
        cache = o2;
        p += 8;
    }
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&(a1 ^ o1).to_le_bytes());
    out[4..].copy_from_slice(&(a2 ^ o2).to_le_bytes());
    b64(&out)
}

fn b64(d: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::new();
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        o.push(T[(n >> 18) as usize & 63] as char);
        o.push(T[(n >> 12) as usize & 63] as char);
        o.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        o.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    o
}

/// "S-1-5-21-..." of the user this process runs as.
pub fn user_sid() -> Option<String> {
    unsafe {
        let mut tok: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return None;
        }
        let mut buf = vec![0u8; 256];
        let mut n = 0u32;
        let ok = GetTokenInformation(tok, TokenUser, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut n);
        windows_sys::Win32::Foundation::CloseHandle(tok);
        if ok == 0 {
            return None;
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(tu.User.Sid, &mut s) == 0 || s.is_null() {
            return None;
        }
        let mut len = 0;
        while *s.add(len) != 0 {
            len += 1;
        }
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, len));
        LocalFree(s as *mut _);
        Some(out)
    }
}

struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

fn open(root: HKEY, path: &str, access: u32) -> Option<Key> {
    let p = wide(path);
    let mut k: HKEY = std::ptr::null_mut();
    (unsafe { RegOpenKeyExW(root, p.as_ptr(), 0, access, &mut k) } == 0).then_some(Key(k))
}

impl Key {
    fn value_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut name = vec![0u16; 512];
            let mut n = name.len() as u32;
            let r = unsafe { RegEnumValueW(self.0, i, name.as_mut_ptr(), &mut n, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
            if r != 0 {
                break;
            }
            out.push(String::from_utf16_lossy(&name[..n as usize]));
        }
        out
    }
    fn string(&self, name: &str) -> Option<String> {
        let n = wide(name);
        let mut buf = vec![0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        let mut ty = 0u32;
        if unsafe { RegQueryValueExW(self.0, n.as_ptr(), std::ptr::null(), &mut ty, buf.as_mut_ptr() as *mut u8, &mut bytes) } != 0 || ty != REG_SZ {
            return None;
        }
        let len = (bytes as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]);
        Some(s.trim_end_matches('\0').to_string())
    }
    fn set_string(&self, name: &str, value: &str) -> u32 {
        let (n, v) = (wide(name), wide(value));
        unsafe { RegSetValueExW(self.0, n.as_ptr(), 0, REG_SZ, v.as_ptr() as *const u8, (v.len() * 2) as u32) }
    }
    /// Last write time, 100 ns units since 1601 (UTC).
    fn written(&self) -> u64 {
        let mut ft = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let n = std::ptr::null_mut();
        unsafe { RegQueryInfoKeyW(self.0, std::ptr::null_mut(), n, std::ptr::null(), n, n, n, n, n, n, n, &mut ft) };
        (ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64
    }
}

fn create(root: HKEY, path: &str) -> Result<Key, u32> {
    let p = wide(path);
    let mut k: HKEY = std::ptr::null_mut();
    match unsafe { RegCreateKeyExW(root, p.as_ptr(), 0, std::ptr::null(), 0, KEY_SET_VALUE | KEY_QUERY_VALUE, std::ptr::null(), &mut k, std::ptr::null_mut()) } {
        0 => Ok(Key(k)),
        e => Err(e),
    }
}

fn friendly(assoc: &str, what: i32) -> String {
    let e = wide(assoc);
    let mut buf = vec![0u16; 1024];
    let mut n = buf.len() as u32;
    if unsafe { windows_sys::Win32::UI::Shell::AssocQueryStringW(0, what, e.as_ptr(), std::ptr::null(), buf.as_mut_ptr(), &mut n) } < 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)])
}

/// The ProgId that stands for app `id` / `name` (from `assoc::apps_for`) when opening files of type `ext`.
pub fn progid_for(ext: &str, id: &str, name: &str) -> Option<String> {
    let mut cands: Vec<String> = Vec::new();
    if let Some(k) = open(HKEY_CLASSES_ROOT, &format!(r"{ext}\OpenWithProgids"), KEY_READ) {
        cands.extend(k.value_names());
    }
    if let Some(k) = open(HKEY_CURRENT_USER, &format!(r"{FILE_EXTS}\{ext}\OpenWithProgids"), KEY_READ) {
        cands.extend(k.value_names());
    }
    if let Some(k) = open(HKEY_CLASSES_ROOT, ext, KEY_READ) {
        cands.extend(k.string(""));
    }
    let mut seen = std::collections::HashSet::new();
    cands.retain(|c| !c.is_empty() && seen.insert(c.to_lowercase()));
    let by_path = Path::new(id).is_absolute();
    let file = Path::new(id).file_name().map(|f| f.to_string_lossy().to_lowercase());
    for c in &cands {
        if by_path {
            let exe = friendly(c, 2); // ASSOCSTR_EXECUTABLE
            if exe.eq_ignore_ascii_case(id) {
                return Some(c.clone());
            }
        } else if friendly(c, 4).eq_ignore_ascii_case(name) {
            return Some(c.clone()); // ASSOCSTR_FRIENDLYAPPNAME (Store apps)
        }
    }
    // a program found by its file name only (a newer copy in another folder)
    if let Some(f) = &file {
        for c in &cands {
            let exe = friendly(c, 2);
            if Path::new(&exe).file_name().is_some_and(|e| e.to_string_lossy().to_lowercase() == *f) {
                return Some(c.clone());
            }
        }
        // programs registered only under Applications\<name.exe>
        if open(HKEY_CLASSES_ROOT, &format!(r"Applications\{f}"), KEY_READ).is_some() {
            return Some(format!(r"Applications\{f}"));
        }
    }
    None
}

/// Registers a program picked by hand (`Applications\name.exe`, for this user) so it can open files; returns its ProgId.
pub fn register_program(exe: &Path) -> Result<String, String> {
    let f = exe.file_name().ok_or("not a program")?.to_string_lossy().into_owned();
    let k = create(HKEY_CURRENT_USER, &format!(r"Software\Classes\Applications\{f}\shell\open\command")).map_err(|e| format!("could not register the app (error {e})"))?;
    let r = k.set_string("", &format!("\"{}\" \"%1\"", exe.display()));
    if r != 0 {
        return Err(format!("could not register the app (error {r})"));
    }
    Ok(format!(r"Applications\{f}"))
}

/// Make `progid` the default app for files of type `ext` (".txt"), for this user.
pub fn set_default(ext: &str, progid: &str) -> Result<(), Result<Refused, String>> {
    if protected(ext) {
        return Err(Ok(Refused)); // checked first: the old choice must not be deleted for nothing
    }
    let sid = user_sid().ok_or(Err("could not read the user's id".to_string()))?;
    let path = format!(r"{FILE_EXTS}\{ext}\UserChoice");
    // the old key denies "set value" to the user; it is replaced, not edited
    let p = wide(&path);
    match unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, p.as_ptr()) } {
        0 | ERROR_FILE_NOT_FOUND => {}
        ERROR_ACCESS_DENIED => return Err(Ok(Refused)),
        e => return Err(Err(format!("could not clear the old choice (error {e})"))),
    }
    let k = match create(HKEY_CURRENT_USER, &path) {
        Ok(k) => k,
        Err(ERROR_ACCESS_DENIED) => return Err(Ok(Refused)),
        Err(e) => return Err(Err(format!("could not save the choice (error {e})"))),
    };
    match k.set_string("ProgId", progid) {
        0 => {}
        ERROR_ACCESS_DENIED => return Err(Ok(Refused)),
        e => return Err(Err(format!("could not save the choice (error {e})"))),
    }
    // the hash covers the minute the key was last written; writing the hash itself must not move it to the next one
    for _ in 0..3 {
        let minute = k.written() / 600_000_000 * 600_000_000;
        let stamp = format!("{:08x}{:08x}", minute >> 32, minute & 0xFFFF_FFFF);
        let h = hash(&format!("{ext}{sid}{progid}{stamp}{EXPERIENCE}"));
        match k.set_string("Hash", &h) {
            0 => {}
            ERROR_ACCESS_DENIED => return Err(Ok(Refused)),
            e => return Err(Err(format!("could not save the choice (error {e})"))),
        }
        if k.written() / 600_000_000 * 600_000_000 == minute {
            break;
        }
    }
    drop(k);
    // SHCNE_ASSOCCHANGED: Explorer and open dialogs pick the new choice up
    unsafe { windows_sys::Win32::UI::Shell::SHChangeNotify(0x0800_0000, 0, std::ptr::null(), std::ptr::null()) };
    Ok(())
}

/// Types the UCPD driver guards (when it is installed and not switched off).
pub fn protected(ext: &str) -> bool {
    const GUARDED: [&str; 1] = [".pdf"];
    if !GUARDED.contains(&ext.to_lowercase().as_str()) {
        return false;
    }
    let Some(k) = open(windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Services\UCPD", KEY_READ) else { return false };
    let n = wide("Start");
    let (mut v, mut sz, mut ty) = (0u32, 4u32, 0u32);
    let r = unsafe { RegQueryValueExW(k.0, n.as_ptr(), std::ptr::null(), &mut ty, &mut v as *mut u32 as *mut u8, &mut sz) };
    r != 0 || v != 4 // 4 = disabled
}

/// The ProgId Windows uses for this type now (only a choice the user made, with a hash).
pub fn current(ext: &str) -> Option<String> {
    open(HKEY_CURRENT_USER, &format!(r"{FILE_EXTS}\{ext}\UserChoice"), KEY_READ).and_then(|k| k.string("ProgId"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes a real choice for a made-up type, asks Windows which app opens it now, and removes it again.
    /// Run by hand: `cargo test -p totality-win --lib sets_a_scratch_type -- --ignored`
    #[test]
    #[ignore]
    fn sets_a_scratch_type() {
        let ext = ".blocktest";
        let progid = if open(HKEY_CLASSES_ROOT, "txtfile", KEY_READ).is_some() { "txtfile" } else { r"Applications\notepad.exe" };
        set_default(ext, progid).unwrap();
        let app = friendly(ext, 4);
        let now = current(ext);
        unsafe { windows_sys::Win32::System::Registry::RegDeleteTreeW(HKEY_CURRENT_USER, wide(&format!(r"{FILE_EXTS}\{ext}")).as_ptr()) };
        unsafe { windows_sys::Win32::UI::Shell::SHChangeNotify(0x0800_0000, 0, std::ptr::null(), std::ptr::null()) };
        eprintln!("{ext} -> {now:?}, opens with {app:?}");
        assert_eq!(now.as_deref(), Some(progid));
        assert!(app.to_lowercase().contains("notepad"), "Windows ignored the choice: {app}");
    }

    /// Every choice Windows stored on this PC whose key was not touched after Windows hashed it must come out the
    /// same. (Keys rewritten later by other programs no longer match their own hash; at least some must.)
    #[test]
    fn matches_the_hashes_windows_stored() {
        let Some(sid) = user_sid() else { return };
        let Some(fe) = open(HKEY_CURRENT_USER, FILE_EXTS, KEY_READ) else { return };
        let mut names = Vec::new();
        for i in 0.. {
            let mut name = vec![0u16; 256];
            let mut n = name.len() as u32;
            let r = unsafe { windows_sys::Win32::System::Registry::RegEnumKeyExW(fe.0, i, name.as_mut_ptr(), &mut n, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
            if r != 0 {
                break;
            }
            names.push(String::from_utf16_lossy(&name[..n as usize]));
        }
        let (mut ok, mut seen) = (0, 0);
        for ext in names {
            let Some(k) = open(HKEY_CURRENT_USER, &format!(r"{FILE_EXTS}\{ext}\UserChoice"), KEY_READ) else { continue };
            let (Some(progid), Some(stored)) = (k.string("ProgId"), k.string("Hash")) else { continue };
            seen += 1;
            let minute = k.written() / 600_000_000 * 600_000_000;
            let stamp = format!("{:08x}{:08x}", minute >> 32, minute & 0xFFFF_FFFF);
            if hash(&format!("{ext}{sid}{progid}{stamp}{EXPERIENCE}")) == stored {
                ok += 1;
            }
        }
        eprintln!("{ok} of {seen} stored choices reproduced");
        assert!(seen == 0 || ok > 0);
    }
}
