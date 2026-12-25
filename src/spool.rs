//! Store for sales that have not been confirmed yet (no POK).
//!
//! Designed for a Raspberry Pi whose system partition is read-only:
//! - Confirmed sales are not kept. The POK goes back to the register and is
//!   forgotten; the tax administration keeps it in DIS+.
//! - Each sale is written before its first send and its file is deleted
//!   once confirmed; it stays only when sending failed (offline, timeout,
//!   temporary error), because the law requires delivery within 48 hours,
//!   even across a power cut.
//! - Each sale is one small JSON file written atomically (temp file, fsync,
//!   rename, fsync of the directory), so a power cut leaves either the old
//!   state or the new one, never a half-written file.
//! - A sale that EET confirmed but whose answer the register did not take moves
//!   to `confirmed/` until the receipt is paid again (or for 7 days).
//! - Sales rejected by the server (need a fix, e.g. certificate) move to
//!   `rejected/` and are not resent until `requeue`.
//!
//! The directory should be on a separate writable data partition (or USB
//! stick). If it is missing or not writable, the service keeps selling: unsent
//! sales stay in memory, the cashier gets a warning at every payment, and
//! [`Spool::sync`] writes them down as soon as the disk works again.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use crate::error::Result;
use crate::model::{SaleData, format_datetime};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Not confirmed yet; will be resent.
    Pending,
    /// Rejected by the server; waits for `requeue` after the cause is fixed.
    Rejected,
    /// EET has it, but the register never took the answer, so its receipt is
    /// still open and will be paid again. Kept so that the register then gets
    /// the POK instead of making a second sale.
    Confirmed,
}

impl State {
    /// Folder inside the spool. 0.5.0 knows only the first two.
    fn folder(self) -> &'static str {
        match self {
            State::Pending => "",
            State::Rejected => "rejected",
            State::Confirmed => "confirmed",
        }
    }
}

const STATES: [State; 3] = [State::Pending, State::Rejected, State::Confirmed];

/// What the register was last told about the receipt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Receipt {
    /// The register has not taken an answer yet, or was told to block the
    /// receipt (997): the account is still open and the cashier pays it again.
    Open,
    /// Allowed to finish without a POK: the receipt is printed, only openeet
    /// can still deliver the sale. Also assumed for files from older versions.
    #[default]
    Issued,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub data: SaleData,
    pub state: State,
    /// Send attempts so far (the first one has `prvni_zaslani=true`).
    pub attempts: u32,
    #[serde(default)]
    pub receipt: Receipt,
    pub last_error_code: Option<i32>,
    pub last_error: Option<String>,
    /// Only with [`State::Confirmed`].
    #[serde(default)]
    pub pok: Option<Pok>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pok {
    pub code: String,
    /// From the Playground, not valid.
    pub test: bool,
}

/// Sales without a POK, kept in memory and, whenever possible, on disk.
pub struct Spool {
    storage: Storage,
    entries: BTreeMap<String, Entry>,
    /// Sales whose file on disk is out of date (or should be gone) because a
    /// write failed. [`Spool::sync`] brings the disk up to date.
    dirty: BTreeSet<String>,
    /// Files in `corrupt/` (unreadable sales moved aside); each needs a person.
    corrupt: usize,
}

enum Storage {
    /// Never touches the disk: tests, `peek`, commands that store nothing.
    Memory,
    Disk {
        dir: PathBuf,
        /// Held for the spool's lifetime: only one openeet works on a spool at a
        /// time (the service and a CLI `retry` could otherwise send a sale twice).
        _lock: File,
        /// Filesystem type when it lives in RAM (tmpfs, the read-only system's
        /// overlay): it works, but unsent sales are lost at a power cut.
        in_ram: Option<&'static str>,
        /// Last failed write, until the disk works again.
        error: Option<String>,
    },
    /// Could not be opened. Sales stay in memory until `sync` manages to.
    Failed { dir: PathBuf, why: String },
}

/// Why a spool cannot be opened.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("used by another running openeet (the service?); stop it first: sudo systemctl stop openeet")]
    Busy,
    #[error("{0}")]
    Unusable(#[from] std::io::Error),
}

