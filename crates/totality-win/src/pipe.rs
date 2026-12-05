//! A small local request/response server on a named pipe, and its client.
//!
//! Framing: one request per connection, as one line of text ending in `\n` (at most [`MAX_REQUEST`] bytes); the answer
//! is one line ending in `\n`. A byte-mode pipe with line framing is read the same way by every client, including
//! `open(r"\\.\pipe\name", "r+b", buffering=0)` in Python, which message-mode pipes would break for long answers.
//!
//! Safety: the pipe's security descriptor lets only the current user in (`D:(A;;GA;;;<user SID>)`), remote clients are
//! rejected by the pipe itself, every read and write has a timeout, and at most 8 clients are served at once.
use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW};
use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcessToken, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

pub const MAX_REQUEST: usize = 64 * 1024;
const MAX_CLIENTS: usize = 8;
const IO_TIMEOUT_MS: u32 = 5000;

/// Answers one request line (without the `\n`); the returned bytes are sent back followed by `\n`.
pub type Handler = Arc<dyn Fn(&[u8]) -> Vec<u8> + Send + Sync>;

struct Raw(HANDLE);
// SAFETY: Win32 handles may be used from any thread.
unsafe impl Send for Raw {}
unsafe impl Sync for Raw {}

pub struct PipeServer {
    stop: Raw,
    thread: Option<JoinHandle<()>>,
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        unsafe { SetEvent(self.stop.0) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        unsafe { CloseHandle(self.stop.0) };
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `S-1-5-21-...` of the user running this process.
fn current_user_sid() -> io::Result<String> {
    unsafe {
        let mut tok: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut need = 0u32;
        GetTokenInformation(tok, TokenUser, std::ptr::null_mut(), 0, &mut need);
        let mut buf = vec![0u8; need as usize];
        let ok = GetTokenInformation(tok, TokenUser, buf.as_mut_ptr() as *mut c_void, need, &mut need);
        CloseHandle(tok);
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut s) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut n = 0;
        while *s.add(n) != 0 {
            n += 1;
        }
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s as *mut c_void);
        Ok(out)
    }
}

/// Wait for an overlapped read or write that was started and may be pending; cancel it on timeout.
unsafe fn finish(h: HANDLE, ov: &mut OVERLAPPED, started: bool) -> io::Result<u32> {
    if !started && GetLastError() != ERROR_IO_PENDING {
        return Err(io::Error::last_os_error());
    }
    if WaitForSingleObject(ov.hEvent, IO_TIMEOUT_MS) != WAIT_OBJECT_0 {
        CancelIoEx(h, ov);
        let mut n = 0;
        GetOverlappedResult(h, ov, &mut n, 1); // the buffer must stay alive until Windows is done with it
        return Err(io::Error::new(io::ErrorKind::TimedOut, "pipe timeout"));
    }
    let mut n = 0u32;
    if GetOverlappedResult(h, ov, &mut n, 0) == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(n)
}

/// Read up to the first `\n`. `Ok(None)` when the request is longer than the limit.
fn read_line(h: HANDLE, ev: HANDLE) -> io::Result<Option<Vec<u8>>> {
    let mut line: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = ev;
        unsafe { ResetEvent(ev) };
        let started = unsafe { ReadFile(h, buf.as_mut_ptr(), buf.len() as u32, std::ptr::null_mut(), &mut ov) } != 0;
        let n = unsafe { finish(h, &mut ov, started) }? as usize;
        if n == 0 {
            return Ok(Some(line)); // the client closed without a newline: take what came
        }
        if let Some(p) = buf[..n].iter().position(|&b| b == b'\n') {
            line.extend_from_slice(&buf[..p]);
            return Ok((line.len() <= MAX_REQUEST).then_some(line));
        }
        line.extend_from_slice(&buf[..n]);
        if line.len() > MAX_REQUEST {
            return Ok(None);
        }
    }
}

fn write_all(h: HANDLE, ev: HANDLE, data: &[u8]) -> io::Result<()> {
    let mut off = 0;
    while off < data.len() {
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = ev;
        unsafe { ResetEvent(ev) };
        let chunk = &data[off..data.len().min(off + 64 * 1024)];
        let started = unsafe { WriteFile(h, chunk.as_ptr(), chunk.len() as u32, std::ptr::null_mut(), &mut ov) } != 0;
        off += unsafe { finish(h, &mut ov, started) }? as usize;
    }
    Ok(())
}

