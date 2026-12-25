//! Service behaviour with a scripted transport (no network).

use std::sync::{Arc, Mutex};

use chrono::NaiveDateTime;

use openeet::cert::CashierCert;
use openeet::client::{PostResult, Transport};
use openeet::model::{RegisterIdentity, RegisterSale};
use openeet::spool::{Spool, State};
use openeet::service::{CashierWarning, EetService, Outcome};

fn test_cert() -> CashierCert {
    let der = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/playground-CZ00000019.p12"
    ))
    .unwrap();
    CashierCert::from_p12_der(&der, "aaaa1111").unwrap()
}

#[derive(Clone, Default)]
struct Script {
    replies: Arc<Mutex<Vec<PostResult>>>,
    sent: Arc<Mutex<Vec<String>>>,
}

impl Transport for Script {
    fn post(&self, xml: &str) -> PostResult {
        self.sent.lock().unwrap().push(xml.to_string());
        self.replies.lock().unwrap().remove(0)
    }
}

fn ok_reply(pok: &str) -> PostResult {
    PostResult::Body(format!(
        r#"<S:Envelope xmlns:S="http://schemas.xmlsoap.org/soap/envelope/"><S:Body><Odpoved xmlns="http://fs.gov.cz/eet/schema/v4"><Hlavicka dat_prij="2026-12-05T10:00:01+01:00"/><Potvrzeni pok="{pok}" test="true"/></Odpoved></S:Body></S:Envelope>"#
    ))
}

fn err_reply(code: i32) -> PostResult {
    PostResult::Body(format!(
        r#"<Odpoved xmlns="http://fs.gov.cz/eet/schema/v4"><Hlavicka/><Chyba kod="{code}">x</Chyba></Odpoved>"#
    ))
}

fn service(script: &Script) -> EetService {
    let identity = RegisterIdentity {
        eic_popl: "CZ00000019".into(),
        id_jednotky: 11,
        id_pokl: "QMP2000".into(),
        eic_poverujiciho: None,
        povereni_vice_popl: false,
    };
    EetService::new(identity, test_cert(), Box::new(script.clone()), Spool::in_memory())
        .unwrap()
}

fn sale(n: &str, amount: &str) -> RegisterSale {
    RegisterSale {
        porad_cis: n.into(),
        dat_trzby: NaiveDateTime::parse_from_str("2026-12-05 10:00:00", "%Y-%m-%d %H:%M:%S").unwrap(),
        celk_trzba: amount.parse().unwrap(),
        id_pokl: None,
        urceno_cerp_zuct: None,
        cerp_zuct: None,
    }
}

const POK: &str = "0a1b2c3d-1111-4222-8333-444455556666-ff";

#[test]
fn confirmed_first_time() {
    let s = Script::default();
    s.replies.lock().unwrap().push(ok_reply(POK));
    let svc = service(&s);
    let o = svc.record(&sale("1", "81.60"));
    assert!(matches!(o, Outcome::Confirmed { ref pok, test: true, .. } if pok == POK));
    let sent = s.sent.lock().unwrap();
    assert!(sent[0].contains("prvni_zaslani=\"true\""));
    assert!(sent[0].contains("celk_trzba=\"81.60\""));
    assert!(sent[0].contains("dat_trzby=\"2026-12-05T10:00:00+01:00\""));
    // Confirmed on the first try: nothing stored.
    assert_eq!(svc.with_spool(|s| s.count(State::Pending)), 0);
}

#[test]
fn offline_then_resend_with_new_uuid() {
    let s = Script::default();
    s.replies.lock().unwrap().extend([
        PostResult::NoAnswer("timeout".into()),
        err_reply(-1),
        ok_reply(POK),
    ]);
    let svc = service(&s);
    assert!(matches!(svc.record(&sale("2", "-121")), Outcome::Queued { .. }));
    assert_eq!(svc.retry_pending().unwrap(), (0, 1, 0));
    assert_eq!(svc.retry_pending().unwrap(), (1, 0, 0));

    let sent = s.sent.lock().unwrap();
    assert_eq!(sent.len(), 3);
    assert!(sent[0].contains("prvni_zaslani=\"true\""));
    assert!(sent[1].contains("prvni_zaslani=\"false\""));
    assert!(sent[2].contains("prvni_zaslani=\"false\""));
    let uuid = |x: &str| x.split("uuid_zpravy=\"").nth(1).unwrap()[..36].to_string();
    assert_ne!(uuid(&sent[0]), uuid(&sent[1]));
    assert_ne!(uuid(&sent[1]), uuid(&sent[2]));
    assert!(sent[2].contains("celk_trzba=\"-121.00\""));
}

