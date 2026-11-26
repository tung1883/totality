//! Making and maintaining VeraCrypt volumes: create, hidden volumes, change password, header backups.
use crate::{Service, ServiceError, SResult};
use totality_fs::FsKind;
use totality_vera::{Algo, Credentials, FileIo, Prf, Volume};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;

/// What the "create" dialog sends.
#[derive(Deserialize)]
pub struct VeraCreate {
    pub path: String,
    /// bytes; for a hidden volume, the size of the hidden volume
    pub size: u64,
    pub algo: String,
    pub prf: String,
    pub password: String,
    pub pim: Option<u32>,
    pub keyfiles: Option<Vec<String>>,
    /// "exfat" | "fat" | "none" (leave unformatted)
    pub fs: String,
    pub quick: Option<bool>,
    pub label: Option<String>,
    /// set when this makes a hidden volume inside the existing volume at `path`: the outer volume's credentials
    pub outer_password: Option<String>,
    pub outer_pim: Option<u32>,
    pub outer_keyfiles: Option<Vec<String>>,
}

fn bad(m: impl Into<String>) -> ServiceError {
    ServiceError::new("Invalid", m)
}

fn creds(password: &str, pim: Option<u32>, keyfiles: &Option<Vec<String>>) -> SResult<Credentials> {
    let mut c = Credentials::new(password);
    c.pim = pim.unwrap_or(0);
    for k in keyfiles.iter().flatten() {
        c.keyfiles.push(std::fs::read(k).map_err(|e| ServiceError::new("Io", format!("cannot read keyfile {k}: {e}")))?);
    }
    Ok(c)
}

fn vmap(e: totality_vera::Error) -> ServiceError {
    match e {
        totality_vera::Error::Unlock => ServiceError::new("BadPassword", e.to_string()),
        totality_vera::Error::Io(e) => ServiceError::new("Io", e.to_string()),
        totality_vera::Error::Invalid(m) => ServiceError::new("Invalid", m),
    }
}

fn parse_algo(s: &str) -> SResult<Algo> {
    Algo::from_name(s).ok_or_else(|| bad(format!("unknown algorithm {s}")))
}

fn parse_prf(s: &str) -> SResult<Prf> {
    Prf::ALL.into_iter().find(|p| p.name().eq_ignore_ascii_case(s) || p.name().replace('-', "").eq_ignore_ascii_case(&s.replace('-', ""))).ok_or_else(|| bad(format!("unknown hash {s}")))
}

impl Service {
    /// The algorithms and hashes offered in the create dialog.
    pub fn vera_choices(&self) -> serde_json::Value {
        json!({"algos": Algo::all().iter().map(Algo::name).collect::<Vec<_>>(), "prfs": Prf::ALL.iter().map(|p| p.name()).collect::<Vec<_>>()})
    }

