//! Windows-only raw disk access (port of block_winraw.py). Talks to Windows APIs directly: no PowerShell,
//! no console windows.
//!
//! Safety rules baked in: query calls open handles with access 0; the only handle ever opened for writing
//! is the one the caller explicitly asks for through [`RawDevice::open`] with `writable = true`.
#![cfg(windows)]

pub mod assoc;
pub mod autostart;
pub mod frozen;
pub mod launcher;
pub mod hotkey_capture;
pub mod sound;
pub mod locks;
pub mod ntfs;
pub mod pipe;
pub mod places;
pub mod actions;
pub mod settings_index;
pub mod shell;
pub mod userchoice;
pub mod walk;
pub mod watch;

use totality_core::device::BlockDevice;
use totality_core::{Error, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumePathNamesForVolumeNameW,
    FILE_FLAG_NO_BUFFERING, FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405C;
const IOCTL_DISK_GET_DRIVE_LAYOUT_EX: u32 = 0x0007_0050;
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const FSCTL_LOCK_VOLUME: u32 = 0x0009_0018;
const FSCTL_UNLOCK_VOLUME: u32 = 0x0009_001C;
const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

/// GPT partition type of APFS containers.
const APFS_GPT_TYPE: [u8; 16] = [0xEF, 0x57, 0x34, 0x7C, 0x00, 0x00, 0xAA, 0x11, 0xAA, 0x11, 0x00, 0x30, 0x65, 0x43, 0xEC, 0xAC];

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

fn open_handle(path: &str, access: u32) -> std::result::Result<Handle, u32> {
    let w = wide(path);
    let h = unsafe {
        CreateFileW(w.as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
    };
    if h == INVALID_HANDLE_VALUE {
        Err(unsafe { GetLastError() })
    } else {
        Ok(Handle(h))
    }
}

fn ioctl(h: HANDLE, code: u32, input: Option<&[u8]>, out: &mut [u8]) -> std::result::Result<u32, u32> {
    let mut ret = 0u32;
    let (ip, il) = input.map_or((std::ptr::null(), 0), |b| (b.as_ptr().cast(), b.len() as u32));
    let ok = unsafe { DeviceIoControl(h, code, ip, il, out.as_mut_ptr().cast(), out.len() as u32, &mut ret, std::ptr::null_mut()) };
    if ok == 0 {
        Err(unsafe { GetLastError() })
    } else {
        Ok(ret)
    }
}

fn ioctl_nodata(h: HANDLE, code: u32) -> std::result::Result<(), u32> {
    let mut ret = 0u32;
    let ok = unsafe { DeviceIoControl(h, code, std::ptr::null(), 0, std::ptr::null_mut(), 0, &mut ret, std::ptr::null_mut()) };
    if ok == 0 {
        Err(unsafe { GetLastError() })
    } else {
        Ok(())
    }
}

fn u32at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn i64at(b: &[u8], o: usize) -> i64 {
    i64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

// -- elevation ---------------------------------------------------------------------------------------
pub fn is_admin() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

/// Relaunch this executable elevated (UAC prompt) with `args`. The caller should exit afterwards.
pub fn relaunch_elevated(args: &[String]) -> Result<()> {
    let exe = std::env::current_exe()?;
    let all_args: Vec<String> = std::iter::once("--relaunch".to_string()).chain(args.iter().cloned()).collect();
    let quoted: Vec<String> = all_args.iter().map(|a| format!("\"{}\"", a.replace('"', "\\\""))).collect();
    let (verb, file, params) = (wide("runas"), wide(&exe.to_string_lossy()), wide(&quoted.join(" ")));
    let r = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            std::ptr::null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    if (r as isize) <= 32 {
        return Err(Error::NeedsAdmin("Administrator permission was not granted.".into()));
    }
    Ok(())
}

// -- disk enumeration ----------------------------------------------------------------------------------
#[derive(Clone, Debug)]
pub struct PartitionInfo {
    pub number: u32,
    pub offset: u64,
    pub length: u64,
    /// GPT only: the partition type is APFS.
    pub gpt_apfs: bool,
}

#[derive(Clone, Debug)]
pub struct DiskInfo {
    pub number: u32,
    pub name: String,
    pub size: u64,
    pub bus_type: u32,
    pub usb: bool,
    pub partitions: Vec<PartitionInfo>,
}

fn cstr_at(b: &[u8], off: u32) -> String {
    if off == 0 || off as usize >= b.len() {
        return String::new();
    }
    let s = &b[off as usize..];
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf8_lossy(&s[..end]).trim().to_string()
}

/// Read-only facts about `\\.\PhysicalDriveN`, or None if there is no such disk. Needs no admin rights
/// for name/size; the partition list may be empty without them.
pub fn disk_info(number: u32) -> Option<DiskInfo> {
    let h = open_handle(&format!(r"\\.\PhysicalDrive{number}"), 0).ok()?;
    // StorageDeviceProperty, PropertyStandardQuery
    let q = [0u8; 12];
    let mut buf = vec![0u8; 1024];
    let (mut name, mut bus_type) = (String::new(), 0);
    if ioctl(h.0, IOCTL_STORAGE_QUERY_PROPERTY, Some(&q), &mut buf).is_ok() {
        // STORAGE_DEVICE_DESCRIPTOR: VendorIdOffset@12 ProductIdOffset@16 BusType@28
        let (vendor, product) = (cstr_at(&buf, u32at(&buf, 12)), cstr_at(&buf, u32at(&buf, 16)));
        bus_type = u32at(&buf, 28);
        name = format!("{vendor} {product}").trim().to_string();
    }
    let mut len = [0u8; 8];
    let mut size = if ioctl(h.0, IOCTL_DISK_GET_LENGTH_INFO, None, &mut len).is_ok() { i64::from_le_bytes(len) as u64 } else { 0 };
    if size == 0 {
        // the length query needs read access; the geometry query does not
        let mut geo = vec![0u8; 256];
        if ioctl(h.0, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None, &mut geo).is_ok() {
            size = i64at(&geo, 24) as u64;
        }
    }
    let mut lay = vec![0u8; 64 * 1024];
    let mut partitions = Vec::new();
    if let Ok(n) = ioctl(h.0, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, None, &mut lay) {
        let n = n as usize;
        let style = u32at(&lay, 0);
        let count = u32at(&lay, 4) as usize;
        for i in 0..count {
            let o = 48 + 144 * i;
            if o + 144 > n {
                break;
            }
            let length = i64at(&lay, o + 16) as u64;
            if length == 0 {
                continue;
            }
            partitions.push(PartitionInfo {
                number: u32at(&lay, o + 24),
                offset: i64at(&lay, o + 8) as u64,
                length,
                gpt_apfs: style == 1 && lay[o + 32..o + 48] == APFS_GPT_TYPE,
            });
        }
    }
    Some(DiskInfo { number, name, size, bus_type, usb: bus_type == 7, partitions })
}

/// Every physical disk Windows knows about (0..64).
pub fn list_disks() -> Vec<DiskInfo> {
    (0..64).filter_map(disk_info).collect()
}

/// (offset, size) of a partition.
pub fn partition_info(disk: u32, partition: u32) -> Result<(u64, u64)> {
    let d = disk_info(disk).ok_or_else(|| Error::apfs(format!("disk {disk} not found")))?;
    d.partitions
        .iter()
        .find(|p| p.number == partition)
        .map(|p| (p.offset, p.length))
        .ok_or_else(|| Error::apfs(format!("disk {disk} has no partition {partition} (or the partition table needs administrator rights to read)")))
}

/// Access paths of the volume(s) living on a partition: drive-letter roots (`E:\`) and GUID paths.
pub fn volume_paths(disk: u32, offset: u64) -> Vec<String> {
    let mut out = Vec::new();
    let mut name = [0u16; 260];
    let find = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if find == INVALID_HANDLE_VALUE {
        return out;
    }
    loop {
        let len = name.iter().position(|&c| c == 0).unwrap_or(0);
        let guid = String::from_utf16_lossy(&name[..len]); // \\?\Volume{...}\
        if let Ok(h) = open_handle(guid.trim_end_matches('\\'), 0) {
            let mut ext = vec![0u8; 512];
            if ioctl(h.0, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, None, &mut ext).is_ok() {
                let n = u32at(&ext, 0) as usize;
                for i in 0..n.min(8) {
                    let o = 8 + 24 * i;
                    if u32at(&ext, o) == disk && i64at(&ext, o + 8) as u64 == offset {
                        let mut paths = [0u16; 1024];
                        let mut ret = 0u32;
                        let w = wide(&guid);
                        if unsafe { GetVolumePathNamesForVolumeNameW(w.as_ptr(), paths.as_mut_ptr(), paths.len() as u32, &mut ret) } != 0 {
                            for p in paths[..ret as usize].split(|&c| c == 0).filter(|s| !s.is_empty()) {
                                out.push(String::from_utf16_lossy(p));
                            }
                        }
                        out.push(guid.clone());
                    }
                }
            }
        }
        if unsafe { FindNextVolumeW(find, name.as_mut_ptr(), name.len() as u32) } == 0 {
            break;
        }
    }
    unsafe { FindVolumeClose(find) };
    out
}

// -- volume lock --------------------------------------------------------------------------------------
/// Locks and dismounts the partition's volume so raw writes are allowed; unlocks on drop.
pub struct VolumeLock {
    handles: Vec<Handle>,
}

impl VolumeLock {
    pub fn new(paths: &[String]) -> Result<Self> {
        // A volume is listed under its drive letter and its GUID path: they are the same volume, and a
        // second handle to a volume we already locked is refused, so open it exactly once.
        let letter = paths.iter().find(|p| p.len() >= 2 && p.as_bytes()[1] == b':').map(|p| format!(r"\\.\{}", &p[..2]));
        let guid = paths.iter().find(|p| p.starts_with(r"\\?\Volume")).map(|p| p.trim_end_matches('\\').to_string());
        let mut lock = VolumeLock { handles: Vec::new() };
        if let Some(dev) = letter.or(guid) {
            let h = open_handle(&dev, GENERIC_READ | GENERIC_WRITE)
                .map_err(|e| Error::apfs(format!("cannot open volume {dev}: error {e}")))?;
            if ioctl_nodata(h.0, FSCTL_LOCK_VOLUME).is_err() || ioctl_nodata(h.0, FSCTL_DISMOUNT_VOLUME).is_err() {
                return Err(Error::DiskBusy(
                    "Windows would not release the disk (another program is using it). Close Explorer windows or other tools that show it, then retry.".into(),
                ));
            }
            lock.handles.push(h);
        }
        Ok(lock)
    }
}

impl Drop for VolumeLock {
    fn drop(&mut self) {
        for h in &self.handles {
            let _ = ioctl_nodata(h.0, FSCTL_UNLOCK_VOLUME);
        }
    }
}

// -- raw device ---------------------------------------------------------------------------------------
/// A partition of a physical disk as a [`BlockDevice`]. Unbuffered I/O needs sector-aligned memory, so
/// transfers go through an aligned bounce buffer.
pub struct RawDevice {
    f: File,
    offset: u64,
    size: u64,
    bs: u32,
    sector: u32,
    writable: bool,
    scratch: Vec<u8>,
    _lock: Option<VolumeLock>,
}

const BOUNCE: usize = 1 << 20;

impl RawDevice {
    /// Open partition `partition` of `\\.\PhysicalDrive{disk}`. Needs an elevated process. A writable
    /// open first takes the volume away from Windows (lock + dismount).
    pub fn open(disk: u32, partition: u32, writable: bool) -> Result<Self> {
        if !is_admin() {
            return Err(Error::NeedsAdmin("Raw disk access needs administrator rights.".into()));
        }
        let (offset, size) = partition_info(disk, partition)?;
        let lock = if writable { Some(VolumeLock::new(&volume_paths(disk, offset))?) } else { None };
        let mut opts = OpenOptions::new();
        opts.read(true).write(writable).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH);
        let f = opts.open(format!(r"\\.\PhysicalDrive{disk}")).map_err(|e| match e.raw_os_error() {
            Some(5) => Error::DiskBusy("Windows refused access to the disk (is another program using it?)".into()),
            _ => e.into(),
        })?;
        let mut geo = vec![0u8; 256];
        let sector = if ioctl(f.as_raw_handle() as HANDLE, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None, &mut geo).is_ok() {
            u32at(&geo, 20).max(512) // DISK_GEOMETRY.BytesPerSector
        } else {
            512
        };
        let scratch = vec![0u8; BOUNCE + 4096];
        Ok(RawDevice { f, offset, size, bs: 4096, sector, writable, scratch, _lock: lock })
    }

    pub fn sector_size(&self) -> u32 {
        self.sector
    }
}

/// Start of the 4096-aligned window inside the bounce buffer.
fn align_pad(scratch: &[u8]) -> usize {
    (4096 - scratch.as_ptr() as usize % 4096) % 4096
}

impl BlockDevice for RawDevice {
    fn block_size(&self) -> u32 {
        self.bs
    }
    fn set_block_size(&mut self, bs: u32) {
        self.bs = bs;
    }
    fn len_blocks(&self) -> u64 {
        self.size / self.bs as u64
    }
    fn writable(&self) -> bool {
        self.writable
    }

    fn read(&mut self, bno: u64, buf: &mut [u8]) -> Result<()> {
        let mut pos = self.offset + bno * self.bs as u64;
        let sector = self.sector as usize;
        let RawDevice { f, scratch, .. } = self;
        let pad = align_pad(scratch);
        for chunk in buf.chunks_mut(BOUNCE) {
            let n = chunk.len().next_multiple_of(sector);
            let tmp = &mut scratch[pad..pad + n];
            f.seek(SeekFrom::Start(pos))?;
            f.read_exact(tmp)?;
            chunk.copy_from_slice(&tmp[..chunk.len()]);
            pos += chunk.len() as u64;
        }
        Ok(())
    }

    fn write(&mut self, bno: u64, buf: &[u8]) -> Result<()> {
        if !self.writable {
            return Err(Error::apfs("device opened read-only"));
        }
        if buf.len() % self.sector as usize != 0 {
            return Err(Error::apfs("raw writes must be a multiple of the sector size"));
        }
        let mut pos = self.offset + bno * self.bs as u64;
        let RawDevice { f, scratch, .. } = self;
        let pad = align_pad(scratch);
        for chunk in buf.chunks(BOUNCE) {
            let tmp = &mut scratch[pad..pad + chunk.len()];
            tmp.copy_from_slice(chunk);
            f.seek(SeekFrom::Start(pos))?;
            f.write_all(tmp)?;
            pos += chunk.len() as u64;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if self.writable {
            totality_core::device::sync(&self.f)?;
        }
        Ok(())
    }
}

// -- paths --------------------------------------------------------------------------------------------
/// `%APPDATA%\Totality`. The folder used to be called `Block`, and before that `apfs-reader` (earlier names of the program):
/// the newest old one is renamed the first time (a rename on one drive is instant, however much it holds), and the old
/// name keeps being used while that fails.
pub fn app_dir() -> PathBuf {
    app_dir_in(&std::env::var_os("APPDATA").map_or_else(|| PathBuf::from("."), PathBuf::from))
}

fn app_dir_in(base: &std::path::Path) -> PathBuf {
    let new = base.join("Totality");
    if new.exists() {
        return new;
    }
    for old in [base.join("Block"), base.join("apfs-reader")] {
        if old.exists() {
            return if std::fs::rename(&old, &new).is_ok() { new } else { old };
        }
    }
    new
}

#[cfg(test)]
mod app_dir_tests {
    use super::app_dir_in;

    #[test]
    fn the_old_folder_is_moved_to_the_new_name_once() {
        let base = std::env::temp_dir().join(format!("totality-appdir-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // nothing yet: the new name, nothing created
        assert_eq!(app_dir_in(&base), base.join("Totality"));
        assert!(!base.join("Totality").exists());
        // an old folder with data: it is renamed, the data comes along
        std::fs::create_dir_all(base.join("apfs-reader").join("index")).unwrap();
        std::fs::write(base.join("apfs-reader").join("settings.json"), b"{}").unwrap();
        assert_eq!(app_dir_in(&base), base.join("Totality"));
        assert!(base.join("Totality").join("settings.json").exists() && base.join("Totality").join("index").exists());
        assert!(!base.join("apfs-reader").exists());
        // later calls just use it; and when both exist the new one wins
        std::fs::create_dir_all(base.join("apfs-reader")).unwrap();
        assert_eq!(app_dir_in(&base), base.join("Totality"));
        assert!(base.join("Totality").join("settings.json").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_block_folder_is_moved_to_totality() {
        let base = std::env::temp_dir().join(format!("totality-appdir-test-b-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("Block").join("index")).unwrap();
        std::fs::write(base.join("Block").join("settings.json"), b"{}").unwrap();
        std::fs::create_dir_all(base.join("apfs-reader")).unwrap(); // an even older one left behind: Block's wins
        assert_eq!(app_dir_in(&base), base.join("Totality"));
        assert!(base.join("Totality").join("settings.json").exists() && base.join("Totality").join("index").exists());
        assert!(!base.join("Block").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// Undo journal for a physical disk.
pub fn disk_journal(disk: u32) -> PathBuf {
    app_dir().join(format!("undo-disk{disk}.bin"))
}

// -- optional WinFsp ----------------------------------------------------------------------------------
/// Install directory of WinFsp if it is installed (the "Mount as drive" button is enabled only then).
pub fn winfsp_install_dir() -> Option<PathBuf> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let key = wide(r"SOFTWARE\WOW6432Node\WinFsp");
    let val = wide("InstallDir");
    let mut buf = [0u16; 520];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), val.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len)
    };
    if r != 0 {
        return None;
    }
    let n = (len as usize / 2).saturating_sub(1);
    let dir = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
    dir.join("bin").join("winfsp-x64.dll").exists().then_some(dir)
}

/// True if `RawDevice::open`'s target partition starts with an APFS container (reads one block).
pub fn looks_like_apfs(disk: u32, partition: u32) -> Result<bool> {
    let mut d = RawDevice::open(disk, partition, false)?;
    let mut b = vec![0u8; 4096];
    d.read(0, &mut b)?;
    Ok(&b[32..36] == b"NXSB")
}

// -- PC drives --------------------------------------------------------------------------------------
#[derive(Clone, Debug)]
pub struct PcDrive {
    /// `C:`
    pub letter: String,
    pub label: String,
    pub free: u64,
    pub total: u64,
    pub removable: bool,
}

/// Mounted drives with a letter (fixed and removable). Network/optical/RAM drives are skipped.
pub fn list_pc_drives() -> Vec<PcDrive> {
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = format!("{}:", (b'A' + i as u8) as char);
        let root = wide(&format!("{letter}\\"));
        let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
        if kind != DRIVE_FIXED && kind != DRIVE_REMOVABLE {
            continue;
        }
        let (mut free, mut total, mut avail) = (0u64, 0u64, 0u64);
        if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, &mut free) } == 0 {
            continue; // e.g. an empty card reader, or a RAW volume Windows cannot read
        }
        let mut label = [0u16; 261];
        let ok = unsafe {
            GetVolumeInformationW(root.as_ptr(), label.as_mut_ptr(), label.len() as u32, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0)
        };
        let label = if ok != 0 { String::from_utf16_lossy(&label[..label.iter().position(|&c| c == 0).unwrap_or(0)]) } else { String::new() };
        out.push(PcDrive { letter, label, free: avail, total, removable: kind == DRIVE_REMOVABLE });
    }
    out
}

/// Bring a window of this process to the front with keyboard focus, even when another program is in front
/// (Windows refuses a plain `SetForegroundWindow` then): borrow the input queue of the foreground thread for a moment.
pub fn force_foreground(hwnd: isize) {
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow};
    unsafe {
        let h = hwnd as windows_sys::Win32::Foundation::HWND;
        let fg = GetForegroundWindow();
        if fg == h {
            return;
        }
        let me = GetCurrentThreadId();
        let fg_thread = if fg.is_null() { 0 } else { GetWindowThreadProcessId(fg, std::ptr::null_mut()) };
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, 1) != 0;
        BringWindowToTop(h);
        SetForegroundWindow(h);
        if attached {
            AttachThreadInput(me, fg_thread, 0);
        }
    }
}

/// Stop Alt+Space from opening the window's system menu (Restore/Move/Size/Close). Totality's windows have no title bar,
/// the menu is of no use, and it swallows the key press when someone wants Alt+Space as their search hotkey.
pub fn disable_system_menu(hwnd: isize) {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_SYSCOMMAND;
    unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _id: usize, _data: usize) -> LRESULT {
        // SC_KEYMENU (0xF100) with the space character: the menu opened by Alt+Space
        if msg == WM_SYSCOMMAND && (w & 0xFFF0) == 0xF100 && l == 0x20 {
            return 0;
        }
        DefSubclassProc(h, msg, w, l)
    }
    unsafe {
        SetWindowSubclass(hwnd as HWND, Some(proc), 1, 0);
    }
}

/// Working set of this process in bytes (what Task Manager calls Memory), 0 when Windows will not say.
pub fn working_set_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) != 0 {
            c.WorkingSetSize as u64
        } else {
            0
        }
    }
}

