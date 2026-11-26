//! What the quick window can launch besides files: the apps Windows lists in the Start menu (classic and Store apps,
//! through the shell's virtual "Applications" folder) and a "run this text" helper. No process is spawned by Totality
//! itself; everything goes through `ShellExecuteW`, like Explorer or the Win+R dialog.
use std::ffi::c_void;
use windows_sys::core::GUID;
use windows_sys::Win32::System::Com::{CoInitializeEx, CoTaskMemFree};
use windows_sys::Win32::UI::Shell::SHCreateItemFromParsingName;

const IID_ISHELLITEM: GUID = GUID { data1: 0x43826d1e, data2: 0xe718, data3: 0x42ee, data4: [0xbc, 0x55, 0xa1, 0xe2, 0x61, 0xc3, 0x7b, 0xfe] };
const BHID_ENUMITEMS: GUID = GUID { data1: 0x94f60519, data2: 0x2850, data3: 0x4924, data4: [0xaa, 0x5a, 0xd1, 0x5e, 0x84, 0x86, 0x80, 0x39] };
const IID_IENUMSHELLITEMS: GUID = GUID { data1: 0x70629033, data2: 0xe363, data3: 0x4a28, data4: [0xa5, 0x67, 0x0d, 0xb7, 0x80, 0x06, 0xe6, 0xd7] };
const SIGDN_NORMALDISPLAY: i32 = 0;
const SIGDN_PARENTRELATIVEPARSING: i32 = 0x8001_8001u32 as i32;

#[repr(C)]
struct ItemVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    bind_to_handler: unsafe extern "system" fn(*mut c_void, *mut c_void, *const GUID, *const GUID, *mut *mut c_void) -> i32,
    get_parent: usize,
    get_display_name: unsafe extern "system" fn(*mut c_void, i32, *mut *mut u16) -> i32,
}

#[repr(C)]
struct EnumVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    next: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void, *mut u32) -> i32,
}