/// Filesystems that live in RAM: a sale "saved" there is lost at a power cut.
/// The read-only RPi system is an overlay on tmpfs.
#[cfg(target_os = "linux")]
pub fn in_ram(dir: &Path) -> Option<&'static str> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid NUL-terminated path, st a valid out pointer.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    match st.f_type as i64 {
        0x0102_1994 => Some("tmpfs"),
        0x794c_7630 => Some("overlay"),
        0x8584_58f6 => Some("ramfs"),
        _ => None,
    }
}
#[cfg(not(target_os = "linux"))]
pub fn in_ram(_dir: &Path) -> Option<&'static str> {
    None
}

/// Name of a sale's file. The taxpayer and unit are left out, so the file stays
/// the same when they are corrected in the settings and the sale is paid again.
pub fn sale_key(d: &SaleData) -> String {
    use openssl::hash::{MessageDigest, hash};
    let s = format!("{}|{}|{}|{}", d.id_pokl, d.porad_cis, d.celk_trzba, format_datetime(&d.dat_trzby));
    let h = hash(MessageDigest::sha256(), s.as_bytes()).expect("sha256");
    h[..12].iter().map(|b| format!("{b:02x}")).collect()
}

/// How far apart two reports of a finished receipt may be to still be one
/// sale. Longer would be risky if the register's receipt counter is reset.
const REPEAT_WINDOW: chrono::Duration = chrono::Duration::hours(6);

/// How long an open receipt that EET has confirmed is expected to be paid again.
const KEEP_CONFIRMED: chrono::Duration = chrono::Duration::days(7);

/// Is `new` the register reporting the sale `old` again?
///
/// The sale time is not part of the answer, because it is taken when the
/// report arrives and so differs each time. An open receipt is repeated until
/// it is paid, however long that takes.
pub fn is_repeat(old: &SaleData, receipt: Receipt, new: &SaleData) -> bool {
    old.id_pokl == new.id_pokl
        && old.porad_cis == new.porad_cis
        && old.celk_trzba == new.celk_trzba
        && (receipt == Receipt::Open || (new.dat_trzby - old.dat_trzby).abs() <= REPEAT_WINDOW)
}

impl Spool {
    /// Opens (and creates) the spool directory and loads waiting sales.
    pub fn open(dir: &Path) -> std::result::Result<Self, OpenError> {
        let lock = Self::prepare(dir)?;
        let in_ram = in_ram(dir);
        if let Some(fs) = in_ram {
            log::error!(
                "spool {} is in RAM ({fs}): unsent sales are lost at a power cut; is the data partition mounted?",
                dir.display()
            );
        }
        let storage = Storage::Disk { dir: dir.to_path_buf(), _lock: lock, in_ram, error: None };
        let mut s = Spool { storage, ..Self::in_memory() };
        s.load(dir, true);
        Ok(s)
    }

    /// For the service, which must sell even without a working disk: an
    /// unusable directory gives a spool that works in memory for now.
    pub fn open_or_memory(dir: &Path) -> std::result::Result<Self, OpenError> {
        match Self::open(dir) {
            Err(OpenError::Unusable(e)) => {
                log::error!(
                    "spool directory {} is not usable ({e}); selling goes on, unsent sales are kept only in memory",
                    dir.display()
                );
                let storage = Storage::Failed { dir: dir.to_path_buf(), why: e.to_string() };
                Ok(Spool { storage, ..Self::in_memory() })
            }
            other => other,
        }
    }

    /// Reads the spool without locking or changing it (`openeet status`
    /// while the service runs). Writes to the result go nowhere.
    pub fn peek(dir: &Path) -> Self {
        let mut s = Self::in_memory();
        s.load(dir, false);
        s
    }

