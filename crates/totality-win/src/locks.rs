//! Which programs have a file open (Windows Restart Manager, the API installers use) and ending them.
//! No process is spawned; everything is a direct Windows call.
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::RestartManager::{RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY, RM_PROCESS_INFO};
use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

#[derive(Clone, Debug)]
pub struct Proc {
    pub pid: u32,
    /// friendly application name ("Notepad", "Microsoft Word")
    pub name: String,
    /// a Windows service rather than a program
    pub service: bool,
}

fn wide(p: &PathBuf) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// Programs that currently hold any of `paths` open (this app itself is left out).
pub fn processes_using(paths: &[PathBuf]) -> Result<Vec<Proc>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    unsafe {
        let mut session = 0u32;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        let rc = RmStartSession(&mut session, 0, key.as_mut_ptr());
        if rc != ERROR_SUCCESS {
            return Err(format!("could not start the in-use check (error {rc})"));
        }
        let wides: Vec<Vec<u16>> = paths.iter().map(wide).collect();
        let ptrs: Vec<*const u16> = wides.iter().map(|w| w.as_ptr()).collect();
        let result = (|| {
            let rc = RmRegisterResources(session, ptrs.len() as u32, ptrs.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null());
            if rc != ERROR_SUCCESS {
                return Err(format!("could not check these files (error {rc})"));
            }
            let (mut needed, mut count, mut reasons) = (0u32, 0u32, 0u32);
            let mut rc = RmGetList(session, &mut needed, &mut count, std::ptr::null_mut(), &mut reasons);
            if rc == ERROR_SUCCESS {
                return Ok(Vec::new()); // nothing holds them
            }
            if rc != ERROR_MORE_DATA {
                return Err(format!("the in-use check failed (error {rc})"));
            }
            let mut info: Vec<RM_PROCESS_INFO> = vec![std::mem::zeroed(); needed as usize];
            count = needed;
            rc = RmGetList(session, &mut needed, &mut count, info.as_mut_ptr(), &mut reasons);
            if rc != ERROR_SUCCESS {
                return Err(format!("the in-use check failed (error {rc})"));
            }
            let me = std::process::id();
            let mut out: Vec<Proc> = Vec::new();
            for p in info.iter().take(count as usize) {
                let pid = p.Process.dwProcessId;
                if pid == me || out.iter().any(|o| o.pid == pid) {
                    continue;
                }
                let n = &p.strAppName;
                let name = String::from_utf16_lossy(&n[..n.iter().position(|&c| c == 0).unwrap_or(n.len())]);
                // RM_APP_TYPE: 3 = service, 4 = explorer, 5 = console
                out.push(Proc { pid, name, service: p.ApplicationType == 3 });
            }
            Ok(out)
        })();
        RmEndSession(session);
        result
    }
}

/// End a process (like Task Manager's "End task": unsaved work in it is lost).
pub fn kill_process(pid: u32) -> Result<(), String> {
    if pid <= 4 || pid == std::process::id() {
        return Err("That process cannot be ended from here.".into());
    }
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE | 0x0010_0000, 0, pid); // 0x100000 = SYNCHRONIZE
        if h.is_null() {
            let e = GetLastError();
            return Err(if e == 5 { "Windows refused (access denied). Restart Totality as Administrator to end this one.".into() } else { format!("could not open the process (error {e})") });
        }
        let ok = TerminateProcess(h, 1) != 0;
        let e = GetLastError();
        if ok {
            // return only once it is really gone, so the next in-use check no longer lists it
            windows_sys::Win32::System::Threading::WaitForSingleObject(h, 3000);
        }
        CloseHandle(h);
        if ok {
            Ok(())
        } else {
            Err(format!("could not end the process (error {e})"))
        }
    }
}

// -- programs whose working folder is inside a folder --------------------------------------------------------
// The Restart Manager only knows open files. A terminal sitting in a folder (or a script run from it) has the
// folder as its current directory instead, which is what blocks deleting or renaming it. That path is read from
// each program's own process block, which Windows allows for programs of the same user.
use std::ffi::c_void;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