fn serve_client(pipe: Raw, handler: Handler) {
    let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if !ev.is_null() {
        let answer = match read_line(pipe.0, ev) {
            Ok(Some(req)) => Some(handler(&req)),
            Ok(None) => Some(br#"{"ok":false,"error":"request too large (limit 64 KB)"}"#.to_vec()),
            Err(_) => None,
        };
        if let Some(mut a) = answer {
            a.push(b'\n');
            if write_all(pipe.0, ev, &a).is_ok() {
                // DisconnectNamedPipe throws away answer bytes the client has not read yet. Wait until the client closes its
                // end (it does so right after reading the line); a client that never does is dropped after the timeout.
                let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
                ov.hEvent = ev;
                unsafe { ResetEvent(ev) };
                let mut b = [0u8; 1];
                let started = unsafe { ReadFile(pipe.0, b.as_mut_ptr(), 1, std::ptr::null_mut(), &mut ov) } != 0;
                let _ = unsafe { finish(pipe.0, &mut ov, started) };
            }
        }
        unsafe { CloseHandle(ev) };
    }
    unsafe {
        DisconnectNamedPipe(pipe.0);
        CloseHandle(pipe.0);
    }
}

/// Start serving `\\.\pipe\<name>`. Fails if another process already owns the name.
pub fn serve(name: &str, handler: Handler) -> io::Result<PipeServer> {
    let path = wide(&format!(r"\\.\pipe\{name}"));
    let sddl = wide(&format!("D:(A;;GA;;;{})", current_user_sid()?));
    let mut sd: *mut c_void = std::ptr::null_mut();
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut sd, std::ptr::null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let sd_addr = sd as usize; // a raw pointer is not Send; the descriptor lives until the server thread ends
    let create = move |first: bool| -> io::Result<HANDLE> {
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd_addr as *mut c_void, bInheritHandle: 0 };
        let open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
        let h = unsafe { CreateNamedPipeW(path.as_ptr(), open_mode, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, MAX_CLIENTS as u32, 64 * 1024, 64 * 1024, 0, &sa) };
        if h == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(h)
        }
    };
    let first = match create(true) {
        Ok(h) => h,
        Err(e) => {
            unsafe { LocalFree(sd) };
            return Err(e);
        }
    };
    let stop = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    let (first, stop_t) = (Raw(first), Raw(stop));
    let thread = std::thread::spawn(move || {
        let (mut next, stop) = (Some(first), stop_t);
        let active = Arc::new(AtomicUsize::new(0));
        let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        'accept: loop {
            // With every place taken no further one is offered: a client then finds the pipe busy and tries again.
            // Accepting it only to disconnect it would fail its request.
            while active.load(Ordering::SeqCst) >= MAX_CLIENTS - 1 {
                if unsafe { WaitForSingleObject(stop.0, 5) } == WAIT_OBJECT_0 {
                    if let Some(unused) = next.take() {
                        unsafe { CloseHandle(unused.0) };
                    }
                    break 'accept;
                }
            }
            let pipe = match next.take() {
                Some(p) => p,
                None => match create(false) {
                    Ok(h) => Raw(h),
                    Err(_) => {
                        // all instances busy (8 clients at once), or a transient failure: wait a moment, unless asked to stop
                        if unsafe { WaitForSingleObject(stop.0, 50) } == WAIT_OBJECT_0 {
                            break 'accept;
                        }
                        continue;
                    }
                },
            };
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = ev;
            unsafe { ResetEvent(ev) };
            let connected = unsafe { ConnectNamedPipe(pipe.0, &mut ov) } != 0;
            let err = unsafe { GetLastError() };
            if !connected && err != ERROR_IO_PENDING && err != ERROR_PIPE_CONNECTED {
                unsafe { CloseHandle(pipe.0) };
                continue;
            }
            if !connected && err == ERROR_IO_PENDING {
                let r = unsafe { WaitForMultipleObjects(2, [ev, stop.0].as_ptr(), 0, INFINITE) };
                if r != WAIT_OBJECT_0 {
                    unsafe {
                        CancelIoEx(pipe.0, &ov);
                        let mut n = 0;
                        GetOverlappedResult(pipe.0, &ov, &mut n, 1);
                        CloseHandle(pipe.0);
                    }
                    break 'accept;
                }
            }
            active.fetch_add(1, Ordering::SeqCst);
            let (h, a) = (handler.clone(), active.clone());
            std::thread::spawn(move || {
                serve_client(pipe, h);
                a.fetch_sub(1, Ordering::SeqCst);
            });
        }
        unsafe {
            CloseHandle(ev);
            LocalFree(sd_addr as *mut c_void);
        }
    });
    Ok(PipeServer { stop: Raw(stop), thread: Some(thread) })
}

/// Send one request line to `\\.\pipe\<name>` and return the answer line. `NotFound` when nobody listens.
pub fn request(name: &str, line: &str) -> io::Result<String> {
    let path = format!(r"\\.\pipe\{name}");
    // a place frees up within the server's own time limit for a client
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(u64::from(IO_TIMEOUT_MS) + 1000);
    let mut f = {
        loop {
            match std::fs::OpenOptions::new().read(true).write(true).open(&path) {
                Ok(f) => break f,
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => return Err(e),
            }
        }
    };
    f.write_all(line.trim_end_matches('\n').as_bytes())?;
    f.write_all(b"\n")?;
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        if out.last() == Some(&b'\n') {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&out).trim_end().to_string())
}
