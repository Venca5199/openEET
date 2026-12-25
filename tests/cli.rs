//! The `openeet` program itself (src/main.rs): the commands the user runs on
//! the RPi, with no EET server reachable (nothing listens on the endpoint).

use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};

fn config(dir: &Path, environment: &str) -> std::path::PathBuf {
    let cert = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/playground-CZ00000019.p12");
    let path = dir.join("openeet.toml");
    std::fs::write(
        &path,
        format!(
            r#"eic_popl = "CZ00000019"
id_jednotky = 11
id_pokl = "L0001"
certificate = "{}"
certificate_password = "aaaa1111"
{environment}
spool_dir = "spool"
"#,
            cert.display()
        ),
    )
    .unwrap();
    path
}

/// An https endpoint on a local port nobody listens on: every send fails at once.
fn dead_endpoint() -> String {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    format!(r#"environment = "https://127.0.0.1:{port}/eet/services/EETServiceSOAP/v4""#)
}

fn openeet(cfg: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_openeet"))
        .arg("-c")
        .arg(cfg)
        .args(args)
        .env_remove("OPENEET_CERT_PASSWORD")
        .env("RUST_LOG", "warn")
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn spool_files(dir: &Path) -> usize {
    std::fs::read_dir(dir.join("spool"))
        .map(|d| d.filter_map(|e| e.ok()).filter(|e| e.path().extension().is_some_and(|x| x == "json")).count())
        .unwrap_or(0)
}

/// Without an `environment` line openeet refuses to start (exit code 1).
#[test]
fn refuses_to_start_without_environment() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path(), "");
    let o = openeet(&cfg, &["status"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("environment"), "{}", stderr(&o));
}

/// `sale` with the server unreachable: QUEUED, kept on disk, shown by
/// `status`, still waiting after `retry`.
#[test]
fn offline_sale_is_kept_and_shown() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path(), &dead_endpoint());

    let o = openeet(&cfg, &["sale", "137062", "137.00", "--time", "2026-12-15 10:00:00"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).starts_with("QUEUED"), "{}", stdout(&o));
    assert_eq!(spool_files(dir.path()), 1);

    let o = openeet(&cfg, &["status"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let s = stdout(&o);
    assert!(s.contains("certificate: CN CZ00000019"), "{s}");
    assert!(s.contains("1 pending, 0 rejected"), "{s}");
    assert!(s.contains("#137062"), "{s}");
    assert!(s.contains("137.00"), "{s}");

    let o = openeet(&cfg, &["retry"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(stdout(&o).trim(), "0 confirmed, 1 still waiting, 0 rejected");
    assert_eq!(spool_files(dir.path()), 1);

    let o = openeet(&cfg, &["requeue"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).starts_with("0 sale(s)"), "{}", stdout(&o));
}

/// While the service holds the spool, commands that would change it refuse,
/// and nothing is sent: a sale that cannot be stored could be lost.
#[test]
fn commands_refuse_beside_the_running_service() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path(), &dead_endpoint());
    let service = openeet::spool::Spool::open(&dir.path().join("spool")).unwrap();
    for args in [&["sale", "900", "50"][..], &["retry"], &["requeue"]] {
        let o = openeet(&cfg, args);
        assert_eq!(o.status.code(), Some(1), "{args:?}: {}", stdout(&o));
        assert!(stderr(&o).contains("stop openeet"), "{args:?}: {}", stderr(&o));
    }
    let o = openeet(&cfg, &["status"]);
    assert!(stdout(&o).contains("in use by the running service"), "{}", stdout(&o));
    drop(service);
    assert!(openeet(&cfg, &["sale", "900", "50"]).status.success());
}

/// `check` uses verification mode and never queues anything.
#[test]
fn check_without_server_queues_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path(), &dead_endpoint());
    let o = openeet(&cfg, &["check"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).starts_with("NO ANSWER"), "{}", stdout(&o));
    assert_eq!(spool_files(dir.path()), 0);
}

/// Bad input on the command line is an error, nothing is sent or stored.
#[test]
fn bad_sale_input_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path(), &dead_endpoint());
    for args in [
        &["sale", "1", "12.345"][..],
        &["sale", "1", "abc"],
        &["sale", "1", "10.00", "--time", "15.12.2026 10:00"],
    ] {
        let o = openeet(&cfg, args);
        assert_eq!(o.status.code(), Some(1), "{args:?}: {}", stdout(&o));
    }
    let o = openeet(&cfg, &["sale", "č-1", "10.00"]);
    assert!(stdout(&o).starts_with("INVALID"), "{}", stdout(&o));
    assert_eq!(spool_files(dir.path()), 0);
}

