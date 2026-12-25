use std::io::{self, BufReader};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};

use openeet::cert::CashierCert;
use openeet::client::HttpTransport;
use openeet::config::{Config, LinkKind};
use openeet::message::{build_signed_request, new_header};
use openeet::model::{Amount, RegisterSale, SaleData, format_datetime};
use openeet::spool::{OpenError, Receipt, Spool, State, in_ram};
use openeet::quorion::{self, QuorionLink};
use openeet::response::Warning;
use openeet::register::{LineLink, RegisterLink, format_outcome};
use openeet::service::{Check, EetService, Outcome};
use openeet::Result;

#[derive(Parser)]
#[command(version, about = "Cash register bridge to the Czech EET 2.0 system")]
struct Cli {
    /// Configuration file.
    #[arg(short, long, default_value = "openeet.toml")]
    config: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the bridge: read sales from the register link, send them, report back,
    /// and resend unconfirmed sales in the background. The link is set by
    /// `register_link` (Quorion on a serial device, or the line protocol on stdin/stdout).
    Run,
    /// Record one sale now (same as the register would).
    Sale {
        /// Receipt number (porad_cis).
        number: String,
        /// Total in CZK, e.g. 81.60; negative for storno.
        amount: String,
        /// Sale time "YYYY-MM-DD HH:MM:SS" (default: now).
        #[arg(long)]
        time: Option<String>,
    },
    /// Send a sale in verification mode (nothing is recorded) to test the setup.
    Check {
        #[arg(default_value = "1.00")]
        amount: String,
    },
    /// Resend all unconfirmed sales once.
    Retry,
    /// Put rejected sales back into the resend queue (after fixing the cause).
    Requeue {
        /// Receipt numbers to put back. Without them: all except receipts the
        /// register blocked, because the cashier pays those again.
        numbers: Vec<String>,
    },
    /// Show certificate and the sales that are not confirmed yet.
    Status {
        #[arg(long, default_value_t = 20)]
        last: u32,
    },
    /// Print a signed request for a test sale without sending it.
    Sign {
        #[arg(default_value = "1.00")]
        amount: String,
        #[arg(long)]
        verify_mode: bool,
    },
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .target(env_logger::Target::Stderr)
        .init();
    if let Err(e) = real_main() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn now_sale(number: &str, amount: &str, time: Option<&str>) -> Result<RegisterSale> {
    let dat_trzby = match time {
        Some(t) => chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S")
            .map_err(|_| openeet::Error::Invalid(format!("bad time '{t}'")))?,
        None => chrono::Utc::now().with_timezone(&chrono_tz::Europe::Prague).naive_local(),
    };
    Ok(RegisterSale {
        porad_cis: number.to_string(),
        dat_trzby,
        celk_trzba: amount.parse::<Amount>()?,
        id_pokl: None,
        urceno_cerp_zuct: None,
        cerp_zuct: None,
    })
}

fn build(cfg: &Config, spool: Spool) -> Result<EetService> {
    let cert = CashierCert::from_p12_file(&cfg.certificate, &cfg.password()?)?;
    if let Ok(d) = cert.days_left()
        && d < 30 {
            log::warn!("cashier certificate expires in {d} days ({})", cert.not_after());
        }
    let transport = HttpTransport::new(cfg.environment.url(), cfg.timeout());
    EetService::new(cfg.identity(), cert, Box::new(transport), spool)
}

/// Serves the register until its link ends or fails.
fn serve(link: &mut dyn RegisterLink, svc: &EetService) -> Result<()> {
    while let Some(sale) = link.next_sale()? {
        let outcome = svc.record(&sale);
        log::info!("{}", format_outcome(&sale, &outcome));
        link.report(&sale, &outcome)?;
    }
    Ok(())
}

fn print_outcome(o: &Outcome) {
    match o {
        Outcome::Confirmed { pok, test, warnings } => {
            println!("CONFIRMED  POK {pok}{}", if *test { "  (Playground, not valid)" } else { "" });
            print_warnings(warnings);
        }
        Outcome::Queued { reason } => println!("QUEUED  {reason}"),
        Outcome::Rejected { code, text } => println!("REJECTED  {code}: {text}"),
        Outcome::Invalid { text } => println!("INVALID  {text}"),
    }
}

fn print_check(c: &Check) {
    match c {
        Check::Valid { warnings } => {
            println!("VERIFIED  message is valid (verification mode, nothing recorded)");
            print_warnings(warnings);
        }
        Check::NoAnswer { reason } => println!("NO ANSWER  {reason}"),
        Check::Rejected { code, text } => println!("REJECTED  {code}: {text}"),
        Check::Invalid { text } => println!("INVALID  {text}"),
    }
}

fn print_warnings(warnings: &[Warning]) {
    for w in warnings {
        println!("  warning {}: {}", w.code, w.text);
    }
}

fn real_main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = Config::load(&cli.config)?;

