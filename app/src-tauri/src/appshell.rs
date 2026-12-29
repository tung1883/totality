//! Living in the background like Everything: tray icon, global hotkey, the quick search window, "close to tray",
//! single instance and start with Windows. Settings live under `app` in settings.json (`hotkey`, `close_to_tray`);
//! the page writes them, this module only reads them.
use totality_service::cmdline::Launch;
use totality_service::Service;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, State, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

pub const DEFAULT_HOTKEY: &str = "Ctrl+Alt+Space";
const QUICK: &str = "quick";

pub struct Shell {
    /// the accelerator that is registered right now
    hotkey: Mutex<Option<String>>,
    /// why the wanted hotkey could not be registered (empty when it could)
    hotkey_error: Mutex<String>,
    shown_at: Mutex<Instant>,
    svc: Service,
    pub quitting: AtomicBool,
    /// bumped whenever a window is hidden or shown, so only the last hide's delayed memory trim runs
    trim_gen: AtomicU64,
    /// the main window is waiting for its page to draw before it is shown (see `main_ready`)
    pending_show: AtomicBool,
}

impl Shell {
    pub fn new(svc: Service) -> Shell {
        Shell { hotkey: Mutex::new(None), hotkey_error: Mutex::new(String::new()), shown_at: Mutex::new(Instant::now()), svc, quitting: AtomicBool::new(false), trim_gen: AtomicU64::new(0), pending_show: AtomicBool::new(false) }
    }

    fn wanted_hotkey(&self) -> String {
        self.svc.get_settings().get("app").and_then(|a| a.get("hotkey")).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).unwrap_or(DEFAULT_HOTKEY).to_string()
    }

    /// The small sound when the search window opens: on unless switched off (`app.sound`).
    fn sound_on(&self) -> bool {
        self.svc.get_settings().get("app").and_then(|a| a.get("sound")).and_then(Value::as_bool).unwrap_or(true)
    }

    /// How loud that sound is, 0 to 100 (`app.sound_volume`, 50 by default).
    fn sound_volume(&self) -> u32 {
        self.svc.get_settings().get("app").and_then(|a| a.get("sound_volume")).and_then(Value::as_u64).map_or(50, |v| v.min(100) as u32)
    }

    /// Closing the main window hides it to the tray: on by default once a hotkey is registered, off otherwise.
    fn close_to_tray(&self) -> bool {
        let set = self.svc.get_settings().get("app").and_then(|a| a.get("close_to_tray")).and_then(Value::as_bool);
        set.unwrap_or_else(|| self.hotkey.lock().unwrap().is_some())
    }
}

fn shell(app: &AppHandle) -> State<'_, Shell> {
    app.state::<Shell>()
}

// -- windows -----------------------------------------------------------------------------------------------
/// Ask WebView2 to keep its memory use low while the window is hidden (and back to normal when it is shown).
fn memory_level(w: &tauri::WebviewWindow, low: bool) {
    #[cfg(windows)]
    {
        let _ = w.with_webview(move |wv| unsafe {
            use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL};
            use windows_core::Interface;
            if let Ok(core) = wv.controller().CoreWebView2() {
                if let Ok(c) = core.cast::<ICoreWebView2_19>() {
                    let _ = c.SetMemoryUsageTargetLevel(if low { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL });
                }
            }
        });
    }
    #[cfg(not(windows))]
    let _ = (w, low);
}

/// A window that starts hidden never gets `hide_*`, so it would keep the memory of its first page load. Trim it
/// shortly after start (once the page has loaded) unless it has been shown meanwhile.
fn trim_if_still_hidden(w: &tauri::WebviewWindow) {
    let w = w.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(4));
        if !w.is_visible().unwrap_or(true) {
            memory_level(&w, true);
        }
    });
}