#[test]
fn rejected_is_not_resent() {
    let s = Script::default();
    s.replies.lock().unwrap().push(err_reply(4));
    let svc = service(&s);
    assert!(matches!(svc.record(&sale("3", "10")), Outcome::Rejected { code: 4, .. }));
    assert_eq!(svc.retry_pending().unwrap(), (0, 0, 0));
    assert_eq!(s.sent.lock().unwrap().len(), 1);
}

#[test]
fn register_retry_of_rejected_sale_is_sent_again() {
    let s = Script::default();
    s.replies.lock().unwrap().extend([err_reply(4), ok_reply(POK)]);
    let svc = service(&s);
    assert!(matches!(svc.record(&sale("6", "10")), Outcome::Rejected { code: 4, .. }));
    // The cashier fixed the cause and tenders the same receipt again.
    assert!(matches!(svc.record(&sale("6", "10")), Outcome::Confirmed { .. }));
    assert_eq!(s.sent.lock().unwrap().len(), 2);
    assert_eq!(svc.with_spool(|s| s.count(State::Rejected)), 0);
}

#[test]
fn repeated_sale_is_not_sent_twice() {
    let s = Script::default();
    s.replies.lock().unwrap().push(ok_reply(POK));
    let svc = service(&s);
    svc.record(&sale("4", "10"));
    let again = svc.record(&sale("4", "10"));
    assert!(matches!(again, Outcome::Confirmed { ref pok, .. } if pok == POK));
    assert_eq!(s.sent.lock().unwrap().len(), 1);
}

#[test]
fn invalid_register_data_is_refused() {
    let s = Script::default();
    let svc = service(&s);
    assert!(matches!(svc.record(&sale("č-5", "10")), Outcome::Invalid { .. }));
    assert!(s.sent.lock().unwrap().is_empty());
}

fn service_on_disk(script: &Script, dir: &std::path::Path) -> EetService {
    let identity = RegisterIdentity {
        eic_popl: "CZ00000019".into(),
        id_jednotky: 11,
        id_pokl: "QMP2000".into(),
        eic_poverujiciho: None,
        povereni_vice_popl: false,
    };
    EetService::new(identity, test_cert(), Box::new(script.clone()), Spool::open_or_memory(dir).unwrap()).unwrap()
}

fn json_files(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|f| f.path().extension().and_then(|e| e.to_str()) == Some("json"))
        .count()
}

#[test]
fn disk_written_only_for_unconfirmed_sales() {
    let dir = tempfile::tempdir().unwrap();
    let s = Script::default();
    s.replies.lock().unwrap().extend([
        ok_reply(POK),                           // sale 1 confirmed at once
        PostResult::NoAnswer("offline".into()),  // sale 2 offline
    ]);
    let svc = service_on_disk(&s, dir.path());
    assert!(matches!(svc.record(&sale("1", "10")), Outcome::Confirmed { .. }));
    assert_eq!(json_files(dir.path()), 0, "confirmed sale must not be written");
    assert!(matches!(svc.record(&sale("2", "20")), Outcome::Queued { .. }));
    assert_eq!(json_files(dir.path()), 1);
    drop(svc);

    // Power cut: a new process finds the unsent sale and delivers it.
    s.replies.lock().unwrap().push(ok_reply(POK));
    let svc = service_on_disk(&s, dir.path());
    assert_eq!(svc.retry_pending().unwrap(), (1, 0, 0));
    assert_eq!(json_files(dir.path()), 0, "confirmed sale must be deleted");
    let sent = s.sent.lock().unwrap();
    assert!(sent[2].contains("prvni_zaslani=\"false\""));
    assert!(sent[2].contains("porad_cis=\"2\""));
}