/// `sign` prints a complete signed message (used by CI for the XSD check).
#[test]
fn sign_prints_a_signed_message() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path(), r#"environment = "playground""#);
    let o = openeet(&cfg, &["sign", "81.60"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let x = stdout(&o);
    assert!(x.contains("<ds:SignatureValue>"));
    assert!(x.contains("celk_trzba=\"81.60\""));
    assert!(x.contains("id_pokl=\"L0001\""));
    assert!(!x.contains("overeni=\"true\""));
    let o = openeet(&cfg, &["sign", "1.00", "--verify-mode"]);
    assert!(stdout(&o).contains("overeni=\"true\""));
}

/// `openeet run` exactly as on the RPi (register_link = "quorion"), with the
/// register on a real tty (a pseudo-terminal standing in for /dev/ttyACM0)
/// and EET unreachable: echo test reports 999, a sale is answered as offline
/// (001=0, empty 002) and kept on disk for the resend.
#[cfg(target_os = "linux")]
#[test]
fn run_serves_the_register_on_a_tty() {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;
    use std::sync::mpsc;
    use std::time::Duration;

    use openeet::quorion::{build_frame, crc16_modbus};

    let (mut master, mut slave) = (0, 0);
    let mut name = [0 as libc::c_char; 128];
    let rc = unsafe { libc::openpty(&mut master, &mut slave, name.as_mut_ptr(), std::ptr::null(), std::ptr::null()) };
    assert_eq!(rc, 0);
    let tty = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_str().unwrap().to_string();
    let mut reg = unsafe { File::from_raw_fd(master) };
    let _slave = unsafe { File::from_raw_fd(slave) };

    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path(), &format!("{}\nregister_link = \"quorion\"\nregister_device = \"{tty}\"", dead_endpoint()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_openeet"))
        .arg("-c")
        .arg(&cfg)
        .arg("run")
        .env_remove("OPENEET_CERT_PASSWORD")
        .env("RUST_LOG", "info")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    // Frames from openeet, decoded on a reader thread so the test cannot hang.
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let mut reader = reg.try_clone().unwrap();
    std::thread::spawn(move || {
        let (mut buf, mut esc, mut inside, mut tail) = (Vec::new(), false, false, None::<Vec<u8>>);
        let mut b = [0u8; 1];
        while let Ok(1) = reader.read(&mut b) {
            let c = b[0];
            if let Some(t) = tail.as_mut() {
                t.push(c);
                if t.len() == 2 {
                    let crc = crc16_modbus(&buf);
                    if t[..] == [(crc >> 8) as u8, crc as u8] && tx.send(buf.clone()).is_err() {
                        return;
                    }
                    tail = None;
                    inside = false;
                    buf.clear();
                }
                continue;
            }
            match (esc, c) {
                (false, 0x10) => esc = true,
                (true, 0x02) => {
                    esc = false;
                    inside = true;
                    buf.clear();
                }
                (true, 0x03) => {
                    esc = false;
                    tail = Some(Vec::new());
                }
                (true, 0x10) => {
                    esc = false;
                    if inside {
                        buf.push(0x10);
                    }
                }
                (true, _) => esc = false,
                (false, c) => {
                    if inside {
                        buf.push(c);
                    }
                }
            }
        }
    });
    let next = || rx.recv_timeout(Duration::from_secs(15)).expect("openeet did not answer");
    let request = |reg: &mut File, lines: &[&str]| -> Vec<String> {
        for l in lines {
            reg.write_all(&build_frame(l.as_bytes())).unwrap();
            assert_eq!(next(), vec![0x06], "no ACK for {l}");
        }
        let mut reply = Vec::new();
        loop {
            let f = next();
            reg.write_all(&build_frame(&[0x06])).unwrap();
            let l = String::from_utf8_lossy(&f).into_owned();
            let end = l == "999=";
            reply.push(l);
            if end {
                return reply;
            }
        }
    };

    std::thread::sleep(Duration::from_millis(500)); // openeet opens the tty
    let echo = request(&mut reg, &["000=V1.00", "100=V1.10", "159=01234567", "999=echo"]);
    let sale = request(
        &mut reg,
        &["000=V1.00", "120=2026-12-15T10:00:00", "121=21.00;100.00;21.00", "150=121.00", "154=L0001", "155=137100", "999=receipt"],
    );
    let _ = child.kill();
    let out = child.wait_with_output().unwrap();
    let log = String::from_utf8_lossy(&out.stderr);

    assert!(echo.contains(&"001=999".to_string()), "{echo:?}\n{log}");
    assert!(echo.iter().any(|l| l.starts_with("010=EET server nedostupny")), "{echo:?}");
    assert!(sale.contains(&"001=0".to_string()), "{sale:?}\n{log}");
    assert!(sale.contains(&"002=".to_string()), "{sale:?}");
    assert!(sale.contains(&"004=11".to_string()), "{sale:?}");
    assert!(sale.contains(&"005=CZ00000019".to_string()), "{sale:?}");
    assert_eq!(spool_files(dir.path()), 1, "offline sale must wait on disk\n{log}");
}
