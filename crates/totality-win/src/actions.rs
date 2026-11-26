//! What the quick window's action list does with a file or folder beyond opening it: run it as administrator, show it
//! in Explorer, open a terminal in a folder, put files on the clipboard for Explorer to paste, find an app's file.
//! The decisions (which files can run elevated, how a terminal is started, the clipboard's file list) are plain
//! functions with tests; only the last step talks to Windows.
use std::path::{Path, PathBuf};

/// Extensions Windows offers "Run as administrator" for (and `.ps1`, run elevated through PowerShell).
const ADMIN_EXT: &[&str] = &["exe", "msi", "bat", "cmd", "lnk", "msc", "cpl", "ps1"];

/// Can this file be started as administrator?
pub fn admin_eligible(name: &str) -> bool {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    ADMIN_EXT.contains(&ext.as_str())
}

/// What to start, elevated, for a file: the file itself, or PowerShell for a `.ps1` (with the execution policy lifted for
/// that one process, as Explorer's own "Run with PowerShell" does; the default policy refuses unsigned scripts).
pub fn admin_command(file: &Path) -> (String, String) {
    let f = file.to_string_lossy().into_owned();
    if f.to_ascii_lowercase().ends_with(".ps1") {
        ("powershell.exe".into(), format!("-NoProfile -ExecutionPolicy Bypass -File {}", quote_arg(&f)))
    } else {
        (f, String::new())
    }
}

/// `"..."` for a command line read the usual Windows way (CommandLineToArgvW): backslashes before the closing quote
/// are doubled, so `D:\` stays `D:\` instead of escaping the quote.
fn quote_arg(s: &str) -> String {
    let trailing = s.len() - s.trim_end_matches('\\').len();
    format!("\"{}{}\"", s, "\\".repeat(trailing))
}

/// Which terminal "Open terminal here" starts (the `app.terminal` setting).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Terminal {
    /// Windows Terminal when it is installed, else PowerShell
    Auto,
    WindowsTerminal,
    PowerShell,
    Cmd,
}

impl Terminal {
    /// `auto` (or anything unknown), `wt`, `powershell`, `cmd`.
    pub fn parse(s: &str) -> Terminal {
        match s.trim().to_ascii_lowercase().as_str() {
            "wt" => Terminal::WindowsTerminal,
            "powershell" => Terminal::PowerShell,
            "cmd" => Terminal::Cmd,
            _ => Terminal::Auto,
        }
    }
}

/// How to open terminal `t` in `dir` (Windows Terminal only when it is installed: else PowerShell). An elevated process
/// does not keep the starting folder it is given, so the folder is always passed as an argument.
pub fn terminal_command(dir: &str, t: Terminal, has_wt: bool) -> (String, String) {
    match t {
        Terminal::Cmd => ("cmd.exe".into(), format!("/k cd /d \"{dir}\"")),
        Terminal::Auto | Terminal::WindowsTerminal if has_wt => {
            // `;` separates commands for wt: escape it in a folder name
            ("wt.exe".into(), format!("-d {}", quote_arg(&dir.replace(';', "\\;"))))
        }
        _ => ("powershell.exe".into(), format!("-NoExit -Command \"Set-Location -LiteralPath '{}'\"", dir.replace('\'', "''"))),
    }
}

/// Is Windows Terminal installed (its `wt.exe` alias in the user's WindowsApps folder)?
pub fn has_windows_terminal() -> bool {
    std::env::var_os("LOCALAPPDATA").is_some_and(|d| PathBuf::from(d).join(r"Microsoft\WindowsApps\wt.exe").exists())
}

/// The clipboard's file list (`CF_HDROP`): a DROPFILES header, then the paths in UTF-16, each ended by a NUL, and one
/// more NUL at the end.
pub fn drop_files_bytes(paths: &[PathBuf]) -> Vec<u8> {
    const HEADER: u32 = 20; // pFiles, pt.x, pt.y, fNC, fWide
    let mut out = Vec::new();
    out.extend_from_slice(&HEADER.to_le_bytes());
    out.extend_from_slice(&[0u8; 12]); // pt, fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for p in paths {
        for u in p.to_string_lossy().encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&[0, 0]);
    }
    out.extend_from_slice(&[0, 0]);
    out
}