#[test]
fn offline_warning_after_limit() {
    let s = Script::default();
    s.replies.lock().unwrap().push(PostResult::NoAnswer("timeout".into()));
    let svc = service(&s);
    assert!(svc.register_warning(Some(chrono::Duration::minutes(60))).is_none());
    // The test sale is from 2026-12-05, so it is long past the limit.
    assert!(matches!(svc.record(&sale("7", "10")), Outcome::Queued { .. }));
    let w = svc.register_warning(Some(chrono::Duration::minutes(60))).unwrap();
    assert!(matches!(w, CashierWarning::Offline { count: 1, .. }), "{w:?}");
    assert!(svc.register_warning(Some(chrono::Duration::days(3650))).is_none());
}

#[test]
fn sale_is_saved_before_sending_and_sold_with_warning_without_storage() {
    // Written before the send (a crash during sending leaves it in the spool),
    // deleted after the POK.
    struct Spy(std::path::PathBuf, Arc<Mutex<Vec<usize>>>);
    impl Transport for Spy {
        fn post(&self, _xml: &str) -> PostResult {
            self.1.lock().unwrap().push(json_files(&self.0));
            ok_reply(POK)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let identity = RegisterIdentity {
        eic_popl: "CZ00000019".into(),
        id_jednotky: 11,
        id_pokl: "QMP2000".into(),
        eic_poverujiciho: None,
        povereni_vice_popl: false,
    };
    let spy = Spy(dir.path().to_path_buf(), seen.clone());
    let svc = EetService::new(identity, test_cert(), Box::new(spy), Spool::open(dir.path()).unwrap()).unwrap();
    assert!(matches!(svc.record(&sale("8", "10")), Outcome::Confirmed { .. }));
    assert_eq!(*seen.lock().unwrap(), vec![1]);
    assert_eq!(json_files(dir.path()), 0);

    // Spool directory unusable: the sale still goes out,
    // the cashier gets the storage warning, and an unsent one stays in memory.
    let file = dir.path().join("not-a-dir");
    std::fs::write(&file, b"x").unwrap();
    let s2 = Script::default();
    s2.replies.lock().unwrap().extend([ok_reply(POK), PostResult::NoAnswer("down".into()), ok_reply(POK)]);
    let svc2 = service_on_disk(&s2, &file);
    assert!(matches!(svc2.record(&sale("9", "10")), Outcome::Confirmed { .. }));
    assert_eq!(svc2.register_warning(None), Some(CashierWarning::Storage));
    assert!(matches!(svc2.record(&sale("10", "10")), Outcome::Queued { .. }));
    assert_eq!(svc2.retry_pending().unwrap(), (1, 0, 0));
}

#[test]
fn one_stuck_sale_does_not_hold_back_the_others() {
    let s = Script::default();
    // Three sales go offline; on resend the oldest keeps failing (-1) but the
    // two after it get through.
    s.replies.lock().unwrap().extend([
        PostResult::NoAnswer("down".into()),
        PostResult::NoAnswer("down".into()),
        PostResult::NoAnswer("down".into()),
        err_reply(-1),
        ok_reply(POK),
        ok_reply(POK),
    ]);
    let svc = service(&s);
    let mut a = sale("10", "1");
    a.dat_trzby = NaiveDateTime::parse_from_str("2026-12-05 09:00:00", "%Y-%m-%d %H:%M:%S").unwrap();
    for x in [sale("11", "2"), a, sale("12", "3")] {
        assert!(matches!(svc.record(&x), Outcome::Queued { .. }));
    }
    assert_eq!(svc.retry_pending().unwrap(), (2, 1, 0));
    // Oldest first.
    assert!(s.sent.lock().unwrap()[3].contains("porad_cis=\"10\""));
}

#[test]
fn network_down_stops_the_round_after_three() {
    let s = Script::default();
    s.replies.lock().unwrap().extend((0..8).map(|_| PostResult::NoAnswer("down".into())));
    let svc = service(&s);
    for n in 20..25 {
        assert!(matches!(svc.record(&sale(&n.to_string(), "1")), Outcome::Queued { .. }));
    }
    assert_eq!(svc.retry_pending().unwrap(), (0, 5, 0));
    assert_eq!(s.sent.lock().unwrap().len(), 5 + 3);
}

#[test]
fn corrupt_spool_file_warns_the_cashier() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("x.json"), b"garbage").unwrap();
    let svc = service_on_disk(&Script::default(), dir.path());
    assert_eq!(svc.register_warning(None), Some(CashierWarning::CorruptSales(1)));
}

