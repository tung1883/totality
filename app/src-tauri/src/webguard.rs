//! Keeps the pages alive. The windows belong to this process, but what they show and every key and click are handled by
//! WebView2's own processes; when those die or freeze, the window still opens and does nothing. Two things find that out:
//! * the page check: each time a window is shown its page must answer `page:ping`, and no page process may be frozen;
//! * WebView2's `ProcessFailed` event, for processes that really ended (a frozen one never sends it).
//!
//! What is done is the least that helps, because this process may be copying files or writing to a disk: it never restarts
//! itself. The page processes are ended and the page loads again; if that is not enough, the two windows are made anew.
use crate::appshell;
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

const TICK: Duration = Duration::from_secs(1);
/// ticks in a row a process must be seen frozen (writing a crash dump freezes one for a moment, which is normal)
const FROZEN_TICKS: u32 = 2;
/// ticks a loaded page may stay silent: long, because a paged-out page on a busy disk is slow without being stuck
const SILENT_TICKS: u32 = 15;
/// the same for a page that is still loading (just started, or loading again)
const LOADING_TICKS: u32 = 60;
/// at most this many repairs in `REPAIR_WINDOW`: a page that keeps crashing must not be reloaded forever
const MAX_REPAIRS: usize = 6;
const REPAIR_WINDOW: Duration = Duration::from_secs(300);

struct Page {
    label: &'static str,
    /// the newest ping the page answered
    answered: AtomicU64,
    /// only answers to this ping or a later one count
    since: AtomicU64,
    /// it has answered since it was last loaded
    loaded: AtomicBool,
    checking: AtomicBool,
    /// it was loaded again while in use: tell it that it is shown once it answers
    greet: AtomicBool,
}

impl Page {
    const fn new(label: &'static str) -> Page {
        Page { label, answered: AtomicU64::new(0), since: AtomicU64::new(1), loaded: AtomicBool::new(false), checking: AtomicBool::new(false), greet: AtomicBool::new(false) }
    }
    fn loads_again(&self) {
        self.since.store(next_ping(), SeqCst);
        self.loaded.store(false, SeqCst);
        self.greet.store(true, SeqCst);
    }
}

static PAGES: [Page; 2] = [Page::new("main"), Page::new("quick")];
static PING: AtomicU64 = AtomicU64::new(1);
static REPAIRS: Mutex<Vec<Instant>> = Mutex::new(Vec::new());
static REBUILDING: AtomicBool = AtomicBool::new(false);

fn page(label: &str) -> Option<&'static Page> {
    PAGES.iter().find(|p| p.label == label)
}

fn next_ping() -> u64 {
    PING.fetch_add(1, SeqCst) + 1
}

/// The page's answer to `page:ping`.
#[tauri::command]
pub fn page_alive(webview: tauri::Webview, n: u64) {
    if let Some(p) = page(webview.label()) {
        p.answered.fetch_max(n, SeqCst);
    }
}

// -- deciding ----------------------------------------------------------------------------------------------
#[derive(Debug, PartialEq, Clone, Copy)]
enum Verdict {
    Wait,
    Fine,
    Frozen,
    Silent,
}

#[derive(Default)]
struct Watch {
    ticks: u32,
    frozen: u32,
}

impl Watch {
    fn tick(&mut self, answered: bool, frozen: bool, loaded: bool) -> Verdict {
        self.ticks += 1;
        self.frozen = if frozen { self.frozen + 1 } else { 0 };
        // frozen comes first: with only the graphics process frozen the page still answers, but nothing is drawn
        if self.frozen >= FROZEN_TICKS {
            Verdict::Frozen
        } else if frozen {
            Verdict::Wait
        } else if answered {
            Verdict::Fine
        } else if self.ticks >= if loaded { SILENT_TICKS } else { LOADING_TICKS } {
            Verdict::Silent
        } else {
            Verdict::Wait
        }
    }
}

fn may_repair(times: &mut Vec<Instant>, now: Instant) -> bool {
    times.retain(|t| now.duration_since(*t) < REPAIR_WINDOW);
    if times.len() >= MAX_REPAIRS {
        return false;
    }
    times.push(now);
    true
}

fn repair_allowed(app: &AppHandle, what: &str) -> bool {
    let ok = may_repair(&mut REPAIRS.lock().unwrap(), Instant::now());
    appshell::log(app, &if ok { format!("webview: {what}") } else { format!("webview: {what}: not done, too many repairs in a short time") });
    ok
}

// -- WebView2's processes ----------------------------------------------------------------------------------
#[derive(Default)]
struct Procs {
    browser: u32,
    /// what draws and runs the pages: the renderers and the graphics process
    pages: Vec<u32>,
}

/// `None` when the main thread did not answer: then the pages cannot be judged, and ending them would not help.
fn processes(w: &WebviewWindow) -> Option<Procs> {
    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(windows)]
    w.with_webview(move |wv| {
        let _ = tx.send(unsafe { read_processes(&wv.controller()) }.unwrap_or_default());
    })
    .ok()?;
    #[cfg(not(windows))]
    {
        let _ = w;
        let _ = tx.send(Procs::default());
    }
    rx.recv_timeout(Duration::from_secs(5)).ok()
}