fn hide_main(w: &tauri::WebviewWindow) {
    // the page goes back to its start state (home folder, viewer closed, nothing playing) before it is hidden
    let _ = w.emit("main:hidden", ());
    let _ = w.hide();
    memory_level(w, true);
    trim_later(w.app_handle());
}

/// A few seconds after the last window was hidden, page out the idle memory of Totality and its WebView2 processes
/// (they keep everything the open window needed otherwise). Showing a window again cancels a pending trim.
fn trim_later(app: &AppHandle) {
    let gen = shell(app).trim_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(8));
        let vis = |label: &str| app.get_webview_window(label).and_then(|w| w.is_visible().ok()).unwrap_or(false);
        if shell(&app).trim_gen.load(Ordering::SeqCst) == gen && !vis("main") && !vis(QUICK) {
            #[cfg(windows)]
            totality_win::trim_working_sets();
        }
    });
}

pub fn show_main(app: &AppHandle) {
    shell(app).pending_show.store(false, Ordering::SeqCst);
    shell(app).trim_gen.fetch_add(1, Ordering::SeqCst);
    if let Some(w) = app.get_webview_window("main") {
        memory_level(&w, false);
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        crate::webguard::check(app, "main");
    }
}

fn toggle_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        if w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false) {
            hide_main(&w);
        } else {
            show_main(app);
        }
    }
}

/// Show the quick window centred (upper third) on the monitor the mouse is on, focused, search box ready.
pub fn show_quick(app: &AppHandle, query: Option<String>) {
    let Some(w) = app.get_webview_window(QUICK) else { return };
    // first of all: the sound should follow the key press at once, not wait for the window work below
    #[cfg(windows)]
    if shell(app).sound_on() {
        totality_win::sound::set_volume(shell(app).sound_volume());
        totality_win::sound::play_open();
    }
    if let (Ok(cur), Ok(size)) = (app.cursor_position(), w.outer_size()) {
        let mon = app.monitor_from_point(cur.x, cur.y).ok().flatten().or_else(|| app.primary_monitor().ok().flatten());
        if let Some(m) = mon {
            let (mp, ms) = (m.position(), m.size());
            let x = mp.x + (ms.width as i32 - size.width as i32) / 2;
            let y = mp.y + (ms.height as i32 - size.height as i32) / 3;
            let _ = w.set_position(PhysicalPosition::new(x, y));
        }
    }
    *shell(app).shown_at.lock().unwrap() = Instant::now();
    shell(app).trim_gen.fetch_add(1, Ordering::SeqCst);
    memory_level(&w, false);
    let _ = w.show();
    let _ = w.set_focus();
    #[cfg(windows)]
    if let Ok(h) = w.hwnd() {
        totality_win::force_foreground(h.0 as isize); // Windows often refuses plain focus requests from the background
    }
    let _ = app.emit_to(QUICK, "quick:shown", json!({ "query": query }));
    crate::webguard::check(app, QUICK);
}

pub fn hide_quick(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(QUICK) {
        let _ = w.hide();
        memory_level(&w, true);
        trim_later(app);
    }
}

fn toggle_quick(app: &AppHandle) {
    let visible = app.get_webview_window(QUICK).and_then(|w| w.is_visible().ok()).unwrap_or(false);
    if visible {
        hide_quick(app);
    } else {
        show_quick(app, None);
    }
}

// -- hotkey ------------------------------------------------------------------------------------------------
/// The plugin with the handler that toggles the quick window.
pub fn hotkey_plugin() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri_plugin_global_shortcut::Builder::new()
        .with_handler(|app, _shortcut, event| {
            if event.state() == ShortcutState::Pressed {
                toggle_quick(app);
            }
        })
        .build()
}

