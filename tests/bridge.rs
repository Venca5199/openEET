//! The bridge between register and EET when the register comes and goes.

use std::cell::Cell;
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::ops::ControlFlow;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use openeet::Error;
use openeet::bridge::serve_reconnecting;
use openeet::cert::CashierCert;
use openeet::client::{PostResult, Transport};
use openeet::model::RegisterIdentity;
use openeet::quorion::{BoxInfo, QuorionLink, build_frame};
use openeet::service::EetService;
use openeet::spool::Spool;

/// Confirms everything.
#[derive(Clone, Default)]
struct Eet(Arc<Mutex<Vec<String>>>);

impl Transport for Eet {
    fn post(&self, xml: &str) -> PostResult {
        self.0.lock().unwrap().push(xml.to_string());
        PostResult::Body(
            r#"<Odpoved xmlns="http://fs.gov.cz/eet/schema/v4"><Hlavicka/><Potvrzeni pok="0a1b2c3d-1111-4222-8333-444455556666-ff" test="true"/></Odpoved>"#.into(),
        )
    }
}

/// A register that sends its lines, ACKs ours and is then unplugged. It counts
/// as open until openeet lets go of it.
struct Plug {
    input: VecDeque<u8>,
    output: Rc<std::cell::RefCell<Vec<u8>>>,
    open: Rc<Cell<bool>>,
}

impl Read for Plug {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        b[0] = self.input.pop_front().ok_or(ErrorKind::BrokenPipe)?;
        Ok(1)
    }
}

impl Write for Plug {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.output.borrow_mut().extend_from_slice(b);
        if b.len() > 7 {
            for x in build_frame(&[0x06]).into_iter().rev() {
                self.input.push_front(x);
            }
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for Plug {
    fn drop(&mut self) {
        self.open.set(false);
    }
}

#[test]
fn register_is_served_again_after_each_unplug() {
    let der = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/playground-CZ00000019.p12")).unwrap();
    let identity = RegisterIdentity {
        eic_popl: "CZ00000019".into(),
        id_jednotky: 11,
        id_pokl: "L0001".into(),
        eic_poverujiciho: None,
        povereni_vice_popl: false,
    };
    let eet = Eet::default();
    let cert = CashierCert::from_p12_der(&der, "aaaa1111").unwrap();
    let svc = EetService::new(identity, cert, Box::new(eet.clone()), Spool::in_memory()).unwrap();
    let info = BoxInfo { release: "t".into(), eic: "CZ00000019".into(), unit: "11".into(), delegating: None };
    let mut link = QuorionLink::new(info).with_register_time();

    let sale = |n: &str, time: &str| {
        ["100=V1.10", &format!("120=2026-12-25T{time}"), "150=100.00", &format!("155={n}"), "999=receipt"]
            .iter()
            .flat_map(|l| build_frame(l.as_bytes()))
            .collect::<VecDeque<u8>>()
    };
    // Unplugged after sale 1, missing for a while, then the register repeats
    // sale 1 (it missed the answer), is unplugged again and sends sale 2.
    let mut plugs = VecDeque::from([
        Some(sale("1", "10:00:00")),
        None,
        None,
        Some(sale("1", "10:02:00")),
        Some(sale("2", "10:05:00")),
    ]);
    let open = Rc::new(Cell::new(false));
    let output = Rc::new(std::cell::RefCell::new(Vec::new()));
    let left = Cell::new(plugs.len());
    serve_reconnecting(
        &mut link,
        &svc,
        None,
        || {
            assert!(!open.get(), "the old port must be released before opening again");
            let input = plugs.pop_front().unwrap().ok_or(Error::Config("no such device".into()))?;
            open.set(true);
            Ok((Plug { input, output: output.clone(), open: open.clone() }, "/dev/ttyACM0".into()))
        },
        || {
            left.set(left.get() - 1);
            if left.get() == 0 { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
        },
    );

    let sent = eet.0.lock().unwrap();
    assert_eq!(sent.len(), 2, "sale 1 repeated after the unplug is not sent again");
    assert!(sent[0].contains("porad_cis=\"1\"") && sent[1].contains("porad_cis=\"2\""));
    let answered = String::from_utf8_lossy(&output.borrow()).matches("002=0a1b2c3d").count();
    assert_eq!(answered, 3, "each report gets its POK");
}