#[test]
fn spool_in_ram_sells_with_a_warning() {
    let shm = std::path::Path::new("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let dir = tempfile::tempdir_in(shm).unwrap();
    let s = Script::default();
    s.replies.lock().unwrap().push(ok_reply(POK));
    let svc = service_on_disk(&s, dir.path());
    assert!(matches!(svc.record(&sale("1", "10")), Outcome::Confirmed { .. }));
    assert_eq!(svc.register_warning(None), Some(CashierWarning::Storage));
}

/// The background resend and the register can hit the same sale at the same
/// moment (register retry while the resend thread is sending it). Only one
/// message may go out; the other side gets "offline" and the register retry
/// after that gets the POK without a second send.
#[test]
fn same_sale_is_never_sent_twice_at_once() {
    use std::sync::mpsc;

    struct Slow {
        entered: Mutex<mpsc::Sender<()>>,
        release: Mutex<mpsc::Receiver<()>>,
        posts: Arc<Mutex<usize>>,
    }
    impl Transport for Slow {
        fn post(&self, _xml: &str) -> PostResult {
            *self.posts.lock().unwrap() += 1;
            self.entered.lock().unwrap().send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            ok_reply(POK)
        }
    }
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let posts = Arc::new(Mutex::new(0));
    let identity = RegisterIdentity {
        eic_popl: "CZ00000019".into(),
        id_jednotky: 11,
        id_pokl: "QMP2000".into(),
        eic_poverujiciho: None,
        povereni_vice_popl: false,
    };
    let slow = Slow { entered: Mutex::new(entered_tx), release: Mutex::new(release_rx), posts: posts.clone() };
    let svc = Arc::new(EetService::new(identity, test_cert(), Box::new(slow), Spool::in_memory()).unwrap());

    let first = {
        let svc = svc.clone();
        std::thread::spawn(move || svc.record(&sale("77", "10")))
    };
    entered_rx.recv().unwrap(); // first send is on the wire now

    // Register retry of the same receipt and a resend round, both while it is in flight.
    assert!(matches!(svc.record(&sale("77", "10")), Outcome::Queued { .. }));
    assert_eq!(svc.retry_pending().unwrap(), (0, 1, 0));
    assert_eq!(*posts.lock().unwrap(), 1, "second message sent while the first was in flight");

    release_tx.send(()).unwrap();
    assert!(matches!(first.join().unwrap(), Outcome::Confirmed { .. }));
    // Afterwards: the retry gets the POK, nothing sent, nothing left to resend.
    assert!(matches!(svc.record(&sale("77", "10")), Outcome::Confirmed { ref pok, .. } if pok == POK));
    assert_eq!(svc.retry_pending().unwrap(), (0, 0, 0));
    assert_eq!(*posts.lock().unwrap(), 1);
}

fn sale_at(n: &str, amount: &str, time: &str) -> RegisterSale {
    RegisterSale { dat_trzby: time.parse().unwrap(), ..sale(n, amount) }
}

/// `dat_trzby` of every message sent, in order.
fn sent_times(s: &Script) -> Vec<String> {
    let sent = s.sent.lock().unwrap();
    sent.iter().map(|x| x.split(" dat_trzby=\"").nth(1).unwrap()[..19].to_string()).collect()
}

/// EET rejects a receipt, the cause is fixed, openeet restarts and the cashier
/// pays the receipt again. The register reports it with a new time, but for EET
/// it must stay one sale, also when `requeue` follows.
#[test]
fn receipt_paid_again_after_restart_is_one_sale() {
    let dir = tempfile::tempdir().unwrap();
    let s = Script::default();
    s.replies.lock().unwrap().extend([err_reply(4), ok_reply(POK)]);
    let svc = service_on_disk(&s, dir.path());
    assert!(matches!(svc.record(&sale_at("500", "100", "2026-12-25T10:00:00")), Outcome::Rejected { .. }));
    drop(svc);

    let svc = service_on_disk(&s, dir.path());
    // Two days later: an open receipt has no time limit.
    assert!(matches!(svc.record(&sale_at("500", "100", "2026-12-27T10:03:00")), Outcome::Confirmed { .. }));
    assert_eq!(sent_times(&s), ["2026-12-25T10:00:00", "2026-12-25T10:00:00"]);
    drop(svc);

    let mut spool = Spool::open(dir.path()).unwrap();
    assert_eq!(spool.requeue_rejected(&[]).unwrap(), 0);
    assert_eq!(spool.entries().count(), 0);
}

/// Power fails while a sale is being sent. After the start the background
/// resend and the cashier both bring the same receipt.
#[test]
fn receipt_paid_again_after_power_cut_is_one_sale() {
    // The "power cut": the process dies inside the send.
    struct Dies;
    impl Transport for Dies {
        fn post(&self, _: &str) -> PostResult {
            panic!("power cut")
        }
    }
    for cashier_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let identity = RegisterIdentity {
            eic_popl: "CZ00000019".into(),
            id_jednotky: 11,
            id_pokl: "QMP2000".into(),
            eic_poverujiciho: None,
            povereni_vice_popl: false,
        };
        let svc = EetService::new(identity, test_cert(), Box::new(Dies), Spool::open(dir.path()).unwrap()).unwrap();
        let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            svc.record(&sale_at("500", "100", "2026-12-25T10:00:00"))
        }));
        assert!(died.is_err());
        drop(svc);
        assert_eq!(json_files(dir.path()), 1);

        let s = Script::default();
        s.replies.lock().unwrap().push(ok_reply(POK));
        let svc = service_on_disk(&s, dir.path());
        let again = sale_at("500", "100", "2026-12-25T10:03:00");
        if cashier_first {
            assert!(matches!(svc.record(&again), Outcome::Confirmed { .. }));
            assert_eq!(svc.retry_pending().unwrap(), (0, 0, 0));
        } else {
            assert_eq!(svc.retry_pending().unwrap(), (1, 0, 0));
            assert!(matches!(svc.record(&again), Outcome::Confirmed { .. }));
        }
        assert_eq!(sent_times(&s), ["2026-12-25T10:00:00"]);
        assert!(s.sent.lock().unwrap()[0].contains("prvni_zaslani=\"false\""));
    }
}