/// Make `accel` the one registered global shortcut. On failure the previous one stays.
fn register(app: &AppHandle, accel: &str) -> Result<(), String> {
    let sc: Shortcut = accel.parse().map_err(|_| format!("“{accel}” is not a valid shortcut. Use keys like Ctrl+Alt+Space."))?;
    let gs = app.global_shortcut();
    let previous = shell(app).hotkey.lock().unwrap().clone();
    // Totality has exactly one global hotkey: clear everything first, so an old one can never stay behind
    let _ = gs.unregister_all();
    match gs.register(sc) {
        Ok(()) => {
            *shell(app).hotkey.lock().unwrap() = Some(accel.to_string());
            Ok(())
        }
        Err(e) => {
            if let Some(p) = previous.and_then(|p| p.parse::<Shortcut>().ok()) {
                let _ = gs.register(p);
            }
            let why = if e.to_string().contains("already registered") {
                "Windows keeps it for itself or another program already uses it"
            } else {
                "another program may be using it"
            };
            Err(format!("Windows would not register {accel} ({why}): {e}"))
        }
    }
}

// -- setup -------------------------------------------------------------------------------------------------
/// Make the quick search window, hidden.
fn build_quick<M: Manager<tauri::Wry>>(m: &M) -> tauri::Result<tauri::WebviewWindow> {
    let quick = WebviewWindowBuilder::new(m, QUICK, WebviewUrl::App("index.html?mode=quick".into()))
        .title("Totality search")
        .inner_size(620.0, 480.0)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .shadow(false)
        .build()?;
    trim_if_still_hidden(&quick);
    no_system_menu(&quick);
    crate::webguard::attach(&quick);
    let h = m.app_handle().clone();
    quick.on_window_event(move |ev| match ev {
        // it goes away when you click elsewhere (a short grace period keeps the focus change of showing it from counting)
        WindowEvent::Focused(false) => {
            if shell(&h).shown_at.lock().unwrap().elapsed() > Duration::from_millis(400) {
                hide_quick(&h);
            }
        }
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            hide_quick(&h);
        }
        _ => {}
    });
    Ok(quick)
}

/// What the main window needs besides its settings in tauri.conf.json.
fn prepare_main(main: &tauri::WebviewWindow) {
    no_system_menu(main);
    crate::webguard::attach(main);
    let h = main.app_handle().clone();
    main.on_window_event(move |ev| {
        // not the active window (another program in front, or minimized): the web view keeps only what it needs
        if let WindowEvent::Focused(focused) = ev {
            if let Some(w) = h.get_webview_window("main") {
                memory_level(&w, !*focused);
            }
        }
        if let WindowEvent::CloseRequested { api, .. } = ev {
            let sh = shell(&h);
            if !sh.quitting.load(Ordering::SeqCst) && sh.close_to_tray() {
                api.prevent_close();
                if let Some(w) = h.get_webview_window("main") {
                    hide_main(&w);
                }
            }
        }
    });
}

/// Runs on the window's own thread, as Windows wants it (at startup that is the calling thread).
fn no_system_menu(w: &tauri::WebviewWindow) {
    #[cfg(windows)]
    {
        let w2 = w.clone();
        let _ = w.run_on_main_thread(move || {
            if let Ok(h) = w2.hwnd() {
                totality_win::disable_system_menu(h.0 as isize);
            }
        });
    }
    #[cfg(not(windows))]
    let _ = w;
}