#[cfg(windows)]
unsafe fn read_processes(c: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller) -> windows_core::Result<Procs> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2Environment8, ICoreWebView2_2, COREWEBVIEW2_PROCESS_KIND, COREWEBVIEW2_PROCESS_KIND_GPU, COREWEBVIEW2_PROCESS_KIND_RENDERER};
    use windows_core::Interface;
    let core = c.CoreWebView2()?;
    let mut out = Procs::default();
    core.BrowserProcessId(&mut out.browser)?;
    let list = core.cast::<ICoreWebView2_2>()?.Environment()?.cast::<ICoreWebView2Environment8>()?.GetProcessInfos()?;
    let mut n = 0;
    list.Count(&mut n)?;
    for i in 0..n {
        let info = list.GetValueAtIndex(i)?;
        let (mut kind, mut pid) = (COREWEBVIEW2_PROCESS_KIND::default(), 0i32);
        info.Kind(&mut kind)?;
        info.ProcessId(&mut pid)?;
        if kind == COREWEBVIEW2_PROCESS_KIND_RENDERER || kind == COREWEBVIEW2_PROCESS_KIND_GPU {
            out.pages.push(pid as u32);
        }
    }
    Ok(out)
}

fn frozen(pids: &[u32]) -> Vec<u32> {
    #[cfg(windows)]
    return totality_win::frozen::frozen_processes(pids);
    #[cfg(not(windows))]
    {
        let _ = pids;
        Vec::new()
    }
}

fn end(pids: &[u32]) {
    #[cfg(windows)]
    for &pid in pids.iter().filter(|p| **p != 0) {
        totality_win::frozen::end_process(pid);
    }
    #[cfg(not(windows))]
    let _ = pids;
}

// -- the page check ----------------------------------------------------------------------------------------
/// Make sure the page of the window just shown works, and repair it when it does not. Returns at once.
pub fn check(app: &AppHandle, label: &str) {
    let Some(p) = page(label) else { return };
    if p.checking.swap(true, SeqCst) {
        return; // the check that runs already covers it
    }
    p.since.store(next_ping(), SeqCst);
    let app = app.clone();
    std::thread::spawn(move || {
        let rebuild = run_check(&app, p);
        p.checking.store(false, SeqCst);
        if rebuild {
            rebuild_windows(&app);
        }
    });
}

/// True when the windows have to be made anew.
fn run_check(app: &AppHandle, p: &'static Page) -> bool {
    for repaired in [false, true] {
        let (verdict, procs) = watch(app, p);
        let bad = match verdict {
            Verdict::Fine | Verdict::Wait => return false,
            Verdict::Frozen => frozen(&procs.pages),
            Verdict::Silent => procs.pages.clone(),
        };
        let why = if verdict == Verdict::Frozen { "frozen" } else { "not answering" };
        if repaired || bad.is_empty() {
            if !repair_allowed(app, &format!("the {} page is still {why}, making the windows anew", p.label)) {
                return false;
            }
            end(&[procs.browser]);
            return true;
        }
        if !repair_allowed(app, &format!("the {} page is {why}, ending its processes {bad:?}", p.label)) {
            return false;
        }
        p.loads_again();
        end(&bad); // `ProcessFailed` follows for each page that lost its process, and loads it again
    }
    false
}

/// Ask the page once per tick until it is clear how it is. Ticks are counted, not time: the PC may sleep meanwhile.
fn watch(app: &AppHandle, p: &'static Page) -> (Verdict, Procs) {
    let mut w = Watch::default();
    loop {
        let _ = app.emit_to(p.label, "page:ping", next_ping());
        std::thread::sleep(TICK);
        let Some(win) = app.get_webview_window(p.label) else { return (Verdict::Wait, Procs::default()) };
        let Some(procs) = processes(&win) else {
            appshell::log(app, &format!("webview: the {} page could not be checked, the main thread is busy", p.label));
            return (Verdict::Wait, Procs::default());
        };
        let answered = p.answered.load(SeqCst) >= p.since.load(SeqCst);
        let verdict = w.tick(answered, !frozen(&procs.pages).is_empty(), p.loaded.load(SeqCst));
        if verdict == Verdict::Fine {
            p.loaded.store(true, SeqCst);
            if p.greet.swap(false, SeqCst) && p.label == "quick" && win.is_visible().unwrap_or(false) {
                let _ = app.emit_to("quick", "quick:shown", json!({ "query": null }));
            }
        }
        if verdict != Verdict::Wait {
            return (verdict, procs);
        }
    }
}