#[derive(Clone, Debug)]
pub struct AppEntry {
    pub name: String,
    /// What `ShellExecute` opens: `shell:AppsFolder\<id>` or the path of a Start menu shortcut.
    pub target: String,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn display_name(item: *mut c_void, kind: i32) -> Option<String> {
    let vtbl = *(item as *const *const ItemVtbl);
    let mut p: *mut u16 = std::ptr::null_mut();
    if ((*vtbl).get_display_name)(item, kind, &mut p) < 0 || p.is_null() {
        return None;
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
    CoTaskMemFree(p as *const c_void);
    Some(s)
}

/// Junk the Start menu carries next to real apps.
fn skip_name(name: &str) -> bool {
    let n = name.to_lowercase();
    ["uninstall", "readme", "read me", "release notes", "documentation", "user guide", "license"].iter().any(|w| n.contains(w))
}

/// Every app in the Start menu, classic and Store: the entries of the shell's `shell:AppsFolder`.
fn apps_from_shell() -> Option<Vec<AppEntry>> {
    unsafe {
        CoInitializeEx(std::ptr::null(), 0x2);
        let mut folder: *mut c_void = std::ptr::null_mut();
        let path = wide("shell:AppsFolder");
        if SHCreateItemFromParsingName(path.as_ptr(), std::ptr::null_mut(), &IID_ISHELLITEM, &mut folder) < 0 || folder.is_null() {
            return None;
        }
        let fv = *(folder as *const *const ItemVtbl);
        let mut en: *mut c_void = std::ptr::null_mut();
        let hr = ((*fv).bind_to_handler)(folder, std::ptr::null_mut(), &BHID_ENUMITEMS, &IID_IENUMSHELLITEMS, &mut en);
        let mut out = Vec::new();
        if hr >= 0 && !en.is_null() {
            let ev = *(en as *const *const EnumVtbl);
            loop {
                let (mut item, mut got): (*mut c_void, u32) = (std::ptr::null_mut(), 0);
                if ((*ev).next)(en, 1, &mut item, &mut got) != 0 || got == 0 || item.is_null() {
                    break;
                }
                if let (Some(name), Some(id)) = (display_name(item, SIGDN_NORMALDISPLAY), display_name(item, SIGDN_PARENTRELATIVEPARSING)) {
                    if !name.is_empty() && !skip_name(&name) {
                        out.push(AppEntry { name, target: format!("shell:AppsFolder\\{id}") });
                    }
                }
                ((*(*(item as *const *const ItemVtbl))).release)(item);
            }
            ((*ev).release)(en);
        }
        ((*fv).release)(folder);
        (!out.is_empty()).then_some(out)
    }
}

/// Fallback when the shell will not enumerate: the shortcuts in the two Start menu folders.
fn apps_from_start_menu() -> Vec<AppEntry> {
    let mut roots = Vec::new();
    if let Some(p) = std::env::var_os("ProgramData") {
        roots.push(std::path::PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(p) = std::env::var_os("APPDATA") {
        roots.push(std::path::PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    let mut out = Vec::new();
    let mut stack = roots;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
                let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                if !name.is_empty() && !skip_name(&name) {
                    out.push(AppEntry { name, target: p.to_string_lossy().into_owned() });
                }
            }
        }
    }
    out
}

/// The apps to offer, one per name, sorted by name.
pub fn list_apps() -> Vec<AppEntry> {
    let mut v = apps_from_shell().unwrap_or_else(apps_from_start_menu);
    v.sort_by_key(|a| a.name.to_lowercase());
    v.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
    v
}

/// Open `target` (a path, URL, `shell:` or `ms-settings:` address, program name). `admin` asks for "Run as administrator".
/// Otherwise no verb is named, so Windows uses the target's own default: Control Panel items (`ncpa.cpl`) have
/// `cplopen` and no `open`, and asking for `open` made Windows refuse them.
pub fn launch(target: &str, params: Option<&str>, admin: bool) -> Result<(), String> {
    crate::shell::execute(if admin { "runas" } else { "" }, target, params)
}

/// Split what a person typed into the program and its arguments: `"C:\Program Files\x.exe" -a b` or `notepad file.txt`.
pub fn split_command(text: &str) -> Option<(String, Option<String>)> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let (file, rest) = if let Some(r) = t.strip_prefix('"') {
        let end = r.find('"')?;
        (&r[..end], r[end + 1..].trim())
    } else {
        match t.find(char::is_whitespace) {
            Some(i) => (&t[..i], t[i..].trim()),
            None => (t, ""),
        }
    };
    (!file.is_empty()).then(|| (file.to_string(), (!rest.is_empty()).then(|| rest.to_string())))
}

/// The "run" mode of the quick window: start exactly what was typed, like the Win+R dialog (no shell is involved,
/// so `|`, `&` and redirects do not work; write `cmd /k ...` for those).
pub fn run_text(text: &str, admin: bool) -> Result<(), String> {
    let (file, params) = split_command(text).ok_or("Type a program or a path after >")?;
    launch(&file, params.as_deref(), admin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_split_like_the_run_dialog() {
        assert_eq!(split_command("notepad"), Some(("notepad".into(), None)));
        assert_eq!(split_command("  notepad  C:\\a b.txt "), Some(("notepad".into(), Some("C:\\a b.txt".into()))));
        assert_eq!(split_command("\"C:\\Program Files\\x.exe\" -a \"b c\""), Some(("C:\\Program Files\\x.exe".into(), Some("-a \"b c\"".into()))));
        assert_eq!(split_command("\"C:\\only quoted.exe\""), Some(("C:\\only quoted.exe".into(), None)));
        assert_eq!(split_command("\"unterminated"), None);
        assert_eq!(split_command("   "), None);
    }

    #[test]
    fn junk_start_menu_entries_are_skipped() {
        assert!(skip_name("Uninstall Foo"));
        assert!(skip_name("Foo ReadMe"));
        assert!(!skip_name("Visual Studio Code"));
    }
}