/// Replace both windows by new ones, shown if the old ones were (webguard: WebView2's browser process is gone, and its
/// web views with it). One at a time, because Tauri quits when the last window closes. Not on the main thread.
pub fn rebuild_windows(app: &AppHandle) -> Result<(), String> {
    let visible = |w: &tauri::WebviewWindow| w.is_visible().unwrap_or(false);
    let old_quick = app.get_webview_window(QUICK);
    let quick_shown = old_quick.as_ref().is_some_and(visible);
    close_for_good(app, QUICK)?;
    build_quick(app).map_err(|e| e.to_string())?;

    let old = app.get_webview_window("main");
    let main_shown = old.as_ref().is_some_and(visible);
    let place = old.as_ref().and_then(|w| Some((w.outer_position().ok()?, w.inner_size().ok()?)));
    drop(old);
    close_for_good(app, "main")?;
    let conf = app.config().app.windows.iter().find(|c| c.label == "main").cloned().ok_or("no main window in the configuration")?;
    let main = WebviewWindowBuilder::from_config(app, &conf).and_then(|b| b.build()).map_err(|e| e.to_string())?;
    prepare_main(&main);
    #[cfg(windows)]
    {
        let w = main.clone();
        let _ = main.run_on_main_thread(move || {
            if let Ok(h) = w.hwnd() {
                let _ = totality_win::watch_device_changes_on(h.0 as isize);
            }
        });
    }
    if let Some((pos, size)) = place {
        let _ = main.set_size(size);
        let _ = main.set_position(pos);
    }
    if main_shown {
        show_main(app);
    } else {
        trim_if_still_hidden(&main);
    }
    if quick_shown {
        show_quick(app, None);
    }
    Ok(())
}

/// Close a window whatever its close handler says, and wait until its name is free again.
fn close_for_good(app: &AppHandle, label: &str) -> Result<(), String> {
    let Some(w) = app.get_webview_window(label) else { return Ok(()) };
    w.destroy().map_err(|e| e.to_string())?;
    for _ in 0..100 {
        if app.get_webview_window(label).is_none() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!("the old {label} window does not close"))
}

pub fn log(app: &AppHandle, msg: &str) {
    shell(app).svc.dlog(msg);
}

pub fn quitting(app: &AppHandle) -> bool {
    shell(app).quitting.load(Ordering::SeqCst)
}

pub fn setup(app: &mut tauri::App, launch: &Launch) -> tauri::Result<()> {
    let handle = app.handle().clone();

    // the quick window exists from the start (hidden), so the hotkey only has to show it
    build_quick(app)?;
    if let Some(main) = app.get_webview_window("main") {
        prepare_main(&main);
    }

    // tray icon
    let menu = Menu::with_items(
        app,
        &[
            &MenuItem::with_id(app, "search", "Search", true, None::<&str>)?,
            &MenuItem::with_id(app, "open", "Open Totality", true, None::<&str>)?,
            &MenuItem::with_id(app, "rescan", "Rescan indexes", true, None::<&str>)?,
            &MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?,
        ],
    )?;
    let mut tray = TrayIconBuilder::with_id("totality").tooltip("Totality").menu(&menu).show_menu_on_left_click(false);
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.on_menu_event(|app, ev| match ev.id.as_ref() {
        "search" => show_quick(app, None),
        "open" => show_main(app),
        "rescan" => shell(app).svc.rescan_all(),
        "quit" => {
            shell(app).quitting.store(true, Ordering::SeqCst);
            app.exit(0);
        }
        _ => {}
    })
    .on_tray_icon_event(|tray, ev| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
            toggle_main(tray.app_handle());
        }
    })
    .build(app)?;

    // the sound device is opened now, so the first press of the hotkey is as quick as the later ones
    #[cfg(windows)]
    if shell(&handle).sound_on() {
        totality_win::sound::set_volume(shell(&handle).sound_volume());
        std::thread::spawn(totality_win::sound::warm_up);
    }
    // global hotkey
    let wanted = shell(&handle).wanted_hotkey();
    if let Err(e) = register(&handle, &wanted) {
        *shell(&handle).hotkey_error.lock().unwrap() = e;
    }

    // what this launch asked for
    if let Some(q) = &launch.search {
        show_quick(&handle, Some(q.clone()));
    } else if !launch.background {
        // maximized before it's shown, so it never flashes windowed-then-maximized; later toggles from the
        // tray/hotkey (show_main/toggle_main) leave the size alone, so resizing it mid-session still sticks
        if let Some(w) = handle.get_webview_window("main") {
            fill_work_area(&w);
        }
        // shown once the page has drawn its first frame (`main_ready`), so it never appears as an empty black
        // window; if the page never says so, it is shown anyway after 1.5 s
        shell(&handle).pending_show.store(true, Ordering::SeqCst);
        let h = handle.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            if shell(&h).pending_show.load(Ordering::SeqCst) {
                show_main(&h);
            }
        });
    } else if let Some(m) = handle.get_webview_window("main") {
        trim_if_still_hidden(&m); // started in the background (e.g. with Windows): the main page is never looked at
    }
    Ok(())
}