/// The file of a Start menu app, from its `shell:AppsFolder\<id>` target or its shortcut: an absolute path as it is, a
/// `{known folder GUID}\rest` id with the folder filled in. `None` for Store apps and other ids without a file.
pub fn app_file(target: &str) -> Option<PathBuf> {
    let id = target.strip_prefix(r"shell:AppsFolder\").unwrap_or(target);
    let p = if id.len() > 2 && id.as_bytes()[1] == b':' {
        PathBuf::from(id)
    } else {
        let (guid, rest) = split_known_folder(id)?;
        known_folder(guid)?.join(rest)
    };
    p.exists().then_some(p)
}

/// `{6D809377-6AF0-444B-8957-A3773F02200E}\Notepad++\notepad++.exe` -> (the GUID, the rest).
pub(crate) fn split_known_folder(id: &str) -> Option<(&str, &str)> {
    let close = id.find('}')?;
    let (guid, rest) = (&id[..=close], id[close + 1..].strip_prefix('\\')?);
    (guid.starts_with('{') && guid.len() == 38 && !rest.is_empty()).then_some((guid, rest))
}

#[cfg(windows)]
fn known_folder(guid: &str) -> Option<PathBuf> {
    use windows_sys::core::GUID;
    let h = |a: usize, b: usize| u64::from_str_radix(&guid[a..b], 16).ok();
    let (d1, d2, d3) = (h(1, 9)? as u32, h(10, 14)? as u16, h(15, 19)? as u16);
    let mut d4 = [0u8; 8];
    for (k, at) in [20, 22, 25, 27, 29, 31, 33, 35].iter().enumerate() {
        d4[k] = h(*at, at + 2)? as u8;
    }
    let id = GUID { data1: d1, data2: d2, data3: d3, data4: d4 };
    let mut p: *mut u16 = std::ptr::null_mut();
    unsafe {
        let hr = windows_sys::Win32::UI::Shell::SHGetKnownFolderPath(&id, 0, std::ptr::null_mut(), &mut p);
        let out = (hr >= 0 && !p.is_null()).then(|| {
            let n = (0..).take_while(|&i| *p.add(i) != 0).count();
            PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)))
        });
        windows_sys::Win32::System::Com::CoTaskMemFree(p as *const std::ffi::c_void);
        out
    }
}
#[cfg(not(windows))]
fn known_folder(_guid: &str) -> Option<PathBuf> {
    None
}

/// What a shortcut (`.lnk`) points to, through Windows' own shortcut reader (`IShellLinkW`), so environment variables
/// and moved targets resolve as in Explorer. `None` when it points to no file (a URL, a Control Panel item...).
#[cfg(windows)]
pub fn shortcut_target(lnk: &Path) -> Option<PathBuf> {
    use std::ffi::c_void;
    use windows_sys::core::GUID;
    use windows_sys::Win32::System::Com::{CoCreateInstance, CoInitializeEx};
    const CLSID_SHELL_LINK: GUID = GUID { data1: 0x00021401, data2: 0, data3: 0, data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };
    const IID_SHELL_LINK_W: GUID = GUID { data1: 0x000214F9, data2: 0, data3: 0, data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };
    const IID_PERSIST_FILE: GUID = GUID { data1: 0x0000010B, data2: 0, data3: 0, data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };
    #[repr(C)]
    struct LinkVtbl {
        query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_path: unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut c_void, u32) -> i32,
    }
    #[repr(C)]
    struct PersistVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_class_id: usize,
        is_dirty: usize,
        load: unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32,
    }
    unsafe {
        CoInitializeEx(std::ptr::null(), 0x2);
        let mut link: *mut c_void = std::ptr::null_mut();
        if CoCreateInstance(&CLSID_SHELL_LINK, std::ptr::null_mut(), 1 /* CLSCTX_INPROC_SERVER */, &IID_SHELL_LINK_W, &mut link) < 0 || link.is_null() {
            return None;
        }
        let lv = *(link as *const *const LinkVtbl);
        let mut pf: *mut c_void = std::ptr::null_mut();
        let mut out = None;
        if ((*lv).query_interface)(link, &IID_PERSIST_FILE, &mut pf) >= 0 && !pf.is_null() {
            let pv = *(pf as *const *const PersistVtbl);
            let w: Vec<u16> = lnk.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
            if ((*pv).load)(pf, w.as_ptr(), 0 /* STGM_READ */) >= 0 {
                let mut buf = vec![0u16; 1024];
                // SLGP_UNCPRIORITY (2): a network target as \\server\share rather than a mapped letter
                if ((*lv).get_path)(link, buf.as_mut_ptr(), buf.len() as i32, std::ptr::null_mut(), 2) == 0 {
                    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    out = (n > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])));
                }
            }
            ((*pv).release)(pf);
        }
        ((*lv).release)(link);
        out
    }
}
#[cfg(not(windows))]
pub fn shortcut_target(_lnk: &Path) -> Option<PathBuf> {
    None
}

