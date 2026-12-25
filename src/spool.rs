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
//! - Sales rejected by the server (need a fix, e.g. certificate) move to
//!   `rejected/` and are not resent until `requeue`.
//!
//! The directory should be on a separate writable data partition (or USB
//! stick). Every sale is written here before its first send and deleted once
//! confirmed, so a power cut while sending loses nothing. If the directory is
//! missing or not writable, writes fail and the register gets a hard error
//! (the sale is blocked) instead of risking a lost sale.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::model::{SaleData, format_datetime};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Not confirmed yet; will be resent.
    Pending,
    /// Rejected by the server; waits for `requeue` after the cause is fixed.
    Rejected,
}

/// What the register was last told about the receipt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Receipt {
    /// Not told yet, or told to block it (997): the account is still open and
    /// the cashier pays it again. The register will repeat this sale.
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
}

pub struct Spool {
    dir: Option<PathBuf>,
    /// Set when the directory could not be prepared: every write fails.
    broken: Option<String>,
    entries: BTreeMap<String, Entry>,
    /// Files in `corrupt/` (unreadable sales moved aside); each needs a person.
    corrupt: usize,
    /// Set when the spool is in RAM (tmpfs, the read-only system's overlay):
    /// it works, but unsent sales are lost at a power cut, so the cashier
    /// gets a warning (keep selling, just warn).
    in_ram: Option<&'static str>,
    /// Last failed disk write (cleared by the next good one).
    write_error: Option<String>,
    /// Held for the spool's lifetime: only one openeet works on a spool at a
    /// time (the service and a CLI `retry` could otherwise send a sale twice).
    _lock: Option<File>,
}

/// Error text when another openeet holds the spool.
pub const BUSY: &str =
    "used by another running openeet (the service?); stop it first: sudo systemctl stop openeet";