/// Ask Windows to page out the idle memory of this process and of every process below it (WebView2's browser, GPU and
/// renderer processes): what is needed again is faulted back in on use. For when the app has been hidden for a while.
/// Returns how many processes were trimmed.
pub fn trim_working_sets() -> u32 {
    use std::collections::{HashMap, HashSet};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA};
    let mut parent_of: HashMap<u32, u32> = HashMap::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            parent_of.insert(e.th32ProcessID, e.th32ParentProcessID);
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    // this process plus all descendants (a parent id can be reused, so only follow ids that exist in the snapshot)
    let me = std::process::id();
    let mut family: HashSet<u32> = HashSet::from([me]);
    loop {
        let before = family.len();
        for (&pid, &ppid) in &parent_of {
            if pid != ppid && family.contains(&ppid) {
                family.insert(pid);
            }
        }
        if family.len() == before {
            break;
        }
    }
    let mut n = 0;
    for pid in family {
        unsafe {
            let h = OpenProcess(PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if !h.is_null() {
                if K32EmptyWorkingSet(h) != 0 {
                    n += 1;
                }
                CloseHandle(h);
            }
        }
    }
    n
}

/// Let the calling thread yield to normal work (a long scan should not make the PC feel slow). CPU priority only:
/// the scan still uses every idle core, and runs at full speed when nothing else wants them.
pub fn lower_thread_priority() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