/// Open the folder holding `path` in Explorer with it selected; a folder itself is simply opened.
#[cfg(windows)]
pub fn show_in_explorer(path: &Path, select: bool) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName};
    if !path.exists() {
        return Err(format!("{} does not exist", path.display()));
    }
    if !select {
        return crate::shell::execute("explore", &path.to_string_lossy(), None).or_else(|_| crate::shell::execute("", &path.to_string_lossy(), None));
    }
    unsafe {
        windows_sys::Win32::System::Com::CoInitializeEx(std::ptr::null(), 0x2);
        let w: Vec<u16> = path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let mut pidl = std::ptr::null_mut();
        if SHParseDisplayName(w.as_ptr(), std::ptr::null_mut(), &mut pidl, 0, std::ptr::null_mut()) < 0 || pidl.is_null() {
            return Err("Windows could not find this item".into());
        }
        // one fully qualified item and no list: Explorer opens its folder with it selected
        let hr = SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0);
        windows_sys::Win32::System::Com::CoTaskMemFree(pidl as *const std::ffi::c_void);
        if hr < 0 {
            return Err(format!("Explorer could not show this item (0x{:08X})", hr as u32));
        }
    }
    Ok(())
}

/// Put files on the clipboard the way Explorer's Copy does, so Explorer (or a mail, a chat...) can paste them.
#[cfg(windows)]
pub fn set_clipboard_files(paths: &[PathBuf]) -> Result<(), String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
    if paths.is_empty() {
        return Err("nothing to copy".into());
    }
    const CF_HDROP: u32 = 15;
    let drop = drop_files_bytes(paths);
    let effect = 1u32.to_le_bytes(); // DROPEFFECT_COPY
    unsafe {
        // another program may have the clipboard open for a moment
        let mut open = false;
        for _ in 0..10 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                open = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if !open {
            return Err("the clipboard is in use by another program".into());
        }
        EmptyClipboard();
        let name: Vec<u16> = "Preferred DropEffect".encode_utf16().chain(std::iter::once(0)).collect();
        let ok = global(&drop).is_some_and(|h| SetClipboardData(CF_HDROP, h) != std::ptr::null_mut()) && global(&effect).is_some_and(|h| SetClipboardData(RegisterClipboardFormatW(name.as_ptr()), h) != std::ptr::null_mut());
        CloseClipboard();
        if ok {
            Ok(())
        } else {
            Err("Windows did not take the files onto the clipboard".into())
        }
    }
}

