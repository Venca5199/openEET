//! The sale time (`dat_trzby`) of a receipt never changes, whatever happens
//! between the payment and the POK: restart, power cut, outage, full disk,
//! rejection, or the cashier paying the receipt again later.

use std::path::Path;
use std::sync::{Arc, Mutex};

use tempfile::{TempDir, tempdir};

use openeet::cert::CashierCert;
use openeet::client::{PostResult, Transport};
use openeet::model::{RegisterIdentity, RegisterSale};
use openeet::service::{EetService, Outcome};
use openeet::spool::{Spool, State};

const FOLDERS: [&str; 4] = ["", "rejected", "confirmed", "corrupt"];

fn copy_disk(from: &Path) -> TempDir {
    let to = tempdir().unwrap();
    for folder in FOLDERS {
        std::fs::create_dir_all(to.path().join(folder)).unwrap();
        for f in std::fs::read_dir(from.join(folder)).unwrap().flatten() {
            if f.path().is_file() {
                std::fs::copy(f.path(), to.path().join(folder).join(f.file_name())).unwrap();
            }
        }
    }
    to
}

#[derive(Clone, Copy, Debug)]
enum Answer {
    Pok,
    Timeout,
    /// Error -1, a temporary problem at EET.
    Busy,
    /// Error 4, blocks the receipt on the register.
    Reject,
}
use Answer::*;

/// EET that answers as scripted. It keeps every message and what was on the
/// RPi's disk while the message was on its way.
#[derive(Clone, Default)]
struct Eet {
    answers: Arc<Mutex<Vec<Answer>>>,
    messages: Arc<Mutex<Vec<String>>>,
    watch: Option<std::path::PathBuf>,
    disks: Arc<Mutex<Vec<TempDir>>>,
}

impl Eet {
    fn new(answers: &[Answer]) -> Self {
        Eet { answers: Arc::new(Mutex::new(answers.to_vec())), ..Default::default() }
    }

    /// The `Data` element of each message: all that identifies the sale.
    fn sales(&self) -> Vec<String> {
        let part = |m: &String| {
            let data = m.split("Data ").nth(1).expect("message has a Data element");
            data.split('>').next().unwrap().to_string()
        };
        self.messages.lock().unwrap().iter().map(part).collect()
    }

    fn times(&self) -> Vec<String> {
        self.sales().iter().map(|d| attr(d, "dat_trzby")).collect()
    }
}

fn attr(xml: &str, name: &str) -> String {
    xml.split(&format!("{name}=\"")).nth(1).unwrap().split('"').next().unwrap().to_string()
}

impl Transport for Eet {
    fn post(&self, xml: &str) -> PostResult {
        self.messages.lock().unwrap().push(xml.to_string());
        if let Some(dir) = &self.watch {
            self.disks.lock().unwrap().push(copy_disk(dir));
        }
        let error = |code| {
            PostResult::Body(format!(
                r#"<Odpoved xmlns="http://fs.gov.cz/eet/schema/v4"><Hlavicka/><Chyba kod="{code}">x</Chyba></Odpoved>"#
            ))
        };
        match self.answers.lock().unwrap().remove(0) {
            Pok => PostResult::Body(
                r#"<Odpoved xmlns="http://fs.gov.cz/eet/schema/v4"><Hlavicka/><Potvrzeni pok="0a1b2c3d-1111-4222-8333-444455556666-ff" test="true"/></Odpoved>"#.into(),
            ),
            Timeout => PostResult::NoAnswer("timeout".into()),
            Busy => error(-1),
            Reject => error(4),
        }
    }
}

/// Starts openeet on the given disk, as after a boot.
fn start(eet: &Eet, dir: &Path) -> EetService {
    let p12 = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/playground-CZ00000019.p12");
    let cert = CashierCert::from_p12_der(&std::fs::read(p12).unwrap(), "aaaa1111").unwrap();
    let identity = RegisterIdentity {
        eic_popl: "CZ00000019".into(),
        id_jednotky: 11,
        id_pokl: "L0001".into(),
        eic_poverujiciho: None,
        povereni_vice_popl: false,
    };
    EetService::new(identity, cert, Box::new(eet.clone()), Spool::open_or_memory(dir).unwrap()).unwrap()
}

fn sale(number: &str, time: &str) -> RegisterSale {
    RegisterSale {
        porad_cis: number.into(),
        dat_trzby: time.parse().unwrap(),
        celk_trzba: "121.00".parse().unwrap(),
        id_pokl: None,
        urceno_cerp_zuct: None,
        cerp_zuct: None,
    }
}

fn unsettled(dir: &Path) -> usize {
    Spool::peek(dir).entries().count()
}

