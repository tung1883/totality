//! Moves files in and out: pieces go to every service, several bots at a time. Ported from fileswarm.

use crate::crypto::Vault;
use crate::manifest_db::{FileManifest, ManifestDb, Part};
use crate::providers::{ChunkRef, SwarmProvider};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};
use totality_core::{Error, Result};
use totality_transfer::common::{key, Entry};
use totality_transfer::session::{CancelToken, Phase, Progress, ProgressInfo};

/// Discord takes files up to 10 MiB, and Telegram gives bots back files up to 20 MB.
pub const PART_SIZE: u64 = 8 * 1024 * 1024;
/// Pieces fetched at the same time.
const WINDOW: usize = 4;

pub struct SwarmOrchestrator {
    pub db: ManifestDb,
    pub(crate) providers: Vec<Arc<dyn SwarmProvider>>,
    pub(crate) vault: Vault,
    pub(crate) part_size: u64,
}

/// What [`SwarmOrchestrator::repair`] found and did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Repair {
    pub files: usize,
    /// copies the services no longer have
    pub lost: usize,
    /// copies made anew
    pub restored: usize,
    /// pieces that no service has any more
    pub gone: usize,
    pub problems: Vec<String>,
}

/// Where the plain bytes of a piece come from.
#[derive(Clone, Copy)]
enum Source<'a> {
    /// the file on this PC
    File(&'a Path),
    /// a copy another service holds
    Copies,
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A name that says nothing about what it holds.
pub(crate) fn random_name() -> String {
    hex(&rand::random::<[u8; 16]>())
}

fn hash_file(path: &Path, cancel: &CancelToken) -> Result<(u64, String)> {
    let mut file = std::fs::File::open(path)?;
    let (mut hash, mut size) = (Sha256::new(), 0u64);
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        cancel.check()?;
        let n = file.read(&mut buffer)?;
        if n == 0 {
            return Ok((size, hex(&hash.finalize())));
        }
        hash.update(&buffer[..n]);
        size += n as u64;
    }
}

fn read_part(path: &Path, offset: u64, length: u64) -> Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut out = vec![0u8; length as usize];
    file.read_exact(&mut out)?;
    Ok(out)
}

impl SwarmOrchestrator {
    pub fn new(db: ManifestDb, providers: Vec<Arc<dyn SwarmProvider>>, passphrase: &str) -> Self {
        Self { db, providers, vault: Vault::new(passphrase), part_size: PART_SIZE }
    }

    /// Smaller pieces, for tests.
    pub fn with_part_size(mut self, bytes: u64) -> Self {
        self.part_size = bytes.max(1);
        self
    }

    fn provider(&self, name: &str) -> Option<&Arc<dyn SwarmProvider>> {
        self.providers.iter().find(|p| p.name() == name)
    }

    /// Stores a file on every service. Pieces that an interrupted upload of the same file left behind are not
    /// sent again. Succeeds when every piece is on at least one service.
    pub fn upload_file(&self, local: &Path, remote_key: &str, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        let (bytes, sha256) = hash_file(local, cancel)?;
        let count = bytes.div_ceil(self.part_size) as usize;
        let before = self.db.get(remote_key)?;
        let same = before.as_ref().is_some_and(|m| m.sealed && m.sha256 == sha256 && m.part_size == self.part_size && m.parts.len() == count);
        let mut manifest = match &before {
            Some(m) if same => m.clone(),
            _ => FileManifest {
                key: remote_key.to_string(),
                bytes,
                sha256,
                part_size: self.part_size,
                parts: (0..count).map(|i| Part { size: self.part_size.min(bytes - i as u64 * self.part_size), copies: Vec::new() }).collect(),
                partial: count > 0,
                sealed: true,
                updated: 0,
                deleted: false,
            },
        };
        // a complete older version stays listed until the new one is complete too
        let replaces = before.filter(|m| !same && !m.partial);
        let save = replaces.is_none();
        if save {
            self.db.put(&manifest)?;
        }
        let outcome = self.fill(&mut manifest, Source::File(local), save, progress, cancel).and_then(|errors| {
            let missing = manifest.parts.iter().filter(|p| p.copies.is_empty()).count();
            if missing == 0 {
                Ok(())
            } else {
                Err(Error::apfs(format!("swarm: {missing} of {count} pieces could not be stored, copy the file again to continue: {}", errors.join("; "))))
            }
        });
        if let Err(e) = outcome {
            if !save {
                let _ = self.discard(&manifest);
            }
            return Err(e);
        }
        manifest.partial = false;
        self.db.put(&manifest)?;
        if let Some(old) = replaces {
            let _ = self.discard(&old);
        }
        Ok(())
    }