    match cli.cmd {
        Cmd::Run => {
            let svc = Arc::new(build(&cfg, Spool::open_or_memory(&cfg.spool_dir)?)?);
            if let Ok(level) = std::env::var("RUST_LOG") {
                log::info!("log level RUST_LOG={level}");
            }
            log::info!(
                "openeet running: EIČ {} unit {} register {} -> {}",
                cfg.eic_popl,
                cfg.id_jednotky,
                cfg.id_pokl,
                cfg.environment.url()
            );
            let bg = Arc::clone(&svc);
            let every = Duration::from_secs(cfg.retry_interval_s.max(5));
            std::thread::spawn(move || {
                // First round right away: sales left over from a power cut.
                loop {
                    match bg.retry_pending() {
                        Ok((0, 0, 0)) => {}
                        Ok((ok, wait, bad)) => {
                            log::info!("resend: {ok} confirmed, {wait} still waiting, {bad} rejected")
                        }
                        Err(e) => log::error!("resend failed: {e}"),
                    }
                    std::thread::sleep(every);
                }
            });
            if cfg.register_link == LinkKind::Line {
                let mut link = LineLink::new(BufReader::new(io::stdin()), io::stdout());
                return serve(&mut link, &svc);
            }
            // The register link never ends the program: if the port is missing
            // (register off, USB unplugged) or breaks, keep resending in the
            // background and reopen the port.
            let info = quorion::BoxInfo {
                release: format!("openeet {}", env!("CARGO_PKG_VERSION")),
                eic: cfg.eic_popl.clone(),
                unit: cfg.id_jednotky.to_string(),
                delegating: cfg.eic_poverujiciho.clone(),
            };
            let mut link: Option<QuorionLink<Box<dyn serialport::SerialPort>>> = None;
            let mut port_missing_logged = false;
            loop {
                let (port, dev) = match quorion::open_register(&cfg.register_device, cfg.register_baud) {
                    Ok(p) => p,
                    Err(e) => {
                        if !port_missing_logged {
                            log::error!("register: cannot open {}: {e}; retrying", cfg.register_device);
                            port_missing_logged = true;
                        }
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    }
                };
                port_missing_logged = false;
                log::info!("register: Quorion on {dev} @ {}", cfg.register_baud);
                let l = match link.as_mut() {
                    Some(l) => {
                        l.set_port(port);
                        l
                    }
                    None => {
                        let echo_svc = Arc::clone(&svc);
                        let warn_svc = Arc::clone(&svc);
                        let limit = chrono::Duration::minutes(cfg.offline_warning_minutes as i64);
                        let warn_on = cfg.offline_warning_minutes > 0;
                        link.insert(
                            QuorionLink::new(port, info.clone(), Box::new(move || quorion::echo_check(&echo_svc)))
                                .with_warning(Box::new(move || {
                                    warn_svc.register_warning(warn_on.then_some(limit))
                                })),
                        )
                    }
                };
                match serve(l, &svc) {
                    Ok(()) => log::warn!("register: link closed; reopening"),
                    Err(e) => log::error!("register: link error: {e}; reopening"),
                }
                // Release the old device now; otherwise the replugged register
                // re-enumerates as the next /dev/ttyACM number.
                l.close_port();
                std::thread::sleep(Duration::from_secs(2));
            }
        }
        Cmd::Sale { number, amount, time } => {
            // Without a working spool an unsent sale would be lost when the command ends.
            let svc = build(&cfg, Spool::open(&cfg.spool_dir)?)?;
            print_outcome(&svc.record(&now_sale(&number, &amount, time.as_deref())?));
            Ok(())
        }
        Cmd::Check { amount } => {
            let svc = build(&cfg, Spool::in_memory())?;
            let n = format!("CHECK{}", chrono::Utc::now().timestamp());
            print_check(&svc.verify(&now_sale(&n, &amount, None)?)?);
            Ok(())
        }
        Cmd::Retry => {
            let svc = build(&cfg, Spool::open(&cfg.spool_dir)?)?;
            let (ok, wait, bad) = svc.retry_pending()?;
            println!("{ok} confirmed, {wait} still waiting, {bad} rejected");
            Ok(())
        }
        Cmd::Requeue { numbers } => {
            let mut s = Spool::open(&cfg.spool_dir)?;
            println!("{} sale(s) put back into the queue", s.requeue_rejected(&numbers)?);
            let left: Vec<_> = s
                .entries()
                .filter(|(_, e)| e.state == State::Rejected)
                .map(|(_, e)| format!("{} ({})", e.data.porad_cis, e.data.celk_trzba))
                .collect();
            if !left.is_empty() {
                println!(
                    "left out: {}. The register blocked these receipts, pay them again there; \
                     to send one anyway, name its number: openeet requeue <number>",
                    left.join(", ")
                );
            }
            Ok(())
        }
        Cmd::Status { last } => {
            let cert = CashierCert::from_p12_file(&cfg.certificate, &cfg.password()?)?;
            println!(
                "certificate: CN {} valid until {}",
                cert.eic().unwrap_or_default(),
                cert.not_after()
            );
            println!("endpoint:    {}", cfg.environment.url());
            let (s, state) = match Spool::open(&cfg.spool_dir) {
                Ok(s) => (s, "writable".to_string()),
                Err(OpenError::Busy) => {
                    (Spool::peek(&cfg.spool_dir), "in use by the running service".to_string())
                }
                Err(OpenError::Unusable(e)) => (
                    Spool::peek(&cfg.spool_dir),
                    format!("NOT USABLE ({e}); sales go on, unsent ones only in memory, register shows a warning"),
                ),
            };
            println!("spool:       {} ({state})", cfg.spool_dir.display());
            if let Some(fs) = in_ram(&cfg.spool_dir) {
                println!(
                    "WARNING:     spool is in RAM ({fs}): unsent sales are lost at a power cut; is /data mounted?"
                );
            }
            if s.corrupt() > 0 {
                println!(
                    "CORRUPT:     {} unreadable sale file(s) in {}: check by hand, then delete",
                    s.corrupt(),
                    cfg.spool_dir.join("corrupt").display()
                );
            }
            println!(
                "unsent:      {} pending, {} rejected (confirmed sales are not stored)",
                s.count(State::Pending),
                s.count(State::Rejected)
            );
            for (_, e) in s.entries().take(last as usize) {
                println!(
                    "{:<9} {}  {:>12}  #{}  tries {}{}  {}",
                    format!("{:?}", e.state),
                    format_datetime(&e.data.dat_trzby),
                    e.data.celk_trzba.to_string(),
                    e.data.porad_cis,
                    e.attempts,
                    if e.receipt == Receipt::Open { "  receipt not issued" } else { "" },
                    e.last_error.clone().unwrap_or_default()
                );
            }
            Ok(())
        }
        Cmd::Sign { amount, verify_mode } => {
            let cert = CashierCert::from_p12_file(&cfg.certificate, &cfg.password()?)?;
            let n = format!("T{}", chrono::Utc::now().timestamp());
            let data = SaleData::new(&cfg.identity(), &now_sale(&n, &amount, None)?)?;
            let req = build_signed_request(&cert, &new_header(true, verify_mode), &data)?;
            println!("{}", req.xml);
            Ok(())
        }
    }
}