/// Number of open handles of this process (a leak check for tests and tools).
pub fn handle_count() -> u32 {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut n = 0u32;
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) };
    n
}

/// Serial number of the volume mounted at `root` (`C:\`): the stable identity of a PC drive for its saved index.
pub fn volume_serial(root: &str) -> Option<u32> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let r = wide(root);
    let mut serial = 0u32;
    let ok = unsafe { GetVolumeInformationW(r.as_ptr(), std::ptr::null_mut(), 0, &mut serial, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) };
    (ok != 0).then_some(serial)
}

// SAFETY: the raw HANDLE inside `Handle` is only used through Win32 calls that are thread-agnostic.
unsafe impl Send for Handle {}

// -- device change notifications ---------------------------------------------------------------------
static DEVICE_CB: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

unsafe extern "system" fn subclass_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    _data: usize,
) -> isize {
    const WM_DEVICECHANGE: u32 = 0x0219;
    const DBT_DEVICEARRIVAL: usize = 0x8000;
    const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;
    if msg == WM_DEVICECHANGE && (wparam == DBT_DEVICEARRIVAL || wparam == DBT_DEVICEREMOVECOMPLETE) {
        if let Some(cb) = DEVICE_CB.get() {
            cb();
        }
    }
    windows_sys::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wparam, lparam)
}