/// A second launch first tries to hand its request to a running Totality through the query pipe. The single-instance
/// plugin's window message does not get from a normal process to an elevated one (Windows blocks it), the pipe does.
/// True when a running Totality took the request and this process should just exit.
#[cfg(windows)]
pub fn hand_over(launch: &Launch) -> bool {
    use serde_json::json;
    let req = match (&launch.search, launch.background) {
        (Some(q), _) => json!({"v": 1, "op": "show", "query": q}),
        (None, true) => json!({"v": 1, "op": "status"}), // autostart while Totality already runs: nothing to show
        (None, false) => json!({"v": 1, "op": "showmain"}),
    };
    totality_win::pipe::request(totality_service::api::PIPE_NAME, &req.to_string()).is_ok_and(|line| line.contains("\"ok\":true"))
}

/// A second launch (`Totality.exe`, `Totality.exe --search x`) reaches the running instance through this.
/// (Reached when the pipe was not up yet; the single-instance plugin still guards the start.)
pub fn second_launch(app: &AppHandle, launch: &Launch) {
    match &launch.search {
        Some(q) => show_quick(app, Some(q.clone())),
        None => show_main(app),
    }
}

// -- commands ----------------------------------------------------------------------------------------------
/// The main window has no Windows title bar (the page draws its own). A native maximize of a frameless window overshoots
/// the work area by the invisible resize border (about 9 px per side), so "maximized" here is simply: exactly the work area.
fn fill_work_area(w: &tauri::WebviewWindow) {
    match w.current_monitor() {
        Ok(Some(m)) => {
            let wa = m.work_area();
            // set_size is the page area, set_position the outer rectangle: the invisible resize border (about 9 px on the left,
            // right and bottom) sits between them, so measure it and shift the window left by it, or the page starts that far in
            // the first resize can come out a different size than asked (Windows counts a title bar we do not have), so check what
            // the page area really is and correct by the difference until it is exactly the work area
            let (tw, th) = (wa.size.width as i64, wa.size.height as i64);
            let (mut aw, mut ah) = (tw, th);
            for _ in 0..4 {
                let _ = w.set_size(tauri::PhysicalSize::new(aw.max(200) as u32, ah.max(200) as u32));
                let Ok(got) = w.inner_size() else { break };
                let (dw, dh) = (tw - got.width as i64, th - got.height as i64);
                if dw == 0 && dh == 0 {
                    break;
                }
                aw += dw;
                ah += dh;
            }
            let _ = w.set_position(wa.position);
            if let (Ok(op), Ok(ip)) = (w.outer_position(), w.inner_position()) {
                let (dx, dy) = (ip.x - op.x, ip.y - op.y);
                if dx != 0 || dy != 0 {
                    let _ = w.set_position(PhysicalPosition::new(wa.position.x - dx, wa.position.y - dy));
                }
            }
        }
        _ => {
            let _ = w.maximize();
        }
    }
}

/// where the main window was before it was filled to the work area (None: it started that way)
static RESTORE: Mutex<Option<(PhysicalPosition<i32>, tauri::PhysicalSize<u32>)>> = Mutex::new(None);