#[repr(C)]
struct Pbi {
    exit_status: isize,
    peb: *mut c_void,
    affinity: usize,
    priority: isize,
    pid: usize,
    parent: usize,
}

type NtQueryFn = unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;

unsafe fn read<T: Copy + Default>(h: HANDLE, addr: usize) -> Option<T> {
    let mut v = T::default();
    let mut got = 0usize;
    (ReadProcessMemory(h, addr as *const c_void, &mut v as *mut T as *mut c_void, std::mem::size_of::<T>(), &mut got) != 0 && got == std::mem::size_of::<T>()).then_some(v)
}

/// The current directory of one process (64-bit processes of this user; `None` otherwise).
unsafe fn current_dir(pid: u32, nt: NtQueryFn) -> Option<String> {
    let h = OpenProcess(0x0400 | 0x0010, 0, pid); // PROCESS_QUERY_INFORMATION | PROCESS_VM_READ
    if h.is_null() {
        return None;
    }
    let out = (|| {
        let mut pbi: Pbi = std::mem::zeroed();
        if nt(h, 0, &mut pbi as *mut Pbi as *mut c_void, std::mem::size_of::<Pbi>() as u32, std::ptr::null_mut()) < 0 || pbi.peb.is_null() {
            return None;
        }
        let params: u64 = read(h, pbi.peb as usize + 0x20)?; // PEB.ProcessParameters
        let len: u16 = read(h, params as usize + 0x38)?; // CurrentDirectory.DosPath.Length (bytes)
        let buf: u64 = read(h, params as usize + 0x40)?; // ... .Buffer
        if len == 0 || len > 2 * 1024 || buf == 0 {
            return None;
        }
        let mut chars = vec![0u16; len as usize / 2];
        let mut got = 0usize;
        if ReadProcessMemory(h, buf as *const c_void, chars.as_mut_ptr() as *mut c_void, len as usize, &mut got) == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&chars))
    })();
    CloseHandle(h);
    out
}

fn norm(p: &str) -> String {
    p.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// Programs whose current directory is one of `dirs` or somewhere inside one.
pub fn processes_in_folders(dirs: &[PathBuf]) -> Vec<Proc> {
    if dirs.is_empty() {
        return Vec::new();
    }
    let roots: Vec<String> = dirs.iter().map(|d| norm(&d.to_string_lossy())).collect();
    let mut out = Vec::new();
    unsafe {
        let ntdll: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
        let m = GetModuleHandleW(ntdll.as_ptr());
        let Some(f) = GetProcAddress(m, b"NtQueryInformationProcess\0".as_ptr()) else { return out };
        let nt: NtQueryFn = std::mem::transmute(f);
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap as isize == -1 {
            return out;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let me = std::process::id();
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            let pid = e.th32ProcessID;
            if pid > 4 && pid != me {
                if let Some(cwd) = current_dir(pid, nt) {
                    let c = norm(&cwd);
                    if roots.iter().any(|r| c == *r || c.starts_with(&format!("{r}\\"))) {
                        let n = &e.szExeFile;
                        let exe = String::from_utf16_lossy(&n[..n.iter().position(|&c| c == 0).unwrap_or(n.len())]);
                        let name = exe.strip_suffix(".exe").unwrap_or(&exe).to_string();
                        out.push(Proc { pid, name: format!("{name} (working in this folder)"), service: false });
                    }
                }
            }
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    out
}

/// Windows' classic path limit, the ending NUL included. The Recycle Bin cannot hold anything longer, and asked to
/// recycle it anyway Windows deletes it for good and reports success.
const MAX_PATH: usize = 260;

/// Is this path, or anything inside it, too long for the Recycle Bin? Links are not followed.
fn too_long_for_bin(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let long = |p: &Path| p.as_os_str().encode_wide().count() >= MAX_PATH;
    let mut stack = vec![path.to_path_buf()];
    if long(path) {
        return true;
    }
    while let Some(p) = stack.pop() {
        if !std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&p) else { continue };
        for e in entries.flatten() {
            let child = e.path();
            if long(&child) {
                return true;
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(child);
            }
        }
    }
    false
}

/// The names of the programs holding `path`, or something inside it (a big folder is only sampled).
fn holders(path: &Path) -> Vec<String> {
    let (mut files, mut stack, mut seen) = (Vec::new(), vec![path.to_path_buf()], 0);
    while let Some(p) = stack.pop() {
        seen += 1;
        if files.len() >= 150 || seen > 4000 {
            break;
        }
        match std::fs::symlink_metadata(&p) {
            Ok(m) if m.is_dir() => stack.extend(std::fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path())),
            Ok(_) => files.push(p),
            Err(_) => {}
        }
    }
    let mut users = processes_using(&files).unwrap_or_default();
    if path.is_dir() {
        users.extend(processes_in_folders(&[path.to_path_buf()]));
    }
    let mut names: Vec<String> = users.into_iter().map(|u| u.name).collect();
    names.sort();
    names.dedup();
    names.truncate(3);
    names
}

/// Move one item to the Recycle Bin; the error is the reason alone. An item that is already gone counts as done.
fn recycle_one(path: &PathBuf) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW};
    let gone = || matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    if gone() {
        return Ok(());
    }
    if too_long_for_bin(path) {
        return Err("its path, or one inside it, is over 259 characters, so Windows would delete it for good instead. Shorten the names first".into());
    }
    // pFrom is a list of NUL-terminated paths ending with an extra NUL
    let mut from = wide(path);
    from.push(0);
    let (rc, aborted) = unsafe {
        let mut op: SHFILEOPSTRUCTW = std::mem::zeroed();
        op.wFunc = FO_DELETE;
        op.pFrom = from.as_ptr();
        op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16;
        let rc = SHFileOperationW(&mut op);
        (rc, op.fAnyOperationsAborted != 0)
    };
    if (rc == 0 && !aborted) || gone() {
        return Ok(());
    }
    let users = holders(path);
    if !users.is_empty() {
        return Err(format!("it is in use by {}", users.join(", ")));
    }
    Err(match rc {
        0 => "Windows stopped the delete".into(),
        0x20 => "another program is using it".into(),
        0x78 => "access is denied".into(),
        0x7c => format!("a file in it may be open (Windows error {rc:#x})"),
        _ => format!("Windows error {rc:#x}"),
    })
}