/// Cuts the power at every point in the life of a receipt: during each send,
/// after each answer, before and after the register heard it. After each cut
/// openeet starts from what the disk held, and the receipt comes from the
/// background resend, or first from the cashier, whose clock shows any time.
#[test]
fn power_cut_at_any_moment_keeps_the_time() {
    const PAID: &str = "2026-12-25T10:00:00.987654321";
    const SENT: &str = "2026-12-25T10:00:00+01:00";
    // Later, two days later, and earlier (the RPi clock was corrected).
    const PAID_AGAIN: [&str; 3] = ["2026-12-25T10:03:00", "2026-12-27T08:00:00", "2026-12-25T09:55:30"];

    let mut cuts = 0;
    for (first, register_heard) in [(Timeout, true), (Timeout, false), (Busy, true), (Reject, true), (Pok, false)] {
        let disk = tempdir().unwrap();
        let mut eet = Eet::new(&[first, Timeout, Busy, Pok]);
        eet.watch = Some(disk.path().to_path_buf());
        let svc = start(&eet, disk.path());
        let mut disks = Vec::new();
        let (outcome, ticket) = svc.record_for_register(&sale("7", PAID));
        disks.push(copy_disk(disk.path()));
        svc.told(ticket, &outcome, register_heard);
        disks.push(copy_disk(disk.path()));
        for _ in 0..3 {
            svc.retry_pending().unwrap();
            disks.push(copy_disk(disk.path()));
        }
        assert!(eet.times().iter().all(|t| t == SENT), "{:?}", eet.times());
        let sold = eet.sales()[0].clone();
        disks.append(&mut eet.disks.lock().unwrap());

        for (i, at_cut) in disks.iter().enumerate() {
            let open = Spool::peek(at_cut.path())
                .entries()
                .any(|(_, e)| e.receipt == openeet::spool::Receipt::Open);
            if unsettled(at_cut.path()) == 0 {
                continue; // already settled at this point
            }
            for paid_again in PAID_AGAIN {
                for cashier_first in [false, true] {
                    let case = format!("{first:?} heard={register_heard} cut {i} again {paid_again} cashier_first={cashier_first}");
                    let disk = copy_disk(at_cut.path());
                    // A second outage and a second restart on top.
                    let eet = Eet::new(&[Timeout, Pok, Pok, Pok]);
                    let mut svc = start(&eet, disk.path());
                    let mut paid = !open;
                    for _ in 0..3 {
                        if cashier_first && !paid {
                            paid |= !matches!(svc.record(&sale("7", paid_again)), Outcome::Rejected { .. });
                        }
                        svc.retry_pending().unwrap();
                        drop(svc);
                        svc = start(&eet, disk.path());
                    }
                    if !paid {
                        svc.record(&sale("7", paid_again));
                        svc.retry_pending().unwrap();
                    }
                    assert!(eet.sales().iter().all(|s| *s == sold), "{case}: {:?}", eet.sales());
                    assert_eq!(unsettled(disk.path()), 0, "{case}");
                    cuts += 1;
                }
            }
        }
    }
    assert!(cuts > 100, "only {cuts} cases ran");
}

/// Unusual moments: the message, the file and the resend after a restart all
/// carry the same instant with the UTC offset of the sale, not of the resend.
#[test]
fn special_times_survive_a_restart() {
    for (paid, sent) in [
        ("2027-07-09T12:00:00", "2027-07-09T12:00:00+02:00"),       // summer
        ("2027-01-09T12:00:00.999999999", "2027-01-09T12:00:00+01:00"), // not rounded up
        ("2026-12-31T23:59:59.5", "2026-12-31T23:59:59+01:00"),
        ("2027-01-01T00:00:00", "2027-01-01T00:00:00+01:00"),
        ("2028-02-29T08:30:00", "2028-02-29T08:30:00+01:00"),
        ("2027-10-31T01:59:59", "2027-10-31T01:59:59+02:00"), // just before the clocks change
        ("2027-10-31T03:00:00", "2027-10-31T03:00:00+01:00"), // just after
        ("2027-03-28T01:59:59", "2027-03-28T01:59:59+01:00"),
        ("2027-03-28T03:00:00", "2027-03-28T03:00:00+02:00"),
    ] {
        let disk = tempdir().unwrap();
        let eet = Eet::new(&[Timeout, Timeout, Pok]);
        start(&eet, disk.path()).record(&sale("7", paid));
        assert_eq!(start(&eet, disk.path()).retry_pending().unwrap(), (0, 1, 0));
        assert_eq!(start(&eet, disk.path()).retry_pending().unwrap(), (1, 0, 0));
        assert_eq!(eet.times(), [sent; 3], "paid {paid}");
    }
}

/// A day of sales without internet, a restart after each one. Every sale is
/// delivered once with its own time, the oldest first.
#[test]
fn each_offline_sale_keeps_its_own_time() {
    let disk = tempdir().unwrap();
    let eet = Eet::new(&[Timeout; 40]);
    let paid: Vec<_> = (0..40).map(|i| (format!("{}", 1000 - i), format!("2026-12-25T{:02}:{:02}:{:02}", 8 + i / 5, i, i))).collect();
    for (number, time) in &paid {
        start(&eet, disk.path()).record(&sale(number, time));
    }
    eet.messages.lock().unwrap().clear();
    eet.answers.lock().unwrap().extend([Pok; 40]);
    assert_eq!(start(&eet, disk.path()).retry_pending().unwrap(), (40, 0, 0));
    let delivered: Vec<_> = eet.sales().iter().map(|s| (attr(s, "porad_cis"), attr(s, "dat_trzby"))).collect();
    let expected: Vec<_> = paid.into_iter().map(|(n, t)| (n, format!("{t}+01:00"))).collect();
    assert_eq!(delivered, expected);
}