/// The title bar's maximize button / double-click: fill the work area, or go back to the previous size.
#[tauri::command]
pub fn toggle_fill(app: AppHandle) -> Result<(), String> {
    let w = app.get_webview_window("main").ok_or("no main window")?;
    if w.is_maximized().unwrap_or(false) {
        let _ = w.unmaximize();
    }
    let m = w.current_monitor().map_err(|e| e.to_string())?.ok_or("no monitor")?;
    let wa = m.work_area();
    let pos = w.outer_position().map_err(|e| e.to_string())?;
    let size = w.inner_size().map_err(|e| e.to_string())?; // inner, because that is what set_size takes
    if size.width >= wa.size.width && size.height >= wa.size.height {
        let (p, s) = RESTORE.lock().unwrap().take().unwrap_or_else(|| {
            let k = w.scale_factor().unwrap_or(1.0);
            let s = tauri::PhysicalSize::new((1280.0 * k) as u32, (800.0 * k) as u32);
            let p = PhysicalPosition::new(wa.position.x + (wa.size.width as i32 - s.width as i32) / 2, wa.position.y + (wa.size.height as i32 - s.height as i32) / 2);
            (p, s)
        });
        w.set_size(s).map_err(|e| e.to_string())?;
        w.set_position(p).map_err(|e| e.to_string())?;
    } else {
        *RESTORE.lock().unwrap() = Some((pos, size));
        fill_work_area(&w);
    }
    Ok(())
}

#[tauri::command]
pub fn hide_quick_window(app: AppHandle) {
    hide_quick(&app);
}

/// Open a search hit in the main window (its folder, item selected) and bring that window forward.
#[tauri::command]
pub fn show_in_main(app: AppHandle, hit: Value) {
    reveal_in_main(&app, hit);
}

pub fn reveal_in_main(app: &AppHandle, hit: Value) {
    hide_quick(app);
    show_main(app);
    let _ = app.emit_to("main", "main:reveal", hit);
}

/// Carry on in the main window with a search hit: show it there, then run `action` on it (`copyto`, `moveto`: the
/// main window's destination picker, which a quick window that hides when it loses focus cannot host).
#[tauri::command]
pub fn act_in_main(app: AppHandle, hit: Value, action: String) {
    hide_quick(&app);
    show_main(&app);
    let _ = app.emit_to("main", "main:act", json!({ "hit": hit, "action": action }));
}

/// Start the query endpoint (named pipe) for other programs: see `totality-service/src/api.rs`.
#[cfg(windows)]
pub fn start_query_endpoint(app: &AppHandle, svc: Service) -> Option<totality_win::pipe::PipeServer> {
    use totality_service::api::{Api, Hooks, PIPE_NAME};
    let (a1, a2, a3, a4) = (app.clone(), app.clone(), app.clone(), app.clone());
    let api = std::sync::Arc::new(Api::new(svc, Hooks {
        show_quick: Box::new(move |q| show_quick(&a1, q)),
        show_item: Box::new(move |hit| reveal_in_main(&a2, hit)),
        show_main: Box::new(move || show_main(&a4)),
        windows: Box::new(move || {
            let vis = |label: &str| a3.get_webview_window(label).and_then(|w| w.is_visible().ok()).unwrap_or(false);
            let focused = a3.get_webview_window(QUICK).and_then(|w| w.is_focused().ok()).unwrap_or(false);
            json!({"main_visible": vis("main"), "quick_visible": vis(QUICK), "quick_focused": focused})
        }),
    }));
    totality_win::pipe::serve(PIPE_NAME, std::sync::Arc::new(move |req| api.handle(req))).ok()
}

/// Register a new global hotkey (`Ctrl+Alt+Space`-style text). The error says why it could not be.
#[tauri::command]
pub fn set_hotkey(app: AppHandle, accel: String) -> Result<(), String> {
    let r = register(&app, accel.trim());
    *shell(&app).hotkey_error.lock().unwrap() = r.clone().err().unwrap_or_default();
    r
}