    /// Brings the disk up to date after a failure: opens a spool that could not
    /// be opened before and writes what is so far only in memory. Does nothing
    /// when all is well; otherwise worth calling again and again.
    ///
    /// `known` tells whether a sale found on the disk is already settled under
    /// another time; such a file is deleted.
    pub fn sync(&mut self, known: impl Fn(&Entry) -> bool) {
        if let Storage::Failed { dir, why } = &mut self.storage {
            let disk = match Self::open(dir) {
                Ok(d) => d,
                Err(e) => {
                    *why = e.to_string();
                    return;
                }
            };
            log::info!("spool directory {} works again", dir.display());
            self.storage = disk.storage;
            self.corrupt = disk.corrupt;
            // `dirty` also holds sales settled while the disk was away.
            self.dirty.extend(self.entries.keys().cloned());
            for (k, e) in disk.entries {
                if self.dirty.contains(&k) {
                    continue;
                }
                if known(&e) || self.entries.values().any(|m| is_repeat(&e.data, e.receipt, &m.data)) {
                    self.dirty.insert(k);
                } else {
                    self.entries.insert(k, e);
                }
            }
        }
        self.flush();
    }

    /// Writes what failed to be written before.
    fn flush(&mut self) {
        let Storage::Disk { dir, error, .. } = &mut self.storage else { return };
        if self.dirty.is_empty() && error.is_none() {
            return;
        }
        while let Some(key) = self.dirty.first().cloned() {
            if let Err(e) = write_state(dir, &key, self.entries.get(&key)) {
                *error = Some(e.to_string());
                return;
            }
            self.dirty.remove(&key);
        }
        *error = probe(dir).err().map(|e| e.to_string());
    }

    fn load(&mut self, dir: &Path, move_corrupt: bool) {
        let s = self;
        let mut unreadable = 0;
        for state in STATES {
            let d = dir.join(state.folder());
            let Ok(rd) = fs::read_dir(&d) else { continue };
            for f in rd.flatten() {
                let p = f.path();
                if p.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                match fs::read(&p).map_err(|e| e.to_string()).and_then(|b| {
                    serde_json::from_slice::<Entry>(&b).map_err(|e| e.to_string())
                }) {
                    Ok(mut e) => {
                        e.state = state;
                        let key = sale_key(&e.data);
                        // Files from older versions are named differently.
                        let named = p.with_file_name(format!("{key}.json"));
                        if move_corrupt
                            && p != named
                            && let Err(err) = fs::rename(&p, &named)
                        {
                            log::error!("cannot rename {}: {err}", p.display());
                        }
                        s.entries.insert(key, e);
                    }
                    Err(e) => {
                        // Moved aside so it is not silently forgotten: the
                        // cashier gets a warning until someone deals with it.
                        log::error!("cannot read {}: {e}", p.display());
                        if !move_corrupt {
                            unreadable += 1;
                        } else if let Some(name) = p.file_name()
                            && fs::rename(&p, dir.join("corrupt").join(name)).is_err()
                        {
                            unreadable += 1;
                        }
                    }
                }
            }
        }
        s.corrupt = fs::read_dir(dir.join("corrupt")).map(|rd| rd.flatten().count()).unwrap_or(0) + unreadable;
        if s.corrupt > 0 {
            log::error!(
                "{} unreadable sale file(s) in {}: check them by hand, then delete them",
                s.corrupt,
                dir.join("corrupt").display()
            );
        }
        if !s.entries.is_empty() {
            log::info!("{} unsent sale(s) loaded from {}", s.entries.len(), dir.display());
        }
    }

    /// A spool that never touches the disk.
    pub fn in_memory() -> Self {
        Spool { storage: Storage::Memory, entries: BTreeMap::new(), dirty: BTreeSet::new(), corrupt: 0 }
    }

    /// Unreadable sale files waiting in `corrupt/`.
    pub fn corrupt(&self) -> usize {
        self.corrupt
    }