    /// Gives every piece a copy on every service that lacks one. Each service has its own queue, worked by
    /// one thread for each of its bots. Returns what went wrong, without repeats.
    fn fill(&self, manifest: &mut FileManifest, source: Source<'_>, save: bool, progress: &dyn Progress, cancel: &CancelToken) -> Result<Vec<String>> {
        // deriving the key is slow: do it once, before the threads start
        if manifest.sealed {
            self.vault.naming_key()?;
        }
        let queues: Vec<Mutex<VecDeque<usize>>> = self
            .providers
            .iter()
            .map(|p| {
                // unsealed pieces (taken over from fileswarm) never go where others can see them
                let allowed = manifest.sealed || !p.public();
                Mutex::new((0..manifest.parts.len()).filter(|&i| allowed && !manifest.parts[i].copies.iter().any(|c| c.provider() == p.name())).collect())
            })
            .collect();
        let sizes: Vec<u64> = manifest.parts.iter().map(|p| p.size).collect();
        let known: Vec<Vec<ChunkRef>> = manifest.parts.iter().map(|p| p.copies.clone()).collect();
        let (sealed, part_size) = (manifest.sealed, manifest.part_size);
        let mut errors = BTreeSet::new();
        let mut broken = None;
        std::thread::scope(|scope| {
            let (send, results) = mpsc::channel::<(usize, Result<ChunkRef>)>();
            for (provider, queue) in self.providers.iter().zip(&queues) {
                for _ in 0..provider.bots() {
                    let (send, sizes, known) = (send.clone(), &sizes, &known);
                    scope.spawn(move || loop {
                        if cancel.is_cancelled() {
                            return;
                        }
                        let indices: Vec<usize> = {
                            let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                            let n = provider.batch().min(q.len());
                            q.drain(..n).collect()
                        };
                        if indices.is_empty() {
                            return;
                        }
                        let mut pieces = Vec::new();
                        let mut loaded = Vec::new();
                        for &i in &indices {
                            let plain = match source {
                                Source::File(path) => read_part(path, i as u64 * part_size, sizes[i]),
                                Source::Copies => self.fetch(&known[i], sealed),
                            };
                            match plain.and_then(|d| if sealed { self.vault.seal(&d) } else { Ok(d) }) {
                                Ok(data) => {
                                    pieces.push((random_name(), data));
                                    loaded.push(i);
                                }
                                Err(e) => drop(send.send((i, Err(e)))),
                            }
                        }
                        if !pieces.is_empty() {
                            for (i, result) in loaded.into_iter().zip(provider.upload(&pieces)) {
                                drop(send.send((i, result)));
                            }
                        }
                    });
                }
            }
            drop(send);
            // this thread alone writes the list and reports progress
            for (index, result) in results {
                match result {
                    Ok(copy) => manifest.parts[index].copies.push(copy),
                    Err(e) => drop(errors.insert(e.to_string())),
                }
                if save {
                    if let Err(e) = self.db.put(manifest) {
                        broken = Some(e);
                    }
                }
                progress.update(&ProgressInfo {
                    phase: Phase::Copying,
                    bytes_done: manifest.parts.iter().filter(|p| !p.copies.is_empty()).map(|p| p.size).sum(),
                    bytes_total: manifest.bytes,
                    files_done: 0,
                    files_total: 1,
                    current: &manifest.key,
                });
            }
        });
        if let Some(e) = broken {
            return Err(e);
        }
        cancel.check()?;
        Ok(errors.into_iter().collect())
    }