// -- ProcessFailed -----------------------------------------------------------------------------------------
/// Listen for WebView2 processes of this window that end (once per window, right after it is made).
pub fn attach(w: &WebviewWindow) {
    #[cfg(windows)]
    {
        let (app, label) = (w.app_handle().clone(), w.label().to_string());
        let _ = w.with_webview(move |wv| unsafe {
            use webview2_com::{Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PROCESS_FAILED_KIND, ProcessFailedEventHandler};
            let Ok(core) = wv.controller().CoreWebView2() else { return };
            let on_failed = ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND(-1);
                if let Some(a) = args {
                    a.ProcessFailedKind(&mut kind)?;
                }
                // not in the event itself: WebView2 waits for it to return, and new windows need the main thread
                let (app, label) = (app.clone(), label.clone());
                std::thread::spawn(move || failed(&app, &label, kind.0));
                Ok(())
            }));
            let mut token = 0i64;
            let _ = core.add_ProcessFailed(&on_failed, &mut token);
        });
    }
    #[cfg(not(windows))]
    let _ = w;
}

#[derive(Debug, PartialEq)]
enum Repair {
    Rebuild,
    Reload,
    Check,
    Nothing,
}

/// What to do for a COREWEBVIEW2_PROCESS_FAILED_KIND.
fn repair_for(kind: i32) -> Repair {
    match kind {
        0 => Repair::Rebuild, // the browser process: every web view of it is dead for good
        1 => Repair::Reload,  // the page's own process: WebView2 shows an error page until it is loaded again
        2 => Repair::Check,   // the page is slow to answer: only the check can tell slow from stuck
        _ => Repair::Nothing, // graphics, audio, network ...: WebView2 starts them again by itself
    }
}

fn failed(app: &AppHandle, label: &str, kind: i32) {
    if appshell::quitting(app) || REBUILDING.load(SeqCst) {
        return;
    }
    let what = repair_for(kind);
    appshell::log(app, &format!("webview: process failed (kind {kind}) under the {label} page: {what:?}"));
    match what {
        Repair::Rebuild => {
            if repair_allowed(app, "the browser process ended, making the windows anew") {
                rebuild_windows(app);
            }
        }
        Repair::Reload => {
            let (Some(p), Some(w)) = (page(label), app.get_webview_window(label)) else { return };
            if repair_allowed(app, &format!("loading the {label} page again")) {
                p.loads_again();
                let _ = w.reload();
                check(app, label);
            }
        }
        Repair::Check => check(app, label),
        Repair::Nothing => {}
    }
}

fn rebuild_windows(app: &AppHandle) {
    if REBUILDING.swap(true, SeqCst) {
        return; // both windows report the same dead browser process
    }
    for p in &PAGES {
        p.loads_again();
        p.greet.store(false, SeqCst); // a new window is shown the normal way
    }
    if let Err(e) = appshell::rebuild_windows(app) {
        appshell::log(app, &format!("webview: could not make the windows anew: {e}"));
    }
    REBUILDING.store(false, SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(ticks: &[(bool, bool)], loaded: bool) -> (Verdict, usize) {
        let mut w = Watch::default();
        for (i, &(answered, frozen)) in ticks.iter().enumerate() {
            let v = w.tick(answered, frozen, loaded);
            if v != Verdict::Wait {
                return (v, i + 1);
            }
        }
        (Verdict::Wait, ticks.len())
    }

    #[test]
    fn a_working_page_is_fine_at_the_first_tick() {
        assert_eq!(run(&[(true, false)], true), (Verdict::Fine, 1));
    }

    #[test]
    fn a_frozen_page_is_found_in_two_ticks_even_when_it_answers() {
        assert_eq!(run(&[(false, true); 5], true), (Verdict::Frozen, 2));
        assert_eq!(run(&[(true, true); 5], true), (Verdict::Frozen, 2)); // only the graphics process is frozen
    }

    #[test]
    fn a_short_freeze_is_left_alone() {
        assert_eq!(run(&[(false, true), (false, false), (false, true), (true, false)], true), (Verdict::Fine, 4));
    }

    #[test]
    fn a_silent_page_gets_time_and_a_loading_one_more() {
        assert_eq!(run(&[(false, false); 100], true), (Verdict::Silent, SILENT_TICKS as usize));
        assert_eq!(run(&[(false, false); 100], false), (Verdict::Silent, LOADING_TICKS as usize));
    }

    #[test]
    fn repairs_stop_when_they_come_too_often_and_resume_later() {
        let (mut times, t0) = (Vec::new(), Instant::now());
        for _ in 0..MAX_REPAIRS {
            assert!(may_repair(&mut times, t0));
        }
        assert!(!may_repair(&mut times, t0 + Duration::from_secs(1)));
        assert!(may_repair(&mut times, t0 + REPAIR_WINDOW));
    }

    #[test]
    fn each_failure_gets_the_least_repair_that_helps() {
        assert_eq!([0, 1, 2, 3, 4, 5, 6, -1].map(repair_for), [Repair::Rebuild, Repair::Reload, Repair::Check, Repair::Nothing, Repair::Nothing, Repair::Nothing, Repair::Nothing, Repair::Nothing]);
    }
}