/// The settings were wrong (here the taxpayer's DIČ). After the fix the
/// receipt must go out with the corrected data, not with what was stored.
#[test]
fn receipt_paid_again_uses_the_corrected_settings() {
    let dir = tempfile::tempdir().unwrap();
    let s = Script::default();
    s.replies.lock().unwrap().extend([err_reply(6), ok_reply(POK)]);
    let with_eic = |eic: &str| {
        let identity = RegisterIdentity {
            eic_popl: eic.into(),
            id_jednotky: 11,
            id_pokl: "QMP2000".into(),
            eic_poverujiciho: None,
            povereni_vice_popl: false,
        };
        EetService::new(identity, test_cert(), Box::new(s.clone()), Spool::open(dir.path()).unwrap()).unwrap()
    };
    with_eic("CZ12345678").record(&sale_at("1", "10", "2026-12-25T10:00:00"));
    with_eic("CZ00000019").record(&sale_at("1", "10", "2026-12-25T10:03:00"));
    let sent = s.sent.lock().unwrap();
    assert!(sent[0].contains("eic_popl=\"CZ12345678\""));
    assert!(sent[1].contains("eic_popl=\"CZ00000019\""));
    assert!(sent[1].contains("dat_trzby=\"2026-12-25T10:00:00+01:00\""));
    assert_eq!(json_files(dir.path()) + json_files(&dir.path().join("rejected")), 0);
}

