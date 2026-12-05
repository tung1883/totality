//! Deleting from disks, vaults, cloud accounts and stores. Each place keeps its own deleted items, and a list on this
//! PC remembers where they came from, so the Recycle Bin can bring them back.
//!
//! | Deleted from | Goes to |
//! |---|---|
//! | Mac disk or disk image | the volume's own `.Trashes/<user>` (the Mac shows it in its Trash) |
//! | vault | `.totality-trash` inside the vault |
//! | cloud account with a trash of its own | that trash |
//! | other cloud account, PNG store, Swarm | `.totality-trash` in the same place |
use crate::{clean_rel, join, parse_loc, unique_name, Loc, SResult, Service, ServiceError, SharedVol, Vol};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use totality_transfer::common::key;
use totality_transfer::session::{CancelToken, NoProgress};
use totality_core::Error;
use totality_sync::Remote;

const LIST: &str = "trash.json";
const FOLDER: &str = ".totality-trash";

/// One deleted item.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Trashed {
    pub id: u64,
    /// `disk` (Mac disk or image) | `vault` | `cloud` | `pngstore` | `swarm` | `provider` (the cloud service's own trash)
    pub kind: String,
    pub location: String,
    /// the volume's own id (disks and vaults): a Mac disk gets another location id when it is plugged in again
    pub volume: String,
    /// what the location was called when the item was deleted
    pub label: String,
    /// the folder it was deleted from
    pub folder: String,
    pub name: String,
    /// where it is now: a path on that volume or account; for a PNG store the trash folder; empty for `provider`
    pub at: String,
    pub is_dir: bool,
    pub size: u64,
    /// unix milliseconds
    pub deleted: i64,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// `name`, or the first `name (2)`, `name (3)`... for which `taken` says no.
fn free_name(name: &str, mut taken: impl FnMut(&str) -> SResult<bool>) -> SResult<String> {
    let mut seen = HashSet::new();
    let mut n = name.to_string();
    while taken(&n)? {
        seen.insert(key(&n).to_lowercase());
        n = unique_name(&seen, name);
    }
    Ok(n)
}