    fn prepare(dir: &Path) -> std::result::Result<File, OpenError> {
        for state in STATES {
            fs::create_dir_all(dir.join(state.folder()))?;
        }
        fs::create_dir_all(dir.join("corrupt"))?;
        let lock = File::options().create(true).truncate(false).write(true).open(dir.join(".lock"))?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => OpenError::Busy,
            fs::TryLockError::Error(e) => OpenError::Unusable(e),
        })?;
        probe(dir)?;
        // Leftovers from a power cut during a write.
        for state in STATES {
            if let Ok(rd) = fs::read_dir(dir.join(state.folder())) {
                for f in rd.flatten() {
                    if f.path().extension().and_then(|e| e.to_str()) == Some("tmp") {
                        let _ = fs::remove_file(f.path());
                    }
                }
            }
        }
        Ok(lock)
    }

    pub fn get(&self, key: &str) -> Option<&Entry> {
        self.entries.get(key)
    }

    /// The stored sale that the register is reporting again, if there is one.
    pub fn find_repeated(&self, new: &SaleData) -> Option<&Entry> {
        self.entries
            .values()
            .filter(|e| is_repeat(&e.data, e.receipt, new))
            .max_by_key(|e| e.data.dat_trzby)
    }

    /// Unsent sales, oldest first (so the 48 h limit is met in order).
    pub fn pending_keys(&self) -> Vec<String> {
        let mut v: Vec<(&String, &Entry)> =
            self.entries.iter().filter(|(_, e)| e.state == State::Pending).collect();
        v.sort_by_key(|(_, e)| e.data.dat_trzby);
        v.into_iter().map(|(k, _)| k.clone()).collect()
    }

    pub fn entries(&self) -> impl Iterator<Item = (&String, &Entry)> {
        self.entries.iter()
    }

    pub fn count(&self, state: State) -> usize {
        self.entries.values().filter(|e| e.state == state).count()
    }

    /// Stores or updates a sale that still needs sending (or a fix).
    ///
    /// The sale is always kept in memory (and resent from there), even when
    /// the disk write fails: selling must go on. The error is returned for the
    /// log and remembered for the cashier warning and the next [`Spool::sync`].
    pub fn put(&mut self, entry: Entry) -> Result<()> {
        let key = sale_key(&entry.data);
        self.entries.insert(key.clone(), entry);
        self.store(key)
    }

    /// Changes a sale in memory only. For the moment between EET's answer and
    /// the register taking it: a [`Spool::put`] or [`Spool::remove`] follows, and
    /// after a power cut the file still says that the sale must be sent, which
    /// EET recognises as the same sale.
    pub fn put_in_memory(&mut self, entry: Entry) {
        self.entries.insert(sale_key(&entry.data), entry);
    }

    /// Are there changes that could not be written to the disk?
    pub fn has_unsaved(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// Drops confirmed sales whose receipt was never paid again.
    pub fn forget_old_confirmed(&mut self, now: DateTime<Utc>) {
        let old: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, e)| e.state == State::Confirmed && now - e.data.dat_trzby.to_utc() > KEEP_CONFIRMED)
            .map(|(k, _)| k.clone())
            .collect();
        for key in old {
            if let Err(e) = self.remove(&key) {
                log::error!("cannot delete old confirmed sale: {e}");
            }
        }
    }

    /// Forgets a sale (it was confirmed).
    pub fn remove(&mut self, key: &str) -> Result<()> {
        match self.entries.remove(key) {
            Some(_) => self.store(key.to_string()),
            None => Ok(()),
        }
    }

    /// Makes the disk agree with memory for one sale.
    fn store(&mut self, key: String) -> Result<()> {
        let written = match &mut self.storage {
            Storage::Memory => return Ok(()),
            Storage::Failed { why, .. } => Err(std::io::Error::other(format!("spool not usable ({why})"))),
            Storage::Disk { dir, error, .. } => write_state(dir, &key, self.entries.get(&key))
                .inspect_err(|e| *error = Some(e.to_string())),
        };
        match written {
            Ok(()) => {
                self.dirty.remove(&key);
                self.flush(); // the disk works, so catch up with earlier failures
                Ok(())
            }
            Err(e) => {
                self.dirty.insert(key);
                Err(e.into())
            }
        }
    }

    /// Why unsent sales are not safe on disk right now, if they are not:
    /// spool unusable, last write failed (read-only, full, damaged) or the
    /// spool is in RAM. Shown to the cashier as a warning.
    pub fn storage_problem(&self) -> Option<String> {
        match &self.storage {
            Storage::Memory => None,
            Storage::Failed { why, .. } => Some(why.clone()),
            Storage::Disk { error: Some(e), .. } => Some(e.clone()),
            Storage::Disk { in_ram, .. } => in_ram.map(|fs| format!("spool in RAM ({fs})")),
        }
    }

    /// Moves rejected sales back to pending: those with the given receipt
    /// numbers, or without numbers all whose receipt was issued. Open receipts
    /// are left out, because the cashier pays them again on the register.
    /// Returns how many were moved.
    pub fn requeue_rejected(&mut self, numbers: &[String]) -> Result<usize> {
        let chosen: Vec<Entry> = self
            .entries
            .values()
            .filter(|e| e.state == State::Rejected)
            .filter(|e| match numbers {
                [] => e.receipt == Receipt::Issued,
                _ => numbers.contains(&e.data.porad_cis),
            })
            .cloned()
            .collect();
        let n = chosen.len();
        for mut e in chosen {
            e.state = State::Pending;
            self.put(e)?;
        }
        Ok(n)
    }
}