    /// Writes a new random keyfile (never over an existing file). `len` is clamped to 64 B .. 1 MiB.
    pub fn vera_make_keyfile(&self, path: &str, len: usize) -> SResult<()> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| ServiceError::new("Io", format!("cannot create {path}: {e}")))?;
        f.write_all(&totality_vera::random_keyfile(len)).map_err(|e| ServiceError::new("Io", e.to_string()))
    }

    /// Speed of this PC: per cipher MB/s (encrypting 8 MiB), per hash the estimated time of one unlock at the default
    /// iteration count (measured on 20,000 iterations and scaled).
    pub fn vera_benchmark(&self) -> serde_json::Value {
        use std::time::Instant;
        let mut buf = vec![0xA5u8; 8 << 20];
        let ciphers: Vec<_> = Algo::all()
            .iter()
            .map(|a| {
                let keys = totality_vera::Keys::new(a, &vec![0x42u8; a.key_len() * 2]);
                let t = Instant::now();
                keys.encrypt_units(0, &mut buf);
                json!({"name": a.name(), "mb_per_s": ((8.0 / t.elapsed().as_secs_f64().max(1e-9)) * 10.0).round() / 10.0})
            })
            .collect();
        let hashes: Vec<_> = Prf::ALL
            .iter()
            .map(|p| {
                let mut out = [0u8; 64];
                let t = Instant::now();
                p.derive(b"benchmark", &[1u8; 64], 20_000, &mut out);
                let ms = t.elapsed().as_secs_f64() * 1000.0 * (p.iterations(0) as f64 / 20_000.0);
                json!({"name": p.name(), "unlock_ms": ms.round()})
            })
            .collect();
        json!({"ciphers": ciphers, "hashes": hashes})
    }

    /// Creates a new container (or a hidden volume inside an existing one) and puts a filesystem in it.
    pub fn vera_create(&self, req: &VeraCreate) -> SResult<()> {
        let algo = parse_algo(&req.algo)?;
        let prf = parse_prf(&req.prf)?;
        let c = creds(&req.password, req.pim, &req.keyfiles)?;
        let path = Path::new(&req.path);
        let total_for_progress = req.size.max(1);
        let last = std::sync::atomic::AtomicU64::new(0);
        let progress = |done: u64, total: u64| {
            let pct = done * 100 / total.max(1);
            if pct != last.swap(pct, std::sync::atomic::Ordering::Relaxed) {
                self.emit("vera:progress", json!({"path": req.path, "done": done, "total": total, "pct": pct}));
            }
            true
        };
        let _ = total_for_progress;
        let params = totality_vera::CreateParams { algo, prf, creds: c.clone(), quick: req.quick.unwrap_or(false) };
        let volume_creds = if let Some(op) = &req.outer_password {
            let outer = creds(op, req.outer_pim, &req.outer_keyfiles)?;
            totality_vera::create_hidden(path, &outer, req.size, &params, &progress).map_err(vmap)?;
            c
        } else {
            totality_vera::create_container(path, req.size, &params, &progress).map_err(vmap)?;
            c
        };
        let kind = match req.fs.as_str() {
            "exfat" => Some(FsKind::ExFat),
            "fat" => Some(FsKind::Fat),
            _ => None,
        };
        if let Some(kind) = kind {
            let io = FileIo::open(path, true).map_err(|e| ServiceError::new("Io", e.to_string()))?;
            let vol = Volume::open(Box::new(io), &volume_creds).map_err(vmap)?;
            let size = vol.size();
            let mut stream = totality_vera::VolStream::new(vol);
            totality_fs::format(&mut stream, kind, size, req.label.as_deref().unwrap_or("")).map_err(|e| ServiceError::new("Io", format!("formatting failed: {e}")))?;
        }
        self.vera_add(&req.path)?;
        self.emit("locations:changed", json!({"reason": "vera"}));
        Ok(())
    }

    /// New password / PIM / keyfiles (and optionally a different hash) for the volume at `path`. The volume must not be open.
    #[allow(clippy::too_many_arguments)]
    pub fn vera_change_password(&self, path: &str, old_password: &str, old_pim: Option<u32>, old_keyfiles: &Option<Vec<String>>, new_password: &str, new_pim: Option<u32>, new_keyfiles: &Option<Vec<String>>, new_prf: Option<String>) -> SResult<()> {
        if self.inner.vols.lock().unwrap().contains_key(&format!("vera:{path}")) {
            return Err(bad("Close the volume first (remove it from the list), then change its password."));
        }
        let old = creds(old_password, old_pim, old_keyfiles)?;
        let new = creds(new_password, new_pim, new_keyfiles)?;
        let prf = match new_prf.as_deref() {
            None | Some("") => None,
            Some(p) => Some(parse_prf(p)?),
        };
        totality_vera::change_credentials(Path::new(path), &old, &new, prf).map_err(vmap)
    }

    /// Saves the volume's header area (needed to recover from a damaged header) to a file.
    pub fn vera_backup_header(&self, path: &str, dest: &str) -> SResult<()> {
        let h = totality_vera::export_headers(Path::new(path)).map_err(vmap)?;
        std::fs::write(dest, h).map_err(|e| ServiceError::new("Io", e.to_string()))
    }

    /// Puts a saved header area back, after checking that the credentials unlock it.
    pub fn vera_restore_header(&self, path: &str, src: &str, password: &str, pim: Option<u32>, keyfiles: &Option<Vec<String>>) -> SResult<()> {
        if self.inner.vols.lock().unwrap().contains_key(&format!("vera:{path}")) {
            return Err(bad("Close the volume first."));
        }
        let saved = std::fs::read(src).map_err(|e| ServiceError::new("Io", e.to_string()))?;
        totality_vera::restore_headers(Path::new(path), &saved, &creds(password, pim, keyfiles)?).map_err(vmap)
    }

    /// Repairs a damaged main header from the copy at the end of the volume.
    pub fn vera_repair_header(&self, path: &str, password: &str, pim: Option<u32>, keyfiles: &Option<Vec<String>>) -> SResult<()> {
        if self.inner.vols.lock().unwrap().contains_key(&format!("vera:{path}")) {
            return Err(bad("Close the volume first."));
        }
        totality_vera::restore_internal_backup(Path::new(path), &creds(password, pim, keyfiles)?).map_err(vmap)
    }
}