#[test]
fn different_sales_are_never_taken_for_a_repeat() {
    let s = Script::default();
    s.replies.lock().unwrap().extend((0..4).map(|_| ok_reply(POK)));
    let svc = service(&s);
    for x in [
        sale_at("1", "100", "2026-12-25T10:00:00"),
        sale_at("1", "250", "2026-12-25T10:00:00"), // another amount
        sale_at("2", "100", "2026-12-25T10:00:00"), // another receipt
        sale_at("1", "100", "2026-12-26T10:00:00"), // the receipt counter was reset
    ] {
        assert!(matches!(svc.record(&x), Outcome::Confirmed { .. }));
    }
    assert_eq!(s.sent.lock().unwrap().len(), 4);
}

/// `requeue` resends what only openeet can still deliver: an issued receipt
/// that EET rejected on a later resend. A receipt the register blocked is left
/// out unless its number is given.
#[test]
fn requeue_leaves_out_receipts_the_register_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let s = Script::default();
    s.replies.lock().unwrap().extend([PostResult::NoAnswer("down".into()), err_reply(4), err_reply(4)]);
    let svc = service_on_disk(&s, dir.path());
    assert!(matches!(svc.record(&sale("1", "10")), Outcome::Queued { .. }));
    assert_eq!(svc.retry_pending().unwrap(), (0, 0, 1));
    assert!(matches!(svc.record(&sale("2", "20")), Outcome::Rejected { .. }));
    drop(svc);

    let mut spool = Spool::open(dir.path()).unwrap();
    assert_eq!(spool.requeue_rejected(&[]).unwrap(), 1);
    let left: Vec<_> = spool.entries().filter(|(_, e)| e.state == State::Rejected).collect();
    assert_eq!(left[0].1.data.porad_cis, "2");
    assert_eq!(spool.requeue_rejected(&["2".into()]).unwrap(), 1);
    assert_eq!(spool.count(State::Pending), 2);
}

/// A sale file written by version 0.5.0 is delivered and then deleted.
#[test]
fn file_from_an_older_version_is_sent_and_deleted() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("0123456789abcdef01234567.json"),
        r#"{"data":{"eic_popl":"CZ00000019","eic_poverujiciho":null,"povereni_vice_popl":false,"id_jednotky":11,
            "id_pokl":"QMP2000","porad_cis":"7","dat_trzby":"2026-12-23T10:00:00+01:00","celk_trzba":12100,
            "urceno_cerp_zuct":null,"cerp_zuct":null},
            "state":"pending","attempts":2,"last_error_code":null,"last_error":"timeout"}"#,
    )
    .unwrap();
    let s = Script::default();
    s.replies.lock().unwrap().push(ok_reply(POK));
    let svc = service_on_disk(&s, dir.path());
    assert_eq!(svc.retry_pending().unwrap(), (1, 0, 0));
    assert!(s.sent.lock().unwrap()[0].contains("dat_trzby=\"2026-12-23T10:00:00+01:00\" "));
    assert_eq!(json_files(dir.path()), 0);
}

/// The data partition is missing at the start and comes back: the next resend
/// round writes the unsent sales down and the cashier's warning ends.
#[test]
fn storage_recovers_without_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool");
    std::fs::write(&spool, b"x").unwrap();
    let s = Script::default();
    s.replies.lock().unwrap().extend((0..3).map(|_| PostResult::NoAnswer("down".into())));
    let svc = service_on_disk(&s, &spool);
    svc.record(&sale("1", "10"));
    assert_eq!(svc.retry_pending().unwrap(), (0, 1, 0));
    assert!(svc.register_warning(None).is_some());

    std::fs::remove_file(&spool).unwrap();
    assert_eq!(svc.retry_pending().unwrap(), (0, 1, 0));
    assert_eq!(json_files(&spool), 1);
    assert!(svc.register_warning(None).is_none());
}

