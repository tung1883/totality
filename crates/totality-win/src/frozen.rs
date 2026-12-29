//! Is a process frozen (every thread suspended), and ending one that is. WebView2's crash handler suspends a page process
//! while it writes a dump; when the handler itself dies halfway (the PC ran out of memory), nobody resumes the process:
//! it still exists, so no "process failed" event ever comes, but the page neither draws nor takes keys and clicks.
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32};
use windows_sys::Win32::System::Threading::{OpenProcess, OpenThread, TerminateProcess, PROCESS_TERMINATE, THREAD_QUERY_INFORMATION};

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationThread(thread: HANDLE, class: i32, info: *mut std::ffi::c_void, len: u32, ret: *mut u32) -> i32;
}

fn suspend_count(tid: u32) -> Option<u32> {
    const THREAD_SUSPEND_COUNT: i32 = 35; // Windows 8.1 and newer
    unsafe {
        let h = OpenThread(THREAD_QUERY_INFORMATION, 0, tid);
        if h.is_null() {
            return None;
        }
        let mut n = 0u32;
        let st = NtQueryInformationThread(h, THREAD_SUSPEND_COUNT, (&mut n as *mut u32).cast(), 4, std::ptr::null_mut());
        CloseHandle(h);
        (st >= 0).then_some(n)
    }
}

/// Those of `pids` that have threads, all of them suspended. A thread that cannot be asked counts as running, so a
/// process is only called frozen when that is certain.
pub fn frozen_processes(pids: &[u32]) -> Vec<u32> {
    let mut threads: Vec<(u32, u32)> = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap.is_null() || snap == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut ok = Thread32First(snap, &mut e) != 0;
        while ok {
            if pids.contains(&e.th32OwnerProcessID) {
                threads.push((e.th32OwnerProcessID, e.th32ThreadID));
            }
            ok = Thread32Next(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    pids.iter()
        .copied()
        .filter(|&pid| {
            let mut own = threads.iter().filter(|t| t.0 == pid).peekable();
            own.peek().is_some() && own.all(|t| suspend_count(t.1).is_some_and(|n| n > 0))
        })
        .collect()
}

/// End a process at once (works on a frozen one too). True when Windows accepted it.
pub fn end_process(pid: u32) -> bool {
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if h.is_null() {
            return false;
        }
        let ok = TerminateProcess(h, 1) != 0;
        CloseHandle(h);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    fn child(flags: u32) -> std::process::Child {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("ping").args(["-n", "30", "127.0.0.1"]).stdout(Stdio::null()).creation_flags(CREATE_NO_WINDOW | flags).spawn().unwrap()
    }

    #[test]
    fn only_a_suspended_process_is_frozen_and_it_can_be_ended() {
        const CREATE_SUSPENDED: u32 = 0x4;
        let (mut stuck, mut fine) = (child(CREATE_SUSPENDED), child(0));
        let found = frozen_processes(&[stuck.id(), fine.id(), std::process::id()]);
        let ended = end_process(stuck.id());
        let _ = fine.kill();
        let _ = fine.wait();
        assert_eq!(found, [stuck.id()]);
        assert!(ended);
        assert_eq!(stuck.wait().unwrap().code(), Some(1));
        assert!(frozen_processes(&[stuck.id()]).is_empty(), "a process that is gone is not frozen");
    }
}