/// The sale could not be written when it was made. Once the disk works, the
/// file gets the time of the sale, not of the write.
#[test]
fn time_is_right_when_the_disk_worked_only_later() {
    let dir = tempdir().unwrap();
    let disk = dir.path().join("spool");
    std::fs::write(&disk, b"not a folder").unwrap();
    let eet = Eet::new(&[Timeout, Timeout, Pok]);
    let svc = start(&eet, &disk);
    svc.record(&sale("7", "2026-12-25T10:00:00"));
    std::fs::remove_file(&disk).unwrap();
    svc.retry_pending().unwrap();
    drop(svc);
    assert_eq!(start(&eet, &disk).retry_pending().unwrap(), (1, 0, 0));
    assert_eq!(eet.times(), ["2026-12-25T10:00:00+01:00"; 3]);
}

/// The power went out while a file was being replaced: a half-written
/// temporary file, or the sale in two folders at once.
#[test]
fn cut_during_a_write_keeps_the_time() {
    let disk = tempdir().unwrap();
    let eet = Eet::new(&[Timeout, Reject, Pok]);
    let svc = start(&eet, disk.path());
    svc.record(&sale("7", "2026-12-25T10:00:00"));
    let name = std::fs::read_dir(disk.path())
        .unwrap()
        .flatten()
        .map(|f| f.file_name().into_string().unwrap())
        .find(|n| n.ends_with(".json"))
        .unwrap();
    let pending = std::fs::read(disk.path().join(&name)).unwrap();
    svc.retry_pending().unwrap(); // now in rejected/
    drop(svc);
    std::fs::write(disk.path().join(&name), &pending).unwrap();
    std::fs::write(disk.path().join(format!("{name}.tmp")), &pending[..pending.len() / 2]).unwrap();

    let mut spool = Spool::open(disk.path()).unwrap();
    assert_eq!((spool.entries().count(), spool.corrupt()), (1, 0));
    assert_eq!(spool.requeue_rejected(&[]).unwrap(), 1);
    drop(spool);
    assert_eq!(start(&eet, disk.path()).retry_pending().unwrap(), (1, 0, 0));
    assert_eq!(eet.times(), ["2026-12-25T10:00:00+01:00"; 3]);
    assert_eq!(unsettled(disk.path()), 0);
}

/// The program itself, killed with SIGKILL while a message is on its way and
/// again while the sale waits. The send lines in the log show what goes out.
#[cfg(target_os = "linux")]
#[test]
fn killed_program_resends_the_stored_time() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, Command, Stdio};

    // Accepts connections and never answers, so each send hangs until its limit.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dir = tempdir().unwrap();
    let cfg = dir.path().join("openeet.toml");
    let p12 = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/playground-CZ00000019.p12");
    std::fs::write(
        &cfg,
        format!(
            "eic_popl = \"CZ00000019\"\nid_jednotky = 11\nid_pokl = \"L0001\"\ncertificate = \"{p12}\"\n\
             certificate_password = \"aaaa1111\"\nenvironment = \"https://{}/\"\nspool_dir = \"spool\"\n",
            silent.local_addr().unwrap()
        ),
    )
    .unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_openeet"))
            .arg("-c")
            .arg(&cfg)
            .arg("run")
            .env_remove("OPENEET_CERT_PASSWORD")
            .env("RUST_LOG", "info")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    // Reads the log up to the next send, then kills the program there.
    let send_line_then_kill = |mut child: Child| {
        let log = BufReader::new(child.stderr.take().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for l in log.lines().map_while(Result::ok).filter(|l| l.contains("EET send [")) {
                let _ = tx.send(l);
            }
        });
        let line = rx.recv_timeout(std::time::Duration::from_secs(15));
        child.kill().unwrap();
        child.wait().unwrap();
        line.expect("openeet sent nothing")
    };

    let mut child = run();
    writeln!(child.stdin.as_mut().unwrap(), "SALE|137|2026-12-15 10:00:00|121.00").unwrap();
    let mut lines = vec![send_line_then_kill(child)];
    for _ in 0..2 {
        lines.push(send_line_then_kill(run()));
    }
    for (i, l) in lines.iter().enumerate() {
        assert!(l.contains("porad_cis=137 dat_trzby=2026-12-15T10:00:00+01:00 celk_trzba=121.00"), "{l}");
        assert!(l.contains(&format!("prvni_zaslani={}", i == 0)), "{l}");
    }
    assert_eq!(Spool::peek(&dir.path().join("spool")).count(State::Pending), 1);
}