/// Wait for the person to press a shortcut (the keys are read from Windows' raw keyboard input: the page never gets
/// some of them, like Alt+Space). Totality's own hotkey is released while waiting, because Windows gives a registered
/// hotkey's keys to its owner and nobody else would see them (so pressing the current shortcut again would do nothing).
/// It comes back when nothing was chosen; `set_hotkey` keeps or restores it too. `null` when they pressed Escape or
/// nothing came within 15 seconds.
#[tauri::command]
pub async fn capture_hotkey(app: AppHandle) -> Option<String> {
    #[cfg(windows)]
    {
        // one capture at a time: a second click while the first still waits must not start another
        static CAPTURING: AtomicBool = AtomicBool::new(false);
        if CAPTURING.swap(true, Ordering::SeqCst) {
            return None;
        }
        let gs = app.global_shortcut();
        let prev = shell(&app).hotkey.lock().unwrap().clone().and_then(|p| p.parse::<Shortcut>().ok());
        let _ = gs.unregister_all();
        let r = tauri::async_runtime::spawn_blocking(|| totality_win::hotkey_capture::capture(15)).await.ok().flatten();
        CAPTURING.store(false, Ordering::SeqCst);
        if r.is_none() {
            if let Some(p) = prev {
                let _ = gs.register(p);
            }
        }
        r
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Play the opening sound once, at the volume now saved (the volume slider in Settings uses it).
#[tauri::command]
pub fn preview_sound(app: AppHandle) {
    #[cfg(windows)]
    {
        totality_win::sound::set_volume(shell(&app).sound_volume());
        totality_win::sound::play_open();
    }
    #[cfg(not(windows))]
    let _ = app;
}

#[tauri::command]
pub fn app_prefs(app: AppHandle) -> Value {
    let sh = shell(&app);
    #[cfg(windows)]
    let autostart = totality_win::autostart::autostart_enabled();
    #[cfg(not(windows))]
    let autostart = false;
    json!({
        "hotkey": *sh.hotkey.lock().unwrap(),
        "hotkey_wanted": sh.wanted_hotkey(),
        "hotkey_error": *sh.hotkey_error.lock().unwrap(),
        "default_hotkey": DEFAULT_HOTKEY,
        "close_to_tray": sh.close_to_tray(),
        "sound": sh.sound_on(),
        "sound_volume": sh.sound_volume(),
        "autostart": autostart,
    })
}

#[tauri::command]
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        totality_win::autostart::set_autostart(enabled, &exe).map_err(|e| format!("could not change start with Windows: {e}"))
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err("Windows only".into())
    }
}

/// Quick window launcher: apps, Settings pages, tools and Totality's own commands that match the typed text.
/// Commands marked plain `async` run on Tauri's few worker threads (one per core) and hold one for as long as they take;
/// reading the Start menu can be slow, so this one runs on the blocking pool and cannot starve the search.
#[tauri::command]
pub async fn launcher_search(app: AppHandle, query: String) -> Result<Value, String> {
    let svc = shell(&app).svc.clone();
    tauri::async_runtime::spawn_blocking(move || json!(svc.launcher_search(&query))).await.map_err(|e| e.to_string())
}

/// The icon of an app in the launcher list (8-byte size header + RGBA, like thumbnails). Windows can be slow to give the
/// icon of a Store app, so it is asked for on the blocking pool too.
#[tauri::command]
pub async fn launcher_icon(app: AppHandle, id: String) -> Result<tauri::ipc::Response, String> {
    let svc = shell(&app).svc.clone();
    let bytes = tauri::async_runtime::spawn_blocking(move || svc.launcher_icon(&id)).await.map_err(|e| e.to_string())?;
    bytes.map(tauri::ipc::Response::new).map_err(|e| e.message)
}

