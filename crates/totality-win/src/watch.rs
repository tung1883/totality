//! Change notifications for a whole drive or folder tree (`ReadDirectoryChangesW`, no admin needed).
//!
//! One worker thread per watched root. Events are reported with paths relative to the root, `/`-separated.
//! The notification buffer can overflow when a burst is bigger than it (a `git checkout`, an unzip): that is
//! reported as [`Change::Overflow`] and the owner should rescan, because some events were lost.
use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::thread::JoinHandle;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_NOTIFY_ENUM_DIR, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, INFINITE};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Created(String),
    Removed(String),
    /// size or modification time changed (or the item was touched in some other way)
    Modified(String),
    Renamed(String, String),
    /// events were lost (buffer overflow): the watched tree has to be rescanned
    Overflow,
    /// the watch ended (volume gone, handle error)
    Lost,
}

struct Raw(HANDLE);
// SAFETY: Win32 handles may be used from any thread.
unsafe impl Send for Raw {}

/// Stops the watch when dropped.
pub struct Watcher {
    stop: Raw,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        unsafe { SetEvent(self.stop.0) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        unsafe { CloseHandle(self.stop.0) };
    }
}

/// Why the last watcher stopped or lost events (Win32 error, or 0 = buffer overflow with an empty answer). For the debug log.
pub static LAST_PROBLEM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

const FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;

/// Start watching `root` and everything below it; `sink` runs on the watcher thread, so keep it quick.
pub fn watch(root: &Path, sink: Box<dyn Fn(Change) + Send>) -> io::Result<Watcher> {
    start(root, true, sink)
}

/// Like [`watch`], for the items directly in `dir` only (what a folder view shows).
pub fn watch_flat(dir: &Path, sink: Box<dyn Fn(Change) + Send>) -> io::Result<Watcher> {
    start(dir, false, sink)
}

fn start(root: &Path, subtree: bool, sink: Box<dyn Fn(Change) + Send>) -> io::Result<Watcher> {
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let dir = unsafe {
        CreateFileW(wide.as_ptr(), FILE_LIST_DIRECTORY, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED, std::ptr::null_mut())
    };
    if dir == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let (stop, done) = unsafe { (CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()), CreateEventW(std::ptr::null(), 1, 0, std::ptr::null())) };
    if stop.is_null() || done.is_null() {
        unsafe { CloseHandle(dir) };
        return Err(io::Error::last_os_error());
    }
    // The watcher thread issues EVERY read, the first one included, and `watch` waits until it has: changes made
    // right after `watch` returns must not be lost (Windows keeps changes only once a read is pending on the handle),
    // and a read issued from the caller's thread would be cancelled (ERROR_OPERATION_ABORTED) as soon as that thread
    // exits, which on a quiet drive happens before the first event ever arrives.
    let st = Box::new(ReadState { buf: vec![0u32; 16 * 1024], ov: unsafe { std::mem::zeroed() }, subtree });
    let (dir, stop_t, done) = (Raw(dir), Raw(stop), Raw(done));
    let (tx, rx) = std::sync::mpsc::channel::<u32>();
    let thread = std::thread::spawn(move || {
        let (dir, stop, done) = (dir, stop_t, done);
        let mut st = st;
        let ok = issue(dir.0, done.0, &mut st);
        let _ = tx.send(if ok { 0 } else { unsafe { GetLastError() } });
        if ok {
            run(dir.0, stop.0, done.0, &*sink, st);
        }
        unsafe {
            CloseHandle(dir.0);
            CloseHandle(done.0);
        }
    });
    match rx.recv() {
        Ok(0) => Ok(Watcher { stop: Raw(stop), thread: Some(thread) }),
        other => {
            let _ = thread.join();
            unsafe { CloseHandle(stop) };
            Err(io::Error::from_raw_os_error(other.unwrap_or(0) as i32))
        }
    }
}

/// The buffer (64 KB, DWORD-aligned) and the overlapped record of one pending read. Heap allocated, so moving the
/// box to the watcher thread does not move what Windows writes into.
struct ReadState {
    buf: Vec<u32>,
    ov: OVERLAPPED,
    subtree: bool,
}

// SAFETY: the record holds an event handle and a buffer that only the watcher thread touches after the hand-over.
unsafe impl Send for ReadState {}

/// Start one overlapped `ReadDirectoryChangesW`; false when Windows refuses.
fn issue(dir: HANDLE, done: HANDLE, st: &mut ReadState) -> bool {
    unsafe { ResetEvent(done) };
    st.ov = unsafe { std::mem::zeroed() };
    st.ov.hEvent = done;
    unsafe { ReadDirectoryChangesW(dir, st.buf.as_mut_ptr() as *mut c_void, (st.buf.len() * 4) as u32, st.subtree.into(), FILTER, std::ptr::null_mut(), &mut st.ov, None) != 0 }
}

