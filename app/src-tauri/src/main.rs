// Windows GUI app: no console window (the CLI is a separate binary).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appshell;
mod webguard;

use totality_service::{IndexStatus, ListedEntry, SearchHit, Location, PathRef, SResult, Service, ServiceError, SyncPair, TransferReq};
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::{Emitter, Manager, State};

struct App {
    svc: Service,
}

/// the named-pipe query endpoint; dropping it stops it
#[cfg(windows)]
struct QueryEndpoint(#[allow(dead_code)] totality_win::pipe::PipeServer);

type St<'a> = State<'a, App>;

#[tauri::command(async)]
fn list_locations(s: St) -> Vec<Location> {
    s.svc.list_locations()
}

#[tauri::command(async)]
fn quick_access(s: St) -> Vec<serde_json::Value> {
    s.svc.quick_access()
}

#[tauri::command(async)]
fn connect(s: St, location: String, writable: bool) -> SResult<String> {
    s.svc.connect(&location, writable)
}

#[tauri::command(async)]
fn disconnect(s: St, location: String) -> SResult<()> {
    s.svc.disconnect(&location)
}

#[tauri::command(async)]
fn open_image(s: St, path: String) -> SResult<String> {
    s.svc.open_image(&path)
}

#[tauri::command(async)]
fn vera_open(s: St, path: String, password: String, pim: Option<u32>, keyfiles: Option<Vec<String>>, writable: bool, protect_password: Option<String>, protect_pim: Option<u32>, truecrypt: Option<bool>) -> SResult<String> {
    s.svc.vera_open(&path, &password, pim.unwrap_or(0), &keyfiles.unwrap_or_default(), writable, protect_password.filter(|p| !p.is_empty()).map(|p| (p, protect_pim.unwrap_or(0))), truecrypt.unwrap_or(false))
}

#[tauri::command(async)]
fn vera_make_keyfile(s: St, path: String, len: Option<usize>) -> SResult<()> {
    s.svc.vera_make_keyfile(&path, len.unwrap_or(64))
}

#[tauri::command(async)]
fn vera_benchmark(s: St) -> serde_json::Value {
    s.svc.vera_benchmark()
}

#[tauri::command(async)]
fn recover_scan_start(s: St, source: String, partition: Option<usize>, deep: bool, carve: bool) -> SResult<u64> {
    s.svc.recover_scan_start(source, partition, deep, carve)
}

#[tauri::command(async)]
fn recover_scan_start_with(s: St, source: String, partition: Option<usize>, deep: bool, carve: bool, options: Option<serde_json::Value>) -> SResult<u64> {
    s.svc.recover_scan_start_with(source, partition, deep, carve, options.unwrap_or(serde_json::Value::Null))
}

#[tauri::command(async)]
fn recover_volumes_start(s: St, source: String, deep: bool) -> SResult<u64> {
    s.svc.recover_volumes_start(source, deep)
}

#[tauri::command(async)]
fn recover_raid_detect_start(s: St, disks: Vec<Option<String>>) -> SResult<u64> {
    s.svc.recover_raid_detect_start(disks)
}

#[tauri::command(async)]
fn recover_versions_start(s: St, source: String, partition: Option<usize>, options: Option<serde_json::Value>) -> SResult<u64> {
    s.svc.recover_versions_start(source, partition, options.unwrap_or(serde_json::Value::Null))
}

#[tauri::command(async)]
fn recover_sectors_start(s: St, id: u64, picks: Vec<usize>, unit: String, sector_size: u64, csv: bool) -> SResult<u64> {
    s.svc.recover_sectors_start(id, picks, unit, sector_size, csv)
}

#[tauri::command(async)]
fn recover_make_type(s: St, ext: String, dir: String) -> SResult<serde_json::Value> {
    s.svc.recover_make_type(&ext, &dir)
}

#[tauri::command(async)]
fn recover_test_type(s: St, types: String, file: String) -> SResult<serde_json::Value> {
    s.svc.recover_test_type(&types, &file)
}

#[tauri::command(async)]
fn recover_list(s: St, id: u64, filter: serde_json::Value, offset: usize, limit: usize) -> SResult<serde_json::Value> {
    s.svc.recover_query(id, &filter, offset, limit)
}

#[tauri::command(async)]
fn recover_pick(s: St, id: u64, filter: serde_json::Value) -> SResult<Vec<usize>> {
    s.svc.recover_pick_q(id, &filter)
}

#[tauri::command(async)]
fn recover_probe_start(s: St, id: u64, n: usize) -> SResult<u64> {
    s.svc.recover_probe_start(id, n)
}

#[tauri::command(async)]
fn recover_hex_start(s: St, id: u64, n: usize, offset: u64, len: u64) -> SResult<u64> {
    s.svc.recover_hex_start(id, n, offset, len)
}

#[tauri::command(async)]
fn recover_map_start(s: St, id: u64, cells: usize) -> SResult<u64> {
    s.svc.recover_map_start(id, cells)
}

#[tauri::command(async)]
fn recover_image_start(s: St, source: String, partition: Option<usize>, out: String, passes: u32, reverse: bool) -> SResult<u64> {
    s.svc.recover_image_start(source, partition, out, passes, reverse)
}

#[tauri::command(async)]
fn recover_save_scan(s: St, id: u64, path: String) -> SResult<()> {
    s.svc.recover_save_scan(id, &path)
}

#[tauri::command(async)]
fn recover_load_scan(s: St, path: String, source: Option<String>) -> SResult<serde_json::Value> {
    s.svc.recover_load_scan(&path, source)
}

#[tauri::command(async)]
fn recover_disks(s: St) -> Vec<serde_json::Value> {
    s.svc.recover_disks()
}

#[tauri::command(async)]
fn recover_health_start(s: St, source: String, volumes: Vec<(u64, u64)>) -> SResult<u64> {
    s.svc.recover_health_start(source, volumes)
}

#[tauri::command(async)]
fn recover_size(s: St, id: u64, picks: Vec<usize>) -> SResult<u64> {
    s.svc.recover_size(id, &picks)
}

#[tauri::command(async)]
fn recover_dest_check(s: St, id: u64, dest: String) -> SResult<serde_json::Value> {
    s.svc.recover_dest_check(id, &dest)
}

#[tauri::command(async)]
fn recover_items(s: St, id: u64, text: String, ratings: Vec<String>, deleted_only: bool, offset: usize, limit: usize) -> SResult<serde_json::Value> {
    s.svc.recover_items(id, &text, &ratings, deleted_only, offset, limit)
}

#[tauri::command(async)]
fn recover_copy_start(s: St, id: u64, picks: Vec<usize>, dest: String, partition: Option<usize>) -> SResult<u64> {
    s.svc.recover_copy_start(id, picks, dest, partition)
}

#[tauri::command(async)]
fn recover_cancel(s: St, id: u64) {
    s.svc.recover_cancel(id)
}

#[tauri::command(async)]
fn recover_forget(s: St, id: u64) {
    s.svc.recover_forget(id)
}

#[tauri::command(async)]
fn vera_choices(s: St) -> serde_json::Value {
    s.svc.vera_choices()
}

#[tauri::command(async)]
fn vera_create(s: St, req: totality_service::veraops::VeraCreate) -> SResult<()> {
    s.svc.vera_create(&req)
}

#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
fn vera_change_password(s: St, path: String, old_password: String, old_pim: Option<u32>, old_keyfiles: Option<Vec<String>>, new_password: String, new_pim: Option<u32>, new_keyfiles: Option<Vec<String>>, new_prf: Option<String>) -> SResult<()> {
    s.svc.vera_change_password(&path, &old_password, old_pim, &old_keyfiles, &new_password, new_pim, &new_keyfiles, new_prf)
}

#[tauri::command(async)]
fn vera_backup_header(s: St, path: String, dest: String) -> SResult<()> {
    s.svc.vera_backup_header(&path, &dest)
}

#[tauri::command(async)]
fn vera_restore_header(s: St, path: String, src: String, password: String, pim: Option<u32>, keyfiles: Option<Vec<String>>) -> SResult<()> {
    s.svc.vera_restore_header(&path, &src, &password, pim, &keyfiles)
}

#[tauri::command(async)]
fn vera_repair_header(s: St, path: String, password: String, pim: Option<u32>, keyfiles: Option<Vec<String>>) -> SResult<()> {
    s.svc.vera_repair_header(&path, &password, pim, &keyfiles)
}

#[tauri::command(async)]
fn vera_forget(s: St, path: String) -> SResult<()> {
    s.svc.vera_forget(&path)
}

#[tauri::command(async)]
fn vera_add(s: St, path: String) -> SResult<String> {
    s.svc.vera_add(&path)
}

#[tauri::command(async)]
fn forget_image(s: St, path: String) -> SResult<()> {
    s.svc.forget_image(&path)
}

#[tauri::command(async)]
fn list_dir(s: St, location: String, path: String) -> SResult<Vec<ListedEntry>> {
    s.svc.list_dir(&location, &path)
}

#[tauri::command(async)]
fn watch_dir(s: St, location: String, path: String, seq: u64) {
    s.svc.watch_dir(&location, &path, seq)
}

#[tauri::command(async)]
fn new_folder(s: St, location: String, path: String, name: String) -> SResult<()> {
    s.svc.new_folder(&location, &path, &name)
}

#[tauri::command(async)]
fn delete(s: St, location: String, path: String, names: Vec<String>) -> SResult<()> {
    s.svc.delete(&location, &path, &names)
}

#[tauri::command(async)]
fn check_conflicts(s: St, dst: PathRef, names: Vec<String>) -> SResult<Vec<String>> {
    s.svc.check_conflicts(&dst, &names)
}

#[tauri::command(async)]
fn move_items(s: St, req: TransferReq) -> SResult<Value> {
    s.svc.move_items(req)
}

#[tauri::command(async)]
fn start_transfer(s: St, req: TransferReq) -> SResult<u64> {
    s.svc.start_transfer(req)
}

#[tauri::command]
fn cancel(s: St, job: u64) {
    s.svc.cancel(job)
}

#[tauri::command(async)]
fn sync_preview(s: St, pair: SyncPair, force: bool) -> SResult<Value> {
    s.svc.sync_preview(&pair, force)
}

#[tauri::command(async)]
fn cloud_info(s: St) -> Value {
    s.svc.cloud_info()
}

#[tauri::command(async)]
fn cloud_install(s: St) -> SResult<()> {
    s.svc.cloud_install()
}

#[tauri::command(async)]
fn cloud_providers(s: St) -> SResult<Value> {
    s.svc.cloud_providers()
}

#[tauri::command(async)]
fn cloud_accounts(s: St) -> SResult<Value> {
    s.svc.cloud_accounts()
}

#[tauri::command(async)]
fn cloud_test(s: St, name: String, fresh: Option<bool>) -> SResult<Value> {
    s.svc.cloud_test(&name, fresh.unwrap_or(false))
}

#[tauri::command]
fn cloud_refresh(s: St, location: String) {
    s.svc.cloud_refresh(&location)
}

#[tauri::command(async)]
fn cloud_add(s: St, kind: String, name: Option<String>, params: Value, token: Option<String>, enc: Option<Value>, replace: Option<bool>) -> SResult<Value> {
    s.svc.cloud_add(&kind, name.as_deref(), &params, token.as_deref(), enc.as_ref(), replace.unwrap_or(false))
}

#[tauri::command(async)]
fn cloud_encrypt(s: St, parent: String, folder: String, password: String, salt: String) -> SResult<String> {
    s.svc.cloud_encrypt(&parent, &folder, &password, &salt)
}

#[tauri::command(async)]
fn cloud_authorize(s: St, kind: String) -> SResult<String> {
    s.svc.cloud_authorize(&kind)
}

#[tauri::command]
fn cloud_authorize_cancel(s: St) {
    s.svc.cloud_authorize_cancel()
}

#[tauri::command(async)]
fn cloud_remove(s: St, name: String) -> SResult<Vec<String>> {
    s.svc.cloud_remove(&name)
}

#[tauri::command(async)]
fn cloud_set_label(s: St, name: String, label: String) -> SResult<()> {
    s.svc.cloud_set_label(&name, &label)
}

#[tauri::command(async)]
fn pngstore_accounts(s: St) -> SResult<serde_json::Value> {
    s.svc.pngstore_accounts_json()
}

#[tauri::command(async)]
fn pngstore_add(s: St, name: String, label: String, path: String, provider_kind: String) -> SResult<()> {
    s.svc.pngstore_add(&name, &label, &path, &provider_kind)
}

#[tauri::command(async)]
fn pngstore_remove(s: St, name: String) -> SResult<()> {
    s.svc.pngstore_remove(&name)
}

#[tauri::command(async)]
fn pngstore_set_label(s: St, name: String, label: String) -> SResult<()> {
    s.svc.pngstore_set_label(&name, &label)
}

#[tauri::command(async)]
fn swarm_accounts(s: St) -> SResult<serde_json::Value> {
    s.svc.swarm_accounts_json()
}

#[tauri::command(async)]
fn swarm_add(s: St, name: String, label: String, services: Value) -> SResult<()> {
    s.svc.swarm_add(&name, &label, &services)
}

#[tauri::command(async)]
fn swarm_fetch_list(s: St, name: String) -> SResult<String> {
    s.svc.swarm_fetch_list(&name)
}

#[tauri::command(async)]
fn swarm_repair(s: St, name: String) -> SResult<String> {
    s.svc.swarm_repair(&name)
}

#[tauri::command(async)]
fn swarm_import(s: St, name: String, store: String) -> SResult<String> {
    s.svc.swarm_import(&name, &store)
}

#[tauri::command(async)]
fn swarm_remove(s: St, name: String) -> SResult<()> {
    s.svc.swarm_remove(&name)
}

#[tauri::command(async)]
fn swarm_set_label(s: St, name: String, label: String) -> SResult<()> {
    s.svc.swarm_set_label(&name, &label)
}

#[tauri::command(async)]
fn sync_run(s: St, pair: SyncPair, force: bool) -> SResult<u64> {
    s.svc.sync_run(&pair, force)
}

/// Raw file bytes (size-capped) for thumbnails; sent as a binary IPC response, not JSON.
#[tauri::command(async)]
fn read_bytes(s: St, location: String, path: String, max: Option<u64>) -> SResult<tauri::ipc::Response> {
    // 32 MB for thumbnails and previews; the viewer asks for more for audio and video on this PC (never above 512 MB)
    s.svc.read_bytes(&location, &path, max.unwrap_or(32 << 20).min(512 << 20)).map(tauri::ipc::Response::new)
}

/// Explorer's thumbnail for a file (HEIC, PDF, video...): 8-byte size header + RGBA.
#[tauri::command]
async fn shell_thumb(s: St<'_>, location: String, path: String) -> SResult<tauri::ipc::Response> {
    // Windows can take very long for one file (a cloud placeholder, a slow drive): not on Tauri's few worker threads
    let svc = s.svc.clone();
    tauri::async_runtime::spawn_blocking(move || svc.shell_thumb(&location, &path, 96 << 20)).await.map_err(|e| totality_service::ServiceError { kind: "Io".into(), message: e.to_string() })?.map(tauri::ipc::Response::new)
}

/// Explorer's file-type icon for an extension, same packing.
#[tauri::command]
async fn file_icon(s: St<'_>, ext: String) -> SResult<tauri::ipc::Response> {
    let svc = s.svc.clone();
    tauri::async_runtime::spawn_blocking(move || svc.file_icon(&ext)).await.map_err(|e| totality_service::ServiceError { kind: "Io".into(), message: e.to_string() })?.map(tauri::ipc::Response::new)
}

#[tauri::command(async)]
fn open_item(s: St, location: String, path: String, name: String, with: bool) -> SResult<()> {
    s.svc.open_item(&location, &path, &name, with)
}

// -- the quick window's action list ------------------------------------------------------------------------
#[tauri::command(async)]
fn run_item_as_admin(s: St, location: String, path: String, name: String) -> SResult<()> {
    s.svc.run_item_as_admin(&location, &path, &name)
}

#[tauri::command(async)]
fn edit_item(s: St, location: String, path: String, name: String) -> SResult<()> {
    s.svc.edit_item(&location, &path, &name)
}

/// With `name`, its folder opens with it selected; without, the folder `path` itself opens.
#[tauri::command(async)]
fn show_in_explorer(s: St, location: String, path: String, name: Option<String>) -> SResult<()> {
    s.svc.show_in_explorer(&location, &path, name.as_deref())
}

#[tauri::command(async)]
fn open_terminal(s: St, location: String, path: String, admin: bool) -> SResult<()> {
    s.svc.open_terminal(&location, &path, admin)
}

#[tauri::command(async)]
fn copy_files_to_clipboard(s: St, location: String, path: String, names: Vec<String>) -> SResult<()> {
    s.svc.copy_files_to_clipboard(&location, &path, &names)
}

/// Pin a folder to Totality's sidebar (false: it was pinned already).
#[tauri::command(async)]
fn add_pin(s: St, location: String, path: String) -> SResult<bool> {
    s.svc.add_pin(&location, &path)
}

#[tauri::command(async)]
fn remove_pin(s: St, location: String, path: String) -> SResult<()> {
    s.svc.remove_pin(&location, &path)
}

#[tauri::command(async)]
fn show_shortcut_target(s: St, location: String, path: String, name: String) -> SResult<()> {
    s.svc.show_shortcut_target(&location, &path, &name)
}

#[tauri::command(async)]
fn launcher_target(s: St, id: String) -> SResult<String> {
    s.svc.launcher_target(&id)
}

#[tauri::command(async)]
fn launcher_show_location(s: St, id: String) -> SResult<()> {
    s.svc.launcher_show_location(&id)
}

#[tauri::command(async)]
fn open_with_apps(s: St, name: String, all: Option<bool>) -> SResult<Value> {
    s.svc.open_with_apps(&name, all.unwrap_or(false))
}

#[tauri::command(async)]
fn set_default_app(s: St, name: String, app: Option<String>, program: Option<String>) -> SResult<()> {
    s.svc.set_default_app(&name, app.as_deref(), program.as_deref())
}

#[tauri::command(async)]
fn open_default_apps_settings(s: St) -> SResult<()> {
    s.svc.open_default_apps_settings()
}

#[tauri::command(async)]
fn open_with_program(s: St, location: String, path: String, name: String, program: String) -> SResult<()> {
    s.svc.open_with_program(&location, &path, &name, &program)
}

#[tauri::command(async)]
fn open_with_app(s: St, location: String, path: String, name: String, app: String) -> SResult<()> {
    s.svc.open_with_app(&location, &path, &name, &app)
}

/// Windows' Open with box, owned by the app window. `set_default`: only choose the default app.
#[tauri::command(async)]
fn open_with_dialog(s: St, window: tauri::WebviewWindow, location: String, path: String, name: String, set_default: bool) -> SResult<bool> {
    #[cfg(windows)]
    let owner = window.hwnd().map(|h| h.0 as isize).unwrap_or(0);
    #[cfg(not(windows))]
    let owner = {
        let _ = window;
        0
    };
    s.svc.open_with_dialog(&location, &path, &name, owner, set_default)
}

#[tauri::command(async)]
fn item_details(s: St, location: String, path: String, name: String) -> SResult<Value> {
    s.svc.item_details(&location, &path, &name)
}

#[tauri::command(async)]
fn set_item_attributes(s: St, location: String, path: String, name: String, readonly: bool, hidden: bool) -> SResult<()> {
    s.svc.set_item_attributes(&location, &path, &name, readonly, hidden)
}

#[tauri::command(async)]
fn item_checksums(s: St, location: String, path: String, name: String) -> SResult<Value> {
    s.svc.item_checksums(&location, &path, &name)
}

#[tauri::command(async)]
fn shell_menu_items(s: St, location: String, path: String, names: Vec<String>) -> SResult<Value> {
    s.svc.shell_menu_items(&location, &path, &names)
}

#[tauri::command(async)]
fn file_users(s: St, location: String, path: String, names: Vec<String>) -> SResult<Value> {
    s.svc.file_users(&location, &path, &names)
}

#[tauri::command(async)]
fn kill_process(s: St, pid: u32) -> SResult<()> {
    s.svc.kill_process(pid)
}

#[tauri::command(async)]
fn shell_menu_expand(s: St, session: u64, idx: u32) -> SResult<Value> {
    s.svc.shell_menu_expand(session, idx)
}

#[tauri::command(async)]
fn shell_menu_invoke(s: St, session: u64, id: u32) -> SResult<()> {
    s.svc.shell_menu_invoke(session, id)
}

#[tauri::command(async)]
fn recycle_bin_status(s: St) -> SResult<Value> {
    s.svc.recycle_bin_status()
}

#[tauri::command(async)]
fn list_recycle_bin(s: St) -> SResult<Value> {
    s.svc.list_recycle_bin()
}

#[tauri::command(async)]
fn recycle_bin_restore(s: St, name: String, original: String, deleted: Option<i64>) -> SResult<()> {
    s.svc.recycle_bin_restore(&name, &original, deleted)
}

#[tauri::command(async)]
fn recycle_bin_delete(s: St, name: String, original: String, deleted: Option<i64>) -> SResult<()> {
    s.svc.recycle_bin_delete(&name, &original, deleted)
}

#[tauri::command(async)]
fn trash_restore(s: St, id: u64) -> SResult<()> {
    s.svc.app_trash_restore(id)
}

#[tauri::command(async)]
fn trash_erase(s: St, id: u64) -> SResult<()> {
    s.svc.app_trash_erase(id)
}

#[tauri::command(async)]
fn delete_note(s: St, location: String) -> String {
    s.svc.delete_note(&location)
}

#[tauri::command(async)]
fn recycle_item_thumbnail(s: St, name: String, original: String, deleted: Option<i64>) -> SResult<tauri::ipc::Response> {
    s.svc.recycle_item_thumbnail(&name, &original, deleted).map(tauri::ipc::Response::new)
}

#[tauri::command(async)]
fn rename_item(s: St, location: String, path: String, old: String, new: String) -> SResult<()> {
    s.svc.rename_item(&location, &path, &old, &new)
}

#[tauri::command(async)]
fn item_stats(s: St, location: String, path: String, names: Vec<String>) -> SResult<Value> {
    s.svc.item_stats(&location, &path, &names)
}

/// Instant search over the connected disks' indexes (`location` None = all disks).
#[tauri::command]
fn search(s: St, location: Option<String>, query: String) -> Vec<SearchHit> {
    s.svc.search(location.as_deref(), &query, 200)
}

/// Search with a sort order and the total match count (`limit` is capped at 10 000).
#[tauri::command(async)]
fn search_page(s: St, location: Option<String>, query: String, sort: Option<String>, desc: Option<bool>, limit: Option<usize>) -> totality_service::SearchPage {
    s.svc.search_page(location.as_deref(), &query, sort.as_deref().unwrap_or("rank"), desc.unwrap_or(false), limit.unwrap_or(200))
}

/// Versions, memory and the state of every search index, for the About page and "Copy diagnostics".
#[tauri::command]
fn diagnostics(s: St) -> Value {
    s.svc.diagnostics()
}

/// The folder that holds settings, saved indexes and the disk-trash (the About page shows it in Totality's own list).
#[tauri::command]
fn data_folder(s: St) -> String {
    s.svc.dir().to_string_lossy().into_owned()
}

#[tauri::command]
fn index_status(s: St) -> Vec<IndexStatus> {
    s.svc.index_status()
}

#[tauri::command(async)]
fn set_index_live(s: St, location: String, on: bool) -> SResult<()> {
    s.svc.set_index_live(&location, on)
}

#[tauri::command]
fn rebuild_index(s: St, location: String) {
    s.svc.rescan(&location)
}

/// Start or stop PC drive indexes to match the settings (and the drives that are plugged in).
#[tauri::command(async)]
fn sync_pc_indexes(s: St) {
    s.svc.sync_pc_indexes()
}

/// PC drive letters that are to be indexed.
#[tauri::command]
fn index_drives(s: St) -> Vec<String> {
    s.svc.index_drives()
}

#[tauri::command]
fn get_settings(s: St) -> Value {
    s.svc.get_settings()
}

#[tauri::command]
fn set_settings(s: St, settings: Value) -> SResult<()> {
    s.svc.set_settings(settings)
}

#[tauri::command]
fn app_info(s: St) -> Value {
    #[cfg(windows)]
    let (admin, wt) = (totality_win::is_admin(), totality_win::actions::has_windows_terminal());
    #[cfg(not(windows))]
    let (admin, wt) = (false, false);
    json!({"admin": admin, "winfsp": s.svc.winfsp_installed(), "mount_supported": false, "version": env!("CARGO_PKG_VERSION"),
        "home": std::env::var("USERPROFILE").unwrap_or_default(), "windows_terminal": wt})
}

/// Restart elevated (UAC prompt), then quit this instance.
#[tauri::command]
fn relaunch_admin(app: tauri::AppHandle) -> SResult<()> {
    #[cfg(windows)]
    {
        totality_win::relaunch_elevated(&[]).map_err(ServiceError::from)?;
        app.exit(0);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Err(ServiceError { kind: "Apfs".into(), message: "Windows only".into() })
    }
}

/// The program used to be called Block (bundle id `local.block`): its WebView storage (thumbnail cache, the
/// remembered Quick Access list and action use) moves to the new id's folder, and start-with-Windows to the new name.
#[cfg(windows)]
fn migrate_from_block() {
    if let Some(base) = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from) {
        let (old, new) = (base.join("local.block"), base.join("local.totality"));
        if old.exists() && !new.exists() {
            let _ = std::fs::rename(&old, &new);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        totality_win::autostart::migrate_from_block(&exe);
    }
}

fn main() {
    // Tauri runs its commands on a tokio pool with one worker per core, and a command holds its worker for as long as it
    // takes; a few slow ones could hold them all and the search would never be answered. Many more workers make that
    // practically impossible, and idle ones cost nothing.
    std::env::set_var("TOKIO_WORKER_THREADS", "48");
    let launch = totality_service::cmdline::parse(&std::env::args().skip(1).collect::<Vec<_>>());
    #[cfg(windows)]
    if !launch.relaunch && appshell::hand_over(&launch) {
        return; // a running Totality (elevated or not) has the request
    }
    #[cfg(windows)]
    migrate_from_block();
    tauri::Builder::default()
        // must be the first plugin: a second launch is handed to the running instance and exits
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| appshell::second_launch(app, &totality_service::cmdline::parse(&args[1..]))))
        .plugin(tauri_plugin_dialog::init())
        .plugin(appshell::hotkey_plugin())
        .setup(move |app| {
            let handle = app.handle().clone();
            #[cfg(windows)]
            let dir = totality_win::app_dir();
            #[cfg(not(windows))]
            let dir = std::env::var_os("APPDATA").map_or_else(|| std::path::PathBuf::from("."), std::path::PathBuf::from).join("Totality");
            let h2 = handle.clone();
            let svc = Service::new(dir, Arc::new(move |ev, payload| {
                let _ = h2.emit(ev, payload);
            }));
            // index the PC drives in the background (saved copies load at once)
            let boot = svc.clone();
            std::thread::spawn(move || {
                boot.sync_pc_indexes();
                boot.apply_default_skips_once();
            });
            app.manage(appshell::Shell::new(svc.clone()));
            app.manage(App { svc });
            #[cfg(windows)]
            {
                // free space: Windows sends no message when it changes, so it is read while the main window shows
                let h4 = handle.clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(std::time::Duration::from_secs(3));
                    let shows = h4.get_webview_window("main").is_some_and(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false));
                    if shows {
                        let sizes: Vec<Value> = totality_win::list_pc_drives().into_iter().map(|d| json!({"id": format!("pc:{}", d.letter), "free": d.free, "total": d.total})).collect();
                        let _ = h4.emit("space:changed", sizes);
                    }
                });
                // USB plug/unplug: window message, debounced (it fires several times per event)
                let gen = Arc::new(std::sync::atomic::AtomicU64::new(0));
                let h3 = handle.clone();
                if let Some(w) = app.get_webview_window("main") {
                    if let Ok(hwnd) = w.hwnd() {
                        let _ = totality_win::watch_device_changes(hwnd.0 as isize, move || {
                            let n = gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                            let (gen, h) = (gen.clone(), h3.clone());
                            std::thread::spawn(move || {
                                std::thread::sleep(std::time::Duration::from_millis(600));
                                if gen.load(std::sync::atomic::Ordering::SeqCst) == n {
                                    let _ = h.emit("locations:changed", json!({"reason": "device"}));
                                }
                            });
                        });
                    }
                }
            }
            appshell::setup(app, &launch)?;
            #[cfg(windows)]
            if let Some(server) = appshell::start_query_endpoint(app.handle(), app.state::<App>().svc.clone()) {
                app.manage(QueryEndpoint(server)); // kept alive for the whole run
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_locations,
            connect,
            disconnect,
            open_image,
            forget_image,
            open_with_apps,
            open_with_app,
            set_default_app,
            open_with_program,
            open_default_apps_settings,
            open_with_dialog,
            recover_scan_start,
            recover_scan_start_with,
            recover_list,
            recover_pick,
            recover_dest_check,
            recover_size,
            recover_health_start,
            recover_disks,
            recover_probe_start,
            recover_hex_start,
            recover_map_start,
            recover_image_start,
            recover_save_scan,
            recover_load_scan,
            recover_volumes_start,
            recover_raid_detect_start,
            recover_versions_start,
            recover_sectors_start,
            recover_make_type,
            recover_test_type,
            recover_items,
            recover_copy_start,
            recover_cancel,
            recover_forget,
            item_details,
            set_item_attributes,
            item_checksums,
            vera_open,
            vera_choices,
            vera_make_keyfile,
            vera_benchmark,
            vera_create,
            vera_change_password,
            vera_backup_header,
            vera_restore_header,
            vera_repair_header,
            vera_forget,
            vera_add,
            list_dir,
            watch_dir,
            new_folder,
            delete,
            check_conflicts,
            start_transfer,
            move_items,
            cancel,
            sync_preview,
            sync_run,
            cloud_info,
            cloud_providers,
            cloud_accounts,
            cloud_test,
            cloud_refresh,
            cloud_add,
            cloud_encrypt,
            cloud_authorize,
            cloud_authorize_cancel,
            cloud_remove,
            cloud_set_label,
            cloud_install,
            pngstore_accounts,
            pngstore_add,
            pngstore_remove,
            pngstore_set_label,
            swarm_accounts,
            swarm_add,
            swarm_fetch_list,
            swarm_repair,
            swarm_import,
            swarm_remove,
            swarm_set_label,
            search,
            search_page,
            read_bytes,
            open_item,
            run_item_as_admin,
            edit_item,
            show_in_explorer,
            open_terminal,
            copy_files_to_clipboard,
            launcher_target,
            launcher_show_location,
            add_pin,
            remove_pin,
            show_shortcut_target,
            recycle_bin_status,
            list_recycle_bin,
            recycle_bin_restore,
            recycle_bin_delete,
            recycle_item_thumbnail,
            trash_restore,
            trash_erase,
            delete_note,
            shell_menu_items,
            shell_menu_expand,
            file_users,
            kill_process,
            quick_access,
            shell_menu_invoke,
            rename_item,
            item_stats,
            shell_thumb,
            file_icon,
            index_status,
            diagnostics,
            data_folder,
            rebuild_index,
            set_index_live,
            sync_pc_indexes,
            index_drives,
            get_settings,
            set_settings,
            app_info,
            relaunch_admin,
            appshell::hide_quick_window,
            appshell::main_ready,
            webguard::page_alive,
            appshell::toggle_fill,
            appshell::show_in_main,
            appshell::act_in_main,
            appshell::set_hotkey,
            appshell::capture_hotkey,
            appshell::app_prefs,
            appshell::preview_sound,
            appshell::set_autostart,
            appshell::quit_app,
            appshell::launcher_search,
            appshell::launcher_icon,
            appshell::launcher_run,
            appshell::launcher_run_text
        ])
        .run(tauri::generate_context!())
        .expect("error while running the application");
}