/// Checks that files can really be written (read-only mounts fail here).
fn probe(dir: &Path) -> std::io::Result<()> {
    let probe = dir.join(".probe");
    // With content, because an empty file can be created even on a full disk.
    let written = File::create(&probe).and_then(|mut f| {
        f.write_all(&[0; 1024])?;
        f.sync_all()
    });
    let _ = fs::remove_file(&probe);
    written
}

/// Writes one sale's file, or deletes it when there is no entry.
fn write_state(dir: &Path, key: &str, entry: Option<&Entry>) -> std::io::Result<()> {
    let name = format!("{key}.json");
    if let Some(e) = entry {
        let bytes = serde_json::to_vec_pretty(e).map_err(std::io::Error::other)?;
        write_atomic(&dir.join(e.state.folder()), &name, &bytes)?;
    }
    for state in STATES {
        if entry.is_none_or(|e| e.state != state) {
            remove_synced(&dir.join(state.folder()), &name)?;
        }
    }
    Ok(())
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}

fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = dir.join(format!("{name}.tmp"));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, dir.join(name))?;
    sync_dir(dir)
}

fn remove_synced(dir: &Path, name: &str) -> std::io::Result<()> {
    match fs::remove_file(dir.join(name)) {
        Ok(()) => sync_dir(dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Amount;

    fn data(n: &str) -> SaleData {
        SaleData {
            eic_popl: "CZ00000019".into(),
            eic_poverujiciho: None,
            povereni_vice_popl: false,
            id_jednotky: 11,
            id_pokl: "K1".into(),
            porad_cis: n.into(),
            dat_trzby: "2026-12-07T10:00:00+01:00".parse().unwrap(),
            celk_trzba: Amount::from_halere(12340).unwrap(),
            urceno_cerp_zuct: None,
            cerp_zuct: None,
        }
    }

    fn entry(n: &str, state: State) -> Entry {
        Entry { data: data(n), state, attempts: 1, receipt: Receipt::Issued, last_error_code: None, last_error: None, pok: None }
    }

    #[test]
    fn survives_restart_and_deletes_after_confirm() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Spool::open(dir.path()).unwrap();
        s.put(entry("1", State::Pending)).unwrap();
        s.put(entry("2", State::Rejected)).unwrap();
        drop(s); // restart

        let mut s = Spool::open(dir.path()).unwrap();
        assert_eq!(s.count(State::Pending), 1);
        assert_eq!(s.count(State::Rejected), 1);
        let k1 = sale_key(&data("1"));
        assert_eq!(s.get(&k1).unwrap().data, data("1"));

        s.remove(&k1).unwrap();
        assert_eq!(s.requeue_rejected(&[]).unwrap(), 1);
        drop(s);
        let s = Spool::open(dir.path()).unwrap();
        assert_eq!(s.count(State::Pending), 1);
        assert_eq!(s.count(State::Rejected), 0);
        // Only one file left, no temp files.
        let files: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|f| f.path().is_file() && f.file_name() != ".lock")
            .collect();
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn unusable_dir_keeps_sales_in_memory_until_it_works() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool");
        fs::write(&spool, b"x").unwrap(); // a file instead of a folder
        assert!(matches!(Spool::open(&spool), Err(OpenError::Unusable(_))));
        let mut s = Spool::open_or_memory(&spool).unwrap();
        assert!(s.put(entry("1", State::Pending)).is_err());
        assert_eq!(s.count(State::Pending), 1);
        s.sync(|_| false);
        assert!(s.storage_problem().is_some());

        fs::remove_file(&spool).unwrap(); // repaired
        s.sync(|_| false);
        assert!(s.storage_problem().is_none());
        assert_eq!(Spool::peek(&spool).count(State::Pending), 1);
    }

    /// A sale confirmed while its file could not be deleted must not come back.
    #[test]
    fn failed_delete_is_made_up_for() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Spool::open(dir.path()).unwrap();
        s.put(entry("1", State::Pending)).unwrap();
        let file = dir.path().join(format!("{}.json", sale_key(&data("1"))));
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap(); // cannot be deleted as a file
        assert!(s.remove(&sale_key(&data("1"))).is_err());
        assert!(s.storage_problem().is_some());
        fs::remove_dir(&file).unwrap();
        fs::write(&file, b"{}").unwrap();
        s.sync(|_| false);
        assert!(!file.exists());
        assert!(s.storage_problem().is_none());
    }

    #[test]
    fn failed_write_is_reported_until_a_write_works_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Spool::open(dir.path()).unwrap();
        fs::remove_dir_all(dir.path().join("rejected")).unwrap();
        fs::write(dir.path().join("rejected"), b"x").unwrap(); // rejected/ is now a file
        assert!(s.put(entry("1", State::Rejected)).is_err());
        assert_eq!(s.count(State::Rejected), 1);
        assert!(s.storage_problem().is_some());
        fs::remove_file(dir.path().join("rejected")).unwrap();
        fs::create_dir(dir.path().join("rejected")).unwrap(); // fixed
        s.put(entry("2", State::Pending)).unwrap();
        assert!(s.storage_problem().is_none());
    }

    #[test]
    fn second_open_is_refused_while_first_holds_the_spool() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Spool::open(dir.path()).unwrap();
        a.put(entry("1", State::Pending)).unwrap();
        assert!(matches!(Spool::open(dir.path()), Err(OpenError::Busy)));
        // Not even the service may work beside another one.
        assert!(matches!(Spool::open_or_memory(dir.path()), Err(OpenError::Busy)));
        // Reading while the service runs still works.
        assert_eq!(Spool::peek(dir.path()).count(State::Pending), 1);
        drop(a);
        assert!(Spool::open(dir.path()).is_ok());
    }

    #[test]
    fn corrupt_file_is_moved_aside_and_counted() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = Spool::open(dir.path()).unwrap();
            s.put(entry("1", State::Pending)).unwrap();
        }
        std::fs::write(dir.path().join("bad.json"), b"{ half writ").unwrap();
        let s = Spool::open(dir.path()).unwrap();
        assert_eq!(s.count(State::Pending), 1);
        assert_eq!(s.corrupt(), 1);
        assert!(dir.path().join("corrupt/bad.json").exists());
        assert!(!dir.path().join("bad.json").exists());
        drop(s);
        // Still counted after a restart, until someone deletes it.
        assert_eq!(Spool::open(dir.path()).unwrap().corrupt(), 1);
    }

    #[test]
    fn spool_in_ram_works_but_is_flagged() {
        let shm = Path::new("/dev/shm");
        if in_ram(shm).is_none() {
            return; // no tmpfs here to test with
        }
        let dir = tempfile::tempdir_in(shm).unwrap();
        let mut s = Spool::open(dir.path()).unwrap();
        assert!(s.storage_problem().unwrap().contains("tmpfs"));
        s.put(entry("1", State::Pending)).unwrap();
    }
}
