//! Ties a register link to the EET service and keeps both going.

use std::io::{Read, Write};
use std::ops::ControlFlow;

use crate::error::Result;
use crate::quorion::QuorionLink;
use crate::register::{Event, RegisterLink, format_outcome};
use crate::service::EetService;

/// Serves the register until its link ends or fails. Warns the cashier about
/// sales unsent for longer than `offline_limit`.
pub fn serve(link: &mut dyn RegisterLink, svc: &EetService, offline_limit: Option<chrono::Duration>) -> Result<()> {
    while let Some(event) = link.next()? {
        match event {
            Event::Sale(sale) => {
                let (outcome, ticket) = svc.record_for_register(&sale);
                log::info!("{}", format_outcome(&sale, &outcome));
                let taken = link.report(&sale, &outcome, svc.register_warning(offline_limit).as_ref());
                svc.told(ticket, &outcome, matches!(taken, Ok(true)));
                taken?;
            }
            Event::Echo => link.report_check(&svc.check_setup())?,
        }
    }
    Ok(())
}

/// Serves a register whose port may be missing or break (register off, USB
/// unplugged): opens it again each time, so the program and its background
/// resend go on. `pause` is called before each new attempt and can end the loop.
pub fn serve_reconnecting<P: Read + Write>(
    link: &mut QuorionLink<P>,
    svc: &EetService,
    offline_limit: Option<chrono::Duration>,
    mut open: impl FnMut() -> Result<(P, String)>,
    mut pause: impl FnMut() -> ControlFlow<()>,
) {
    let mut missing_logged = false;
    loop {
        match open() {
            Ok((port, dev)) => {
                missing_logged = false;
                log::info!("register: Quorion on {dev}");
                link.set_port(port);
                match serve(link, svc, offline_limit) {
                    Ok(()) => log::warn!("register: link closed; reopening"),
                    Err(e) => log::error!("register: link error: {e}; reopening"),
                }
                // Release the old device now; otherwise the replugged register
                // re-enumerates as the next /dev/ttyACM number.
                link.close_port();
            }
            Err(e) if !missing_logged => {
                log::error!("register: {e}; retrying");
                missing_logged = true;
            }
            Err(_) => {}
        }
        if pause().is_break() {
            return;
        }
    }
}