impl Service {
    fn trash_items(&self) -> Vec<Trashed> {
        std::fs::read(self.inner.dir.join(LIST)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Change the list under its lock and write it whole (to a file beside it first, so it is never half written).
    fn edit_trash_list(&self, f: impl FnOnce(&mut Vec<Trashed>)) -> SResult<()> {
        let _one = self.inner.trash_list.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut items = self.trash_items();
        f(&mut items);
        let tmp = self.inner.dir.join("trash.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&items).map_err(|e| ServiceError::new("Io", e.to_string()))?)?;
        std::fs::rename(&tmp, self.inner.dir.join(LIST))?;
        Ok(())
    }

    fn remember(&self, mut new: Vec<Trashed>) -> SResult<()> {
        self.edit_trash_list(|items| {
            let mut id = items.iter().map(|i| i.id).max().unwrap_or(0);
            for n in &mut new {
                id += 1;
                n.id = id;
            }
            items.append(&mut new);
        })
    }

    fn forget(&self, id: u64) -> SResult<()> {
        self.edit_trash_list(|items| items.retain(|i| i.id != id))
    }

    fn label_of(&self, location: &str) -> String {
        self.list_locations().into_iter().find(|l| l.id == location).map_or_else(|| location.to_string(), |l| l.label)
    }

    /// What deleting in `location` will do, for the question asked before it.
    pub fn delete_note(&self, location: &str) -> String {
        match parse_loc(location) {
            Ok(Loc::Pc(_)) => "The selected items are moved to the Recycle Bin.".into(),
            Ok(Loc::Disk(..) | Loc::Image(_)) => "The selected items are moved to the Trash on this disk. You can bring them back from the Recycle bin, or from the Trash on a Mac. They keep using space on the disk until deleted from there.".into(),
            Ok(Loc::Vera) => "The selected items are moved to a trash folder inside the vault, so they stay encrypted. You can bring them back from the Recycle bin. They keep using space in the vault until deleted from there.".into(),
            Ok(Loc::Cloud) if self.rclone().is_ok_and(|r| r.deletes_to_trash(location.trim_start_matches(totality_cloud::PREFIX))) => {
                "The selected items go to this service's own trash. Restore or empty them on its website or app.".into()
            }
            _ => "The selected items are moved to a .totality-trash folder in the same place. You can bring them back from the Recycle bin.".into(),
        }
    }

    pub(crate) fn delete_elsewhere(&self, location: &str, path: &str, names: &[String]) -> SResult<()> {
        let base = clean_rel(path)?;
        if names.iter().any(|n| n.is_empty() || n == "." || n == ".." || n.contains(['/', '\\'])) {
            return Err(ServiceError::new("Apfs", "Select something first."));
        }
        let label = self.label_of(location);
        let item = |kind: &str, volume: &str, name: &str, at: String, is_dir: bool, size: u64| Trashed {
            id: 0,
            kind: kind.into(),
            location: location.into(),
            volume: volume.into(),
            label: label.clone(),
            folder: base.clone(),
            name: name.into(),
            at,
            is_dir,
            size,
            deleted: now_ms(),
        };
        let stamp = totality_sync::stamp_now();
        match parse_loc(location)? {
            Loc::Pc(_) => unreachable!("PC files go to the Windows Recycle Bin"),
            Loc::Cloud => {
                let listing = self.cloud_list_now(location, &base)?;
                let found = |n: &str| listing.iter().find(|e| e.name == n).map_or((false, 0), |e| (e.is_dir, e.size));
                let own_trash = self.rclone()?.deletes_to_trash(location.trim_start_matches(totality_cloud::PREFIX));
                // already in our trash folder (browsed to by hand): delete it rather than move it into the folder again
                let inside = base == FOLDER || base.starts_with(&format!("{FOLDER}/"));
                let bin = join(FOLDER, &stamp);
                for n in names {
                    let rc = self.cloud_remote(location)?;
                    let one = std::slice::from_ref(n);
                    let r = if own_trash || inside { rc.delete_items(&base, one) } else { rc.move_to_trash(&base, one, &bin) };
                    self.cloud_refresh(location);
                    r?;
                    if !inside {
                        let (is_dir, size) = found(n);
                        let (kind, at) = if own_trash { ("provider", String::new()) } else { ("cloud", join(&bin, n)) };
                        self.remember(vec![item(kind, "", n, at, is_dir, size)])?;
                    }
                }
            }
            Loc::PngStore | Loc::Swarm => {
                let png = matches!(parse_loc(location)?, Loc::PngStore);
                let listing = self.list_dir(location, &base)?;
                let bin = join(FOLDER, &stamp);
                for n in names {
                    let one = std::slice::from_ref(n);
                    if png {
                        let r = self.pngstore_remote(location)?.trash(one, &base, &bin);
                        self.pngstore_refresh(location);
                        r?;
                    } else {
                        let r = self.swarm_remote(location)?.trash(one, &base, &bin);
                        self.swarm_refresh(location);
                        r?;
                    }
                    let (is_dir, size) = listing.iter().find(|e| &e.name == n).map_or((false, 0), |e| (e.is_dir, e.size));
                    let (kind, at) = if png { ("pngstore", bin.clone()) } else { ("swarm", join(&bin, n)) };
                    self.remember(vec![item(kind, "", n, at, is_dir, size)])?;
                }
            }
            kind => {
                let vault = matches!(kind, Loc::Vera);
                let shared = self.vol(location)?;
                let writing = shared.write_turn();
                let mut vol = shared.lock().unwrap();
                if !vol.writable() {
                    return Err(Error::ReadOnly.into());
                }
                let volume = vol.identity().0;
                // (from, to, record)
                let mut plan = Vec::new();
                for n in names {
                    let from = join(&base, n);
                    let Some((_, e)) = vol.stat(&from)? else { return Err(ServiceError::new("Io", format!("“{n}” is no longer there."))) };
                    let bin = if vault { join(FOLDER, &stamp) } else { vol.mac_trash(&from)? };
                    let to = join(&bin, &free_name(n, |c| Ok(vol.stat(&join(&bin, c))?.is_some()))?);
                    let record = item(if vault { "vault" } else { "disk" }, &volume, n, to.clone(), e.is_dir(), e.size);
                    plan.push((from, to, record));
                }
                if vol.as_fs().is_some() {
                    // one by one, each remembered as soon as it has moved
                    for (from, to, record) in &plan {
                        vol.relocate(&[(from.clone(), to.clone())])?;
                        self.remember(vec![record.clone()])?;
                    }
                } else {
                    let moves: Vec<(String, String)> = plan.iter().map(|p| (p.0.clone(), p.1.clone())).collect();
                    match vol.relocate(&moves) {
                        Ok(()) => self.remember(plan.iter().map(|p| p.2.clone()).collect())?,
                        // a Mac system volume that counts folder sizes: moving is not supported there, so as before a
                        // copy is kept on this PC and the item is removed
                        Err(e) if e.is_unsupported() && !vault => self.copy_out_and_delete(vol.as_mut(), &base, names, &stamp)?,
                        Err(e) => return Err(e.into()),
                    }
                }
                drop(vol);
                drop(writing);
                self.index_refresh(location, plan.into_iter().map(|p| p.0).collect());
            }
        }
        Ok(())
    }

    fn copy_out_and_delete(&self, vol: &mut dyn Vol, base: &str, names: &[String], stamp: &str) -> SResult<()> {
        // expand folders to the files inside, so the PC keeps a copy of everything
        let mut keep: Vec<String> = Vec::new();
        for n in names {
            keep.push(n.clone());
            if vol.stat(&join(base, n))?.is_some_and(|(_, e)| e.is_dir()) {
                let sub = vol.tree(&join(base, n))?;
                keep.extend(sub.values().map(|e| join(n, &e.name)));
            }
        }
        let keep_dir = self.trash_dir().join(stamp);
        vol.remote().pull(&keep, &keep_dir, base, &BTreeMap::new(), &NoProgress, &CancelToken::new())?;
        vol.remote().delete(names, base)?;
        Ok(())
    }

    /// The disk or vault an item is on, wherever it is connected now.
    fn volume_of(&self, item: &Trashed) -> SResult<(String, SharedVol)> {
        let mut ids: Vec<String> = self.inner.vols.lock().unwrap().keys().cloned().collect();
        ids.sort_by_key(|id| id != &item.location); // the same place first
        for id in ids {
            let Ok(vol) = self.vol(&id) else { continue };
            if vol.lock().unwrap().identity().0 == item.volume {
                return Ok((id, vol));
            }
        }
        Err(ServiceError::new("NotConnected", format!("Open “{}” first.", item.label)))
    }

    /// The deleted items for the Recycle Bin, newest first.
    pub fn app_trash(&self) -> Vec<Value> {
        let mut items = self.trash_items();
        items.sort_by_key(|i| std::cmp::Reverse((i.deleted, i.id)));
        items
            .into_iter()
            .map(|i| {
                let from = if i.folder.is_empty() { i.label.clone() } else { format!("{} › {}", i.label, i.folder.replace('/', " › ")) };
                json!({"app_id": i.id, "name": i.name, "original": from, "deleted": i.deleted, "is_dir": i.is_dir, "size": i.size, "provider": i.kind == "provider"})
            })
            .collect()
    }

    /// Put a deleted item back where it was; when something else has its name now, it comes back as `name (2)`.
    pub fn app_trash_restore(&self, id: u64) -> SResult<()> {
        let Some(i) = self.trash_items().into_iter().find(|i| i.id == id) else { return Err(ServiceError::new("Io", "That item is no longer listed.")) };
        let gone = || ServiceError::new("Io", format!("“{}” is no longer in the trash.", i.name));
        match i.kind.as_str() {
            "provider" => return Err(ServiceError::new("Unsupported", format!("This is in the trash of “{}”. Restore it on the service's website or app.", i.label))),
            "cloud" => {
                let at = clean_rel(&i.at)?;
                let (bin, name) = at.rsplit_once('/').unwrap_or(("", &at));
                if !self.cloud_list_now(&i.location, bin)?.iter().any(|e| e.name == name) {
                    self.forget(id)?;
                    return Err(gone());
                }
                // the folder it came from may be gone: then nothing in it is taken
                let there = self.cloud_list_now(&i.location, &i.folder).unwrap_or_default();
                let target = free_name(&i.name, |c| Ok(there.iter().any(|e| key(&e.name).eq_ignore_ascii_case(&key(c)))))?;
                let r = self.cloud_remote(&i.location)?.rename(&at, &join(&i.folder, &target));
                self.cloud_refresh(&i.location);
                r?;
            }
            "pngstore" => {
                let r = self.pngstore_remote(&i.location)?.restore(&join(&i.folder, &i.name), &i.at);
                self.pngstore_refresh(&i.location);
                r?;
            }
            "swarm" => {
                let back = join(&i.folder, &i.name);
                if self.list_dir(&i.location, &i.folder)?.iter().any(|e| e.name == i.name) {
                    return Err(ServiceError::new("Io", "An item with that name is there again; move or rename it first."));
                }
                // a swarm "move" is a change of names in its list
                self.swarm_move(&i.location, &i.at, &back)?;
                self.swarm_refresh(&i.location);
            }
            _ => {
                let (location, shared) = self.volume_of(&i)?;
                let writing = shared.write_turn();
                let mut vol = shared.lock().unwrap();
                if !vol.writable() {
                    return Err(Error::ReadOnly.into());
                }
                if vol.stat(&i.at)?.is_none() {
                    self.forget(id)?;
                    return Err(gone());
                }
                let target = free_name(&i.name, |c| Ok(vol.stat(&join(&i.folder, c))?.is_some()))?;
                let to = join(&i.folder, &target);
                vol.relocate(&[(i.at.clone(), to.clone())])?;
                drop(vol);
                drop(writing);
                self.index_refresh(&location, vec![to]);
            }
        }
        self.forget(id)
    }

    /// Delete an item from its trash for good. For a service's own trash it only leaves this list.
    pub fn app_trash_erase(&self, id: u64) -> SResult<()> {
        let Some(i) = self.trash_items().into_iter().find(|i| i.id == id) else { return Ok(()) };
        let at = clean_rel(&i.at)?;
        let (bin, name) = at.rsplit_once('/').unwrap_or(("", &at));
        // nothing outside a trash folder is ever deleted from here, whatever the list says
        let in_trash = at.starts_with(".Trashes/") || at.starts_with(&format!("{FOLDER}/")) || at == FOLDER;
        if i.kind != "provider" && !in_trash {
            return Err(ServiceError::new("Io", "That item is not in a trash folder."));
        }
        match i.kind.as_str() {
            "provider" => {}
            "cloud" => {
                if self.cloud_list_now(&i.location, bin)?.iter().any(|e| e.name == name) {
                    let r = self.cloud_remote(&i.location)?.delete_items(bin, &[name.to_string()]);
                    self.cloud_refresh(&i.location);
                    r?;
                }
            }
            "pngstore" => self.pngstore_remote(&i.location)?.erase(&join(&i.folder, &i.name), &i.at)?,
            "swarm" => {
                let mut remote = self.swarm_remote(&i.location)?;
                let tree = remote.tree("")?;
                let files: Vec<String> = tree.values().filter(|e| !e.is_dir() && (e.name == at || e.name.starts_with(&format!("{at}/")))).map(|e| e.name.clone()).collect();
                remote.delete(&files, "")?;
                self.swarm_refresh(&i.location);
            }
            _ => {
                let (_, shared) = self.volume_of(&i)?;
                let _writing = shared.write_turn();
                let mut vol = shared.lock().unwrap();
                if !vol.writable() {
                    return Err(Error::ReadOnly.into());
                }
                if vol.stat(&at)?.is_some() {
                    vol.remote().delete(&[name.to_string()], bin)?;
                }
            }
        }
        self.forget(id)
    }
}