/// Launch an entry of the list. `totality:...` entries are Totality's own commands; everything else goes to Windows.
#[tauri::command(async)]
pub fn launcher_run(app: AppHandle, id: String, admin: bool) -> Result<(), String> {
    if let Some(cmd) = id.strip_prefix("totality:") {
        match cmd {
            "open" => {
                hide_quick(&app);
                show_main(&app);
            }
            "settings" => {
                hide_quick(&app);
                show_main(&app);
                let _ = app.emit_to("main", "main:settings", ());
            }
            "rescan" => shell(&app).svc.rescan_all(),
            "quit" => quit_app(app.clone()),
            _ => return Err(format!("unknown Totality command {cmd}")),
        }
        return Ok(());
    }
    shell(&app).svc.launcher_run(&id, admin).map_err(|e| e.message)
}

/// A folder named in run mode (`> C:\Users`, `> "D:\My Files"`, `> %APPDATA%`) as a hit for Totality's own list; `None` when
/// the text is not a folder on a drive letter.
fn folder_hit_for(text: &str) -> Option<Value> {
    let t = text.trim().trim_matches('"');
    // %NAME% is expanded like the Run box does
    let mut expanded = String::new();
    let mut rest = t;
    while let Some(i) = rest.find('%') {
        expanded.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) if j > 0 && std::env::var(&after[..j]).is_ok() => {
                expanded.push_str(&std::env::var(&after[..j]).unwrap_or_default());
                rest = &after[j + 1..];
            }
            _ => {
                expanded.push('%');
                rest = after;
            }
        }
    }
    expanded.push_str(rest);
    if !std::path::Path::new(&expanded).is_dir() {
        return None;
    }
    let s = expanded.replace('/', "\\");
    let b = s.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
        return None;
    }
    let letter = (b[0] as char).to_ascii_uppercase();
    let parts: Vec<&str> = s[2..].split('\\').filter(|x| !x.is_empty()).collect();
    let name = parts.last().map(|x| x.to_string()).unwrap_or_else(|| format!("{letter}:"));
    Some(json!({"location": format!("pc:{letter}:"), "path": parts.join("/"), "name": name, "is_dir": true}))
}

/// Run mode (`> text`): start exactly the typed text, like the Win+R dialog, except that a folder opens in Totality's own
/// list (Windows would hand it to Explorer).
#[tauri::command(async)]
pub fn launcher_run_text(app: AppHandle, text: String, admin: bool) -> Result<(), String> {
    if let Some(hit) = folder_hit_for(&text) {
        reveal_in_main(&app, hit);
        return Ok(());
    }
    shell(&app).svc.launcher_run_text(&text, admin).map_err(|e| e.message)
}

#[cfg(test)]
mod folder_tests {
    use super::folder_hit_for;

    #[test]
    fn a_folder_typed_in_run_mode_becomes_a_place_in_block() {
        let tmp = std::env::temp_dir();
        let hit = folder_hit_for(&tmp.to_string_lossy()).expect("the temp folder is a folder");
        assert!(hit["location"].as_str().unwrap().starts_with("pc:") && hit["is_dir"] == true);
        // quotes and %NAME% work as in the Run box
        let quoted = format!("\"{}\"", tmp.to_string_lossy());
        assert_eq!(folder_hit_for(&quoted), Some(hit.clone()));
        assert_eq!(folder_hit_for("%TEMP%").map(|h| h["location"].clone()), Some(hit["location"].clone()));
        // not folders: a program, a file name, a missing folder, a relative path
        assert!(folder_hit_for("notepad").is_none());
        assert!(folder_hit_for("C:\\this folder does not exist 123").is_none());
        assert!(folder_hit_for(".").is_none());
    }
}

#[tauri::command]
pub fn quit_app(app: AppHandle) {
    shell(&app).quitting.store(true, Ordering::SeqCst);
    app.exit(0);
}

/// The main page has drawn its first frame (sidebar in, list or its placeholder): show the window now, if it
/// is still waiting to be shown at startup.
#[tauri::command]
pub fn main_ready(app: AppHandle) {
    if shell(&app).pending_show.swap(false, Ordering::SeqCst) {
        show_main(&app);
    }
}