/// Move items to the Recycle Bin (permanent only where Windows has no bin for the drive). One that fails does not
/// stop the others; the error names it and says why.
pub fn recycle(paths: &[PathBuf]) -> Result<(), String> {
    let mut failed = Vec::new();
    for p in paths {
        if let Err(why) = recycle_one(p) {
            let name = p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned();
            failed.push(format!("Could not delete “{name}”: {why}."));
        }
    }
    let Some(first) = failed.first() else { return Ok(()) };
    if paths.len() == 1 {
        return Err(first.clone());
    }
    let more = if failed.len() > 1 { format!(" And {} more.", failed.len() - 1) } else { String::new() };
    Err(format!("Deleted {} of {}. {first}{more}", paths.len() - failed.len(), paths.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("totality-test-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn file(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, "x").unwrap();
        p
    }

    #[test]
    fn one_failure_does_not_stop_the_others() {
        let d = scratch("recycle");
        let (a, held, gone, c) = (file(&d, "a.txt"), file(&d, "held.txt"), d.join("gone.txt"), file(&d, "c.txt"));
        // read and write sharing only: nobody may delete it while this is open
        let open = std::fs::OpenOptions::new().read(true).share_mode(3).open(&held).unwrap();
        let err = recycle(&[a.clone(), held.clone(), gone, c.clone()]).unwrap_err();
        assert!(err.starts_with("Deleted 3 of 4. Could not delete “held.txt”"), "{err}");
        assert!(!a.exists() && !c.exists() && held.exists());
        drop(open);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn what_the_bin_cannot_hold_is_left_alone() {
        let d = scratch("long");
        let top = d.join("n".repeat(90));
        let deep = top.join("n".repeat(90)).join("n".repeat(90));
        std::fs::create_dir_all(&deep).unwrap();
        let long = file(&deep, "long.txt");
        for p in [&long, &top] {
            let err = recycle(std::slice::from_ref(p)).unwrap_err();
            assert!(err.contains("over 259 characters"), "{err}");
        }
        assert!(long.exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