fn run(dir: HANDLE, stop: HANDLE, done: HANDLE, sink: &(dyn Fn(Change) + Send), mut st: Box<ReadState>) {
    let mut pending_old: Option<String> = None;
    let mut first = true;
    loop {
        // the first read was started by `watch`; every later one right after the previous answer was taken
        if !std::mem::take(&mut first) && !issue(dir, done, &mut st) {
            LAST_PROBLEM.store(unsafe { GetLastError() } | 0x1000_0000, std::sync::atomic::Ordering::Relaxed);
            sink(Change::Lost);
            return;
        }
        let ov = &mut st.ov;
        let r = unsafe { WaitForMultipleObjects(2, [done, stop].as_ptr(), 0, INFINITE) };
        if r != WAIT_OBJECT_0 {
            // asked to stop (or the wait failed): cancel the pending read and wait until Windows is done with `ov` and `buf`
            unsafe {
                CancelIoEx(dir, ov);
                let mut n = 0;
                GetOverlappedResult(dir, ov, &mut n, 1);
            }
            return;
        }
        let mut n = 0u32;
        if unsafe { GetOverlappedResult(dir, ov, &mut n, 0) } == 0 {
            let e = unsafe { GetLastError() };
            LAST_PROBLEM.store(e | 0x2000_0000, std::sync::atomic::Ordering::Relaxed);
            if e == ERROR_NOTIFY_ENUM_DIR {
                sink(Change::Overflow);
                continue;
            }
            sink(Change::Lost);
            return;
        }
        if n == 0 {
            LAST_PROBLEM.store(0x3000_0000, std::sync::atomic::Ordering::Relaxed);
            sink(Change::Overflow); // more changes than the buffer holds
            continue;
        }
        parse(&st.buf, n as usize, &mut pending_old, sink);
    }
}

/// Walk the FILE_NOTIFY_INFORMATION chain: `{NextEntryOffset u32, Action u32, FileNameLength u32, FileName u16[]}`.
fn parse(buf: &[u32], len: usize, pending_old: &mut Option<String>, sink: &(dyn Fn(Change) + Send)) {
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, len) };
    let u32_at = |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    let mut off = 0usize;
    while off + 12 <= bytes.len() {
        let (next, action, nlen) = (u32_at(off) as usize, u32_at(off + 4), u32_at(off + 8) as usize);
        let end = off + 12 + nlen;
        if end > bytes.len() {
            break;
        }
        let units: Vec<u16> = bytes[off + 12..end].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let name = String::from_utf16_lossy(&units).replace('\\', "/");
        match action {
            1 => sink(Change::Created(name)),
            2 => sink(Change::Removed(name)),
            3 => sink(Change::Modified(name)),
            4 => *pending_old = Some(name),
            5 => match pending_old.take() {
                Some(old) => sink(Change::Renamed(old, name)),
                None => sink(Change::Created(name)),
            },
            _ => {}
        }
        if next == 0 {
            break;
        }
        off += next;
    }
    // a rename whose "new name" record is in the next buffer: the old name is a removal as far as we can tell
    if let Some(old) = pending_old.take() {
        sink(Change::Removed(old));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn collect(rx: &mpsc::Receiver<Change>, quiet: Duration) -> Vec<Change> {
        let mut v = Vec::new();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            match rx.recv_timeout(quiet) {
                Ok(c) => v.push(c),
                Err(_) => break,
            }
        }
        v
    }

    /// The index scan starts the watch on a worker thread that ends long before a quiet drive sees its first change:
    /// the pending read must survive that thread (it used to be aborted, which looked like "events lost").
    #[test]
    fn watch_started_on_a_short_lived_thread_keeps_working() {
        let root = std::env::temp_dir().join(format!("totality-watch-thread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let r2 = root.clone();
        let w = std::thread::spawn(move || {
            watch(&r2, Box::new(move |c| {
                let _ = tx.lock().unwrap().send(c);
            }))
            .unwrap()
        })
        .join()
        .unwrap();
        std::thread::sleep(Duration::from_millis(600)); // nothing happens: no Lost, no Overflow
        std::fs::write(root.join("late.txt"), b"x").unwrap();
        let got = collect(&rx, Duration::from_millis(500));
        assert!(got.iter().any(|c| matches!(c, Change::Created(p) if p == "late.txt")), "{got:?}");
        assert!(!got.iter().any(|c| matches!(c, Change::Lost | Change::Overflow)), "{got:?}");
        drop(w);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reports_create_modify_rename_remove_and_nested_paths() {
        let root = std::env::temp_dir().join(format!("totality-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let w = watch(&root, Box::new(move |c| {
            let _ = tx.lock().unwrap().send(c);
        }))
        .unwrap();

        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.txt"), b"1").unwrap();
        let got = collect(&rx, Duration::from_millis(600));
        assert!(got.contains(&Change::Created("sub".into())), "{got:?}");
        assert!(got.contains(&Change::Created("sub/a.txt".into())), "{got:?}");

        std::fs::rename(root.join("sub/a.txt"), root.join("sub/b.txt")).unwrap();
        let got = collect(&rx, Duration::from_millis(600));
        assert!(got.contains(&Change::Renamed("sub/a.txt".into(), "sub/b.txt".into())), "{got:?}");

        std::fs::write(root.join("sub/b.txt"), b"longer content").unwrap();
        let got = collect(&rx, Duration::from_millis(600));
        assert!(got.iter().any(|c| *c == Change::Modified("sub/b.txt".into())), "{got:?}");

        std::fs::remove_file(root.join("sub/b.txt")).unwrap();
        std::fs::remove_dir(root.join("sub")).unwrap();
        let got = collect(&rx, Duration::from_millis(600));
        assert!(got.contains(&Change::Removed("sub/b.txt".into())), "{got:?}");
        assert!(got.contains(&Change::Removed("sub".into())), "{got:?}");

        // dropping the watcher ends the thread and releases the folder
        drop(w);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unknown_folder_is_an_error() {
        assert!(watch(Path::new(r"C:\definitely\not\here-block"), Box::new(|_| {})).is_err());
    }
}