/// Call `cb` whenever a disk or volume arrives or is removed (window message, no polling).
/// `hwnd` is the main window handle; `cb` may fire several times per event, so debounce it.
pub fn watch_device_changes(hwnd: isize, cb: impl Fn() + Send + Sync + 'static) -> Result<()> {
    DEVICE_CB.set(Box::new(cb)).map_err(|_| Error::apfs("device watcher already installed"))?;
    watch_device_changes_on(hwnd)
}

/// The same callback for a main window that was made anew. Call it on the thread the window belongs to.
pub fn watch_device_changes_on(hwnd: isize) -> Result<()> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{RegisterDeviceNotificationW, DEV_BROADCAST_DEVICEINTERFACE_W, DEVICE_NOTIFY_WINDOW_HANDLE};
    let h = hwnd as HANDLE;
    if unsafe { windows_sys::Win32::UI::Shell::SetWindowSubclass(h, Some(subclass_proc), 1, 0) } == 0 {
        return Err(Error::apfs("could not watch for USB changes"));
    }
    // GUID_DEVINTERFACE_DISK: also reports disks that carry no Windows volume (APFS)
    let mut filter: DEV_BROADCAST_DEVICEINTERFACE_W = unsafe { std::mem::zeroed() };
    filter.dbcc_size = std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32;
    filter.dbcc_devicetype = 5; // DBT_DEVTYP_DEVICEINTERFACE
    filter.dbcc_classguid = windows_sys::core::GUID::from_u128(0x53f56307_b6bf_11d0_94f2_00a0c91efb8b);
    unsafe { RegisterDeviceNotificationW(h, (&filter as *const DEV_BROADCAST_DEVICEINTERFACE_W).cast(), DEVICE_NOTIFY_WINDOW_HANDLE) };
    Ok(())
}