    /// One piece, from whichever service gives it first.
    fn fetch(&self, copies: &[ChunkRef], sealed: bool) -> Result<Vec<u8>> {
        let mut last = Error::apfs("swarm: no service has this piece");
        for copy in copies {
            let Some(provider) = self.provider(copy.provider()) else { continue };
            match provider.download(copy).and_then(|d| if sealed { self.vault.open(&d) } else { Ok(d) }) {
                Ok(data) => return Ok(data),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Writes a stored file to `dest`, which appears only when the whole file arrived and is the one that
    /// was stored. Only a few pieces are in memory at a time.
    pub fn download_file(&self, remote_key: &str, dest: &Path, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        let manifest = self.db.get(remote_key)?.ok_or_else(|| Error::apfs(format!("swarm: not found: {remote_key}")))?;
        if manifest.partial {
            return Err(Error::apfs(format!("swarm: {remote_key} was never stored completely, copy it there again")));
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut name = dest.file_name().unwrap_or_default().to_os_string();
        name.push(".partial");
        let partial = dest.with_file_name(name);
        let sealed = manifest.sealed;
        let result = (|| {
            let mut out = std::fs::File::create(&partial)?;
            let mut hash = Sha256::new();
            let mut done = 0u64;
            for group in manifest.parts.chunks(WINDOW) {
                cancel.check()?;
                let fetched: Vec<Result<Vec<u8>>> = std::thread::scope(|scope| {
                    let threads: Vec<_> = group
                        .iter()
                        .enumerate()
                        .map(|(i, part)| {
                            // neighbouring pieces start with different services
                            let mut copies = part.copies.clone();
                            if !copies.is_empty() {
                                let turn = i % copies.len();
                                copies.rotate_left(turn);
                            }
                            scope.spawn(move || self.fetch(&copies, sealed))
                        })
                        .collect();
                    threads.into_iter().map(|t| t.join().unwrap_or_else(|_| Err(Error::apfs("swarm: a download stopped unexpectedly")))).collect()
                });
                for data in fetched {
                    let data = data?;
                    out.write_all(&data)?;
                    hash.update(&data);
                    done += data.len() as u64;
                }
                progress.update(&ProgressInfo { phase: Phase::Copying, bytes_done: done, bytes_total: manifest.bytes, files_done: 0, files_total: 1, current: remote_key });
            }
            out.sync_all()?;
            if hex(&hash.finalize()) != manifest.sha256 {
                return Err(Error::apfs(format!("swarm: {remote_key} came back different from what was stored")));
            }
            drop(out);
            std::fs::rename(&partial, dest)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        result
    }

    /// Removes the pieces of a manifest from the services.
    fn discard(&self, manifest: &FileManifest) -> Result<()> {
        let refs: Vec<&ChunkRef> = manifest.parts.iter().flat_map(|p| &p.copies).collect();
        self.delete_refs(&refs)
    }

    pub(crate) fn delete_refs(&self, refs: &[&ChunkRef]) -> Result<()> {
        for provider in &self.providers {
            let own: Vec<&ChunkRef> = refs.iter().copied().filter(|r| r.provider() == provider.name()).collect();
            if !own.is_empty() {
                provider.delete(&own)?;
            }
        }
        Ok(())
    }

    /// Removes a file. When a service fails, the file stays listed so that removing it can be tried again.
    pub fn delete_file(&self, remote_key: &str) -> Result<()> {
        if let Some(manifest) = self.db.get(remote_key)? {
            self.discard(&manifest)?;
            self.db.remove(remote_key)?;
        }
        Ok(())
    }

    /// Asks the services which copies they still have, and makes the missing ones from those that are left.
    pub fn repair(&self, prefix: &str, progress: &dyn Progress, cancel: &CancelToken) -> Result<Repair> {
        let mut report = Repair::default();
        for mut manifest in self.db.list_prefix(prefix)? {
            cancel.check()?;
            // an unfinished upload is finished by copying the file again
            if manifest.partial && manifest.parts.iter().all(|p| p.copies.is_empty()) {
                continue;
            }
            report.files += 1;
            let mut lost = 0;
            for part in &mut manifest.parts {
                let mut kept = Vec::new();
                for copy in std::mem::take(&mut part.copies) {
                    cancel.check()?;
                    match self.provider(copy.provider()).map(|p| p.exists(&copy)) {
                        Some(Ok(false)) => lost += 1,
                        Some(Err(e)) => {
                            // not knowing is not the same as gone
                            report.problems.push(e.to_string());
                            kept.push(copy);
                        }
                        _ => kept.push(copy),
                    }
                }
                part.copies = kept;
            }
            report.lost += lost;
            let count = |m: &FileManifest| m.parts.iter().map(|p| p.copies.len()).sum::<usize>();
            let before = count(&manifest);
            let sealed = manifest.sealed;
            let wanted = manifest.parts.iter().any(|p| {
                !p.copies.is_empty() && self.providers.iter().any(|s| (sealed || !s.public()) && !p.copies.iter().any(|c| c.provider() == s.name()))
            });
            if wanted {
                let errors = self.fill(&mut manifest, Source::Copies, false, progress, cancel)?;
                report.problems.extend(errors);
            }
            let made = count(&manifest) - before;
            report.restored += made;
            let gone = manifest.parts.iter().filter(|p| p.copies.is_empty()).count();
            report.gone += gone;
            if lost > 0 || made > 0 {
                manifest.partial = gone > 0;
                self.db.put(&manifest)?;
            }
        }
        report.problems.sort();
        report.problems.dedup();
        Ok(report)
    }

    pub fn list_all(&self, prefix: &str) -> Result<BTreeMap<String, Entry>> {
        let below = if prefix.is_empty() { String::new() } else { format!("{prefix}/") };
        let mut out = BTreeMap::new();
        for m in self.db.list_prefix(prefix)? {
            let Some(rel) = m.key.strip_prefix(&below) else { continue };
            let parts: Vec<&str> = rel.split('/').collect();
            for i in 1..parts.len() {
                let folder = parts[..i].join("/");
                out.insert(key(&folder), Entry { kind: 'd', size: 0, mtime: 0, name: folder });
            }
            out.insert(key(rel), Entry { kind: 'f', size: m.bytes, mtime: m.updated / 1000, name: rel.to_string() });
        }
        Ok(out)
    }
}