/// The register did not take the answer, so the receipt stays open and is paid
/// the next morning, here also after a restart. EET must get one sale.
#[test]
fn lost_answer_is_repeated_the_next_day() {
    for first in [ok_reply(POK), PostResult::NoAnswer("down".into())] {
        for restart in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let s = Script::default();
            s.replies.lock().unwrap().extend([first.clone(), ok_reply(POK), ok_reply(POK)]);
            let mut svc = service_on_disk(&s, dir.path());
            let (outcome, ticket) = svc.record_for_register(&sale_at("7", "121", "2026-12-23T20:00:00"));
            svc.told(ticket, &outcome, false);
            if restart {
                drop(svc);
                svc = service_on_disk(&s, dir.path());
            }
            svc.retry_pending().unwrap();
            let again = svc.record(&sale_at("7", "121", "2026-12-24T08:00:00"));
            assert!(matches!(again, Outcome::Confirmed { pok, .. } if pok == POK));
            assert!(sent_times(&s).iter().all(|t| t == "2026-12-23T20:00:00"));
            assert_eq!(svc.with_spool(|p| p.entries().count()), 0, "settled, nothing is kept");
            assert_eq!(json_files(&dir.path().join("confirmed")), 0);
        }
    }
}

/// `requeue` sends a receipt that is still open on the register; the cashier
/// pays it the next day after a restart.
#[test]
fn blocked_receipt_confirmed_in_background_is_one_sale() {
    let dir = tempfile::tempdir().unwrap();
    let s = Script::default();
    s.replies.lock().unwrap().extend([err_reply(4), ok_reply(POK)]);
    let svc = service_on_disk(&s, dir.path());
    svc.record(&sale_at("500", "100", "2026-12-25T20:00:00"));
    svc.with_spool(|p| p.requeue_rejected(&["500".into()]).unwrap());
    assert_eq!(svc.retry_pending().unwrap(), (1, 0, 0));
    drop(svc);
    let svc = service_on_disk(&s, dir.path());
    assert!(matches!(svc.record(&sale_at("500", "100", "2026-12-26T08:00:00")), Outcome::Confirmed { .. }));
    assert_eq!(sent_times(&s).len(), 2, "the rejected send and the requeued one");
}

/// EET may have the unanswered message, so the repeat must be identical even
/// when the settings have changed since.
#[test]
fn unanswered_sale_is_repeated_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let s = Script::default();
    s.replies.lock().unwrap().extend([PostResult::NoAnswer("timeout".into()), ok_reply(POK)]);
    let with_unit = |unit| {
        let identity = RegisterIdentity {
            eic_popl: "CZ00000019".into(),
            id_jednotky: unit,
            id_pokl: "QMP2000".into(),
            eic_poverujiciho: None,
            povereni_vice_popl: false,
        };
        EetService::new(identity, test_cert(), Box::new(s.clone()), Spool::open(dir.path()).unwrap()).unwrap()
    };
    with_unit(11).record(&sale_at("1", "10", "2026-12-25T10:00:00"));
    with_unit(12).record(&sale_at("1", "10", "2026-12-25T10:03:00"));
    assert!(s.sent.lock().unwrap()[1].contains("id_jednotky=\"11\""));
}

/// The disk was away and comes back with a sale that was meanwhile paid again
/// and confirmed under a new time.
#[test]
fn sale_settled_while_the_disk_was_away_is_not_sent_again() {
    let dir = tempfile::tempdir().unwrap();
    let (spool, away) = (dir.path().join("spool"), dir.path().join("away"));
    let s = Script::default();
    s.replies.lock().unwrap().extend([err_reply(4), ok_reply(POK), ok_reply(POK)]);
    let svc = service_on_disk(&s, &spool);
    svc.record(&sale_at("7", "121", "2026-12-23T10:00:00"));
    svc.with_spool(|p| p.requeue_rejected(&["7".into()]).unwrap());
    drop(svc);
    std::fs::rename(&spool, &away).unwrap();
    std::fs::write(&spool, b"x").unwrap();

    let svc = service_on_disk(&s, &spool);
    assert!(matches!(svc.record(&sale_at("7", "121", "2026-12-23T10:05:00")), Outcome::Confirmed { .. }));
    std::fs::remove_file(&spool).unwrap();
    std::fs::rename(&away, &spool).unwrap();
    assert_eq!(svc.retry_pending().unwrap(), (0, 0, 0));
    assert_eq!(json_files(&spool), 0);
}