/// Filesystems that live in RAM: a sale "saved" there is lost at a power cut.
/// The read-only RPi system is an overlay on tmpfs.
#[cfg(target_os = "linux")]
fn in_ram(dir: &Path) -> Option<&'static str> {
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
fn in_ram(_dir: &Path) -> Option<&'static str> {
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
    pub fn open(dir: &Path) -> Self {
        Self::open_logged(dir, true)
    }

    /// Like [`Spool::open`], but quiet when the spool is only locked by the
    /// running service (`openeet status`, where that is the normal state).
    pub fn open_for_status(dir: &Path) -> Self {
        Self::open_logged(dir, false)
    }

    fn open_logged(dir: &Path, log_busy: bool) -> Self {
        let mut s = Self::empty();
        match Self::prepare(dir) {
            Ok(lock) => {
                s.dir = Some(dir.to_path_buf());
                s._lock = Some(lock);
            }
            Err(e) => {
                if log_busy || e.to_string() != BUSY {
                    log::error!(
                        "spool directory {} is not usable ({e}); selling goes on, unsent sales are kept only in memory",
                        dir.display()
                    );
                }
                s.broken = Some(format!("{}: {e}", dir.display()));
                return s;
            }
        }
        s.in_ram = in_ram(dir);
        if let Some(fs) = s.in_ram {
            log::error!(
                "spool {} is in RAM ({fs}): unsent sales are lost at a power cut; is the data partition mounted?",
                dir.display()
            );
        }
        s.load(dir, true);
        s
    }

    /// Reads the spool without locking or changing it (`openeet status`
    /// while the service runs). Writes to the result go nowhere.
    pub fn peek(dir: &Path) -> Self {
        let mut s = Self::empty();
        s.load(dir, false);
        s
    }

    fn load(&mut self, dir: &Path, move_corrupt: bool) {
        let s = self;
        let mut unreadable = 0;
        for (sub, state) in [("", State::Pending), ("rejected", State::Rejected)] {
            let d = dir.join(sub);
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
                        } else if let Some(name) = p.file_name() {
                            let _ = fs::rename(&p, dir.join("corrupt").join(name));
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

    /// A spool that never touches the disk (tests).
    pub fn in_memory() -> Self {
        Self::empty()
    }

    fn empty() -> Self {
        Spool { dir: None, broken: None, entries: BTreeMap::new(), corrupt: 0, in_ram: None, write_error: None, _lock: None }
    }

    /// Why sales cannot be stored, if they cannot.
    pub fn broken(&self) -> Option<&str> {
        self.broken.as_deref()
    }

    /// Filesystem type when the spool is in RAM (data partition missing).
    pub fn in_ram(&self) -> Option<&'static str> {
        self.in_ram
    }

    /// Unreadable sale files waiting in `corrupt/`.
    pub fn corrupt(&self) -> usize {
        self.corrupt
    }

    fn prepare(dir: &Path) -> std::io::Result<File> {
        fs::create_dir_all(dir.join("rejected"))?;
        fs::create_dir_all(dir.join("corrupt"))?;
        let lock = File::options().create(true).truncate(false).write(true).open(dir.join(".lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(std::io::Error::other(BUSY));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
        // Probe that it is really writable (read-only mounts fail here).
        let probe = dir.join(".probe");
        File::create(&probe)?;
        fs::remove_file(&probe)?;
        // Leftovers from a power cut during a write.
        for sub in ["", "rejected"] {
            if let Ok(rd) = fs::read_dir(dir.join(sub)) {
                for f in rd.flatten() {
                    if f.path().extension().and_then(|e| e.to_str()) == Some("tmp") {
                        let _ = fs::remove_file(f.path());
                    }
                }
            }
        }
        Ok(lock)
    }

    pub fn is_persistent(&self) -> bool {
        self.dir.is_some()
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
    /// the disk write fails: selling must go on. The
    /// error is returned for the log and remembered for the cashier warning.
    pub fn put(&mut self, entry: Entry) -> Result<()> {
        let key = sale_key(&entry.data);
        let written = self.write_entry(&key, &entry);
        self.entries.insert(key, entry);
        match &written {
            Ok(()) if self.broken.is_none() => self.write_error = None,
            Ok(()) => {}
            Err(e) => self.write_error = Some(e.to_string()),
        }
        written.map_err(Into::into)
    }

    fn write_entry(&self, key: &str, entry: &Entry) -> std::io::Result<()> {
        if let Some(why) = &self.broken {
            return Err(std::io::Error::other(format!("spool not writable ({why})")));
        }
        if let Some(dir) = &self.dir {
            let (target, other) = match entry.state {
                State::Pending => (dir.clone(), dir.join("rejected")),
                State::Rejected => (dir.join("rejected"), dir.clone()),
            };
            let bytes = serde_json::to_vec_pretty(entry).map_err(std::io::Error::other)?;
            write_atomic(&target, &format!("{key}.json"), &bytes)?;
            remove_synced(&other, &format!("{key}.json"))?;
        }
        Ok(())
    }

    /// Why unsent sales are not safe on disk right now, if they are not:
    /// spool unusable, last write failed (read-only, full, damaged) or the
    /// spool is in RAM. Shown to the cashier as a warning.
    pub fn storage_problem(&self) -> Option<String> {
        if let Some(b) = &self.broken {
            return Some(b.clone());
        }
        if let Some(e) = &self.write_error {
            return Some(e.clone());
        }
        self.in_ram.map(|fs| format!("spool in RAM ({fs})"))
    }

    /// Forgets a sale (it was confirmed).
    pub fn remove(&mut self, key: &str) -> Result<()> {
        if self.entries.remove(key).is_some()
            && let Some(dir) = &self.dir
        {
            remove_synced(dir, &format!("{key}.json"))?;
            remove_synced(&dir.join("rejected"), &format!("{key}.json"))?;
        }
        Ok(())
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

    /// `openeet status` while the service holds the lock: reported as busy
    /// (the status line says "in use by the running service"), not an error.
    #[test]
    fn status_open_while_service_holds_lock() {
        let dir = tempfile::tempdir().unwrap();
        let service = Spool::open(dir.path());
        assert!(service.broken().is_none());
        let status = Spool::open_for_status(dir.path());
        assert!(status.broken().unwrap().ends_with(BUSY));
    }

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
        Entry { data: data(n), state, attempts: 1, receipt: Receipt::Issued, last_error_code: None, last_error: None }
    }

    #[test]
    fn survives_restart_and_deletes_after_confirm() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Spool::open(dir.path());
        assert!(s.is_persistent());
        s.put(entry("1", State::Pending)).unwrap();
        s.put(entry("2", State::Rejected)).unwrap();
        drop(s); // restart

        let mut s = Spool::open(dir.path());
        assert_eq!(s.count(State::Pending), 1);
        assert_eq!(s.count(State::Rejected), 1);
        let k1 = sale_key(&data("1"));
        assert_eq!(s.get(&k1).unwrap().data, data("1"));

        s.remove(&k1).unwrap();
        assert_eq!(s.requeue_rejected(&[]).unwrap(), 1);
        drop(s);
        let s = Spool::open(dir.path());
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
    fn unusable_dir_keeps_sales_in_memory_and_reports_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-dir");
        fs::write(&file, b"x").unwrap();
        let mut s = Spool::open(&file);
        assert!(!s.is_persistent());
        assert!(s.put(entry("1", State::Pending)).is_err());
        assert_eq!(s.count(State::Pending), 1);
        assert!(s.storage_problem().is_some());
    }

    #[test]
    fn failed_write_is_reported_until_a_write_works_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Spool::open(dir.path());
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
        let mut a = Spool::open(dir.path());
        a.put(entry("1", State::Pending)).unwrap();
        let b = Spool::open(dir.path());
        assert!(b.broken().unwrap().ends_with(BUSY));
        // Reading while the service runs still works.
        assert_eq!(Spool::peek(dir.path()).count(State::Pending), 1);
        drop(a);
        assert!(Spool::open(dir.path()).broken().is_none());
    }

    #[test]
    fn corrupt_file_is_moved_aside_and_counted() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = Spool::open(dir.path());
            s.put(entry("1", State::Pending)).unwrap();
        }
        std::fs::write(dir.path().join("bad.json"), b"{ half writ").unwrap();
        let s = Spool::open(dir.path());
        assert_eq!(s.count(State::Pending), 1);
        assert_eq!(s.corrupt(), 1);
        assert!(dir.path().join("corrupt/bad.json").exists());
        assert!(!dir.path().join("bad.json").exists());
        drop(s);
        // Still counted after a restart, until someone deletes it.
        assert_eq!(Spool::open(dir.path()).corrupt(), 1);
    }

    #[test]
    fn spool_in_ram_works_but_is_flagged() {
        let shm = Path::new("/dev/shm");
        if in_ram(shm).is_none() {
            return; // no tmpfs here to test with
        }
        let dir = tempfile::tempdir_in(shm).unwrap();
        let mut s = Spool::open(dir.path());
        assert!(s.broken().is_none());
        assert_eq!(s.in_ram(), Some("tmpfs"));
        s.put(entry("1", State::Pending)).unwrap();
    }
}