/// A movable global memory block holding `bytes` (the clipboard owns it once it has been given to it).
#[cfg(windows)]
unsafe fn global(bytes: &[u8]) -> Option<*mut std::ffi::c_void> {
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
    if h.is_null() {
        return None;
    }
    let p = GlobalLock(h) as *mut u8;
    if p.is_null() {
        return None;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
    GlobalUnlock(h);
    Some(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_can_run_as_administrator() {
        for n in ["setup.exe", "SETUP.EXE", "x.msi", "a.bat", "a.cmd", "App.lnk", "compmgmt.msc", "ncpa.cpl", "fix.ps1", "a.b.Exe"] {
            assert!(admin_eligible(n), "{n}");
        }
        for n in ["photo.jpg", "a.zip", "exe", "notes.txt", "noext", ".exe.txt"] {
            assert!(!admin_eligible(n), "{n}");
        }
    }

    #[test]
    fn a_script_runs_through_powershell_a_program_as_itself() {
        assert_eq!(admin_command(Path::new(r"D:\My Tools\fix it.ps1")), ("powershell.exe".into(), r#"-NoProfile -ExecutionPolicy Bypass -File "D:\My Tools\fix it.ps1""#.into()));
        assert_eq!(admin_command(Path::new(r"D:\a\setup.exe")), (r"D:\a\setup.exe".into(), String::new()));
        assert_eq!(admin_command(Path::new(r"D:\a\X.PS1")).0, "powershell.exe");
    }

    #[test]
    fn terminal_commands_keep_the_folder_exactly() {
        use Terminal::*;
        assert_eq!(terminal_command(r"D:\a b", Auto, true), ("wt.exe".into(), r#"-d "D:\a b""#.into()));
        // a drive root: the backslash before the quote is doubled so it does not escape it
        assert_eq!(terminal_command(r"D:\", Auto, true).1, r#"-d "D:\\""#);
        assert_eq!(terminal_command(r"D:\x;y", Auto, true).1, r#"-d "D:\x\;y""#);
        assert_eq!(terminal_command(r"D:\Tài liệu", Auto, true).1, r#"-d "D:\Tài liệu""#);
        assert_eq!(terminal_command(r"D:\Bob's files", Auto, false), ("powershell.exe".into(), r#"-NoExit -Command "Set-Location -LiteralPath 'D:\Bob''s files'""#.into()));
        assert_eq!(terminal_command(r"D:\", Auto, false).1, r#"-NoExit -Command "Set-Location -LiteralPath 'D:\'""#);
        assert_eq!(terminal_command(r"D:\a b", Cmd, true), ("cmd.exe".into(), r#"/k cd /d "D:\a b""#.into()));
        assert_eq!(terminal_command(r"D:\", Cmd, false).1, r#"/k cd /d "D:\""#); // cmd reads it as typed: no doubling
    }

    #[test]
    fn the_terminal_setting_is_followed_where_it_can_be() {
        use Terminal::*;
        assert_eq!(terminal_command(r"D:\x", PowerShell, true).0, "powershell.exe"); // chosen over an installed Windows Terminal
        assert_eq!(terminal_command(r"D:\x", WindowsTerminal, true).0, "wt.exe");
        assert_eq!(terminal_command(r"D:\x", WindowsTerminal, false).0, "powershell.exe"); // not installed (any more)
        assert_eq!(terminal_command(r"D:\x", Cmd, false).0, "cmd.exe");
        for (s, t) in [("auto", Auto), ("", Auto), ("nonsense", Auto), ("wt", WindowsTerminal), ("PowerShell", PowerShell), ("cmd", Cmd)] {
            assert_eq!(Terminal::parse(s), t, "{s:?}");
        }
    }

    #[test]
    fn the_clipboard_file_list_has_the_shape_explorer_reads() {
        let b = drop_files_bytes(&[PathBuf::from(r"C:\a.txt"), PathBuf::from(r"D:\é")]);
        assert_eq!(u32::from_le_bytes(b[0..4].try_into().unwrap()), 20);
        assert_eq!(u32::from_le_bytes(b[16..20].try_into().unwrap()), 1); // wide
        let w: Vec<u16> = b[20..].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let names: Vec<String> = w.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect();
        assert_eq!(names, [r"C:\a.txt", r"D:\é"]);
        assert_eq!(&w[w.len() - 2..], &[0, 0]); // ends with two NULs
    }

    #[test]
    fn app_ids_with_a_known_folder_are_split() {
        assert_eq!(split_known_folder(r"{6D809377-6AF0-444B-8957-A3773F02200E}\Notepad++\notepad++.exe"), Some(("{6D809377-6AF0-444B-8957-A3773F02200E}", r"Notepad++\notepad++.exe")));
        assert_eq!(split_known_folder("Microsoft.WindowsStore_8wekyb3d8bbwe!App"), None);
        assert_eq!(split_known_folder(r"{6D809377-6AF0-444B-8957-A3773F02200E}"), None);
        assert_eq!(app_file("shell:AppsFolder\\Microsoft.WindowsStore_8wekyb3d8bbwe!App"), None);
    }

    /// The real clipboard and the real Start menu (run by hand: `cargo test -p totality-win -- --ignored quick_actions`).
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn quick_actions_clipboard_round_trip() {
        use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
        use windows_sys::Win32::UI::Shell::DragQueryFileW;
        let dir = std::env::temp_dir().join("totality-clip-test");
        std::fs::create_dir_all(&dir).unwrap();
        let files = [dir.join("one.txt"), dir.join("two words.txt")];
        for f in &files {
            std::fs::write(f, b"x").unwrap();
        }
        set_clipboard_files(&files).unwrap();
        unsafe {
            assert!(OpenClipboard(std::ptr::null_mut()) != 0);
            let h = GetClipboardData(15);
            assert!(!h.is_null());
            let n = DragQueryFileW(h, u32::MAX, std::ptr::null_mut(), 0);
            let mut got = Vec::new();
            for i in 0..n {
                let mut buf = [0u16; 520];
                let len = DragQueryFileW(h, i, buf.as_mut_ptr(), buf.len() as u32) as usize;
                got.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
            }
            CloseClipboard();
            assert_eq!(got, files);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The Start menu's own shortcuts: most point to a file that exists (some, to programs since removed, do not).
    #[cfg(windows)]
    #[test]
    fn shortcuts_of_the_start_menu_resolve() {
        let Some(root) = std::env::var_os("ProgramData").map(|p| PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs")) else { return };
        let mut stack = vec![root];
        let (mut lnks, mut ok) = (0, 0);
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
                    lnks += 1;
                    if shortcut_target(&p).is_some_and(|t| t.exists()) {
                        ok += 1;
                    }
                }
            }
        }
        if lnks > 0 {
            assert!(ok * 2 >= lnks, "only {ok} of {lnks} Start menu shortcuts resolved to an existing file");
        }
        assert!(shortcut_target(Path::new(r"C:\no\such\file.lnk")).is_none());
    }

    #[cfg(windows)]
    #[test]
    #[ignore]
    fn quick_actions_app_files_exist() {
        let apps = crate::launcher::list_apps();
        let found: Vec<PathBuf> = apps.iter().filter_map(|a| app_file(&a.target)).collect();
        assert!(!found.is_empty(), "no app of {} has a file", apps.len());
        assert!(found.iter().all(|p| p.exists()));
        println!("{} of {} apps have a file", found.len(), apps.len());
    }
}
