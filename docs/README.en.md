# openeet

Bridge between a cash register and the Czech **EET 2.0** sales recording system
(zákon č. 180/2026 Sb., interface version 4.1), written in Rust.

The register reports each sale, openeet signs it with the taxpayer's cashier
certificate, sends it to the Financial Administration, and reports the result
(confirmation code POK, "queued" or an error) back to the register.

openeet is meant to run on a Raspberry Pi with a read-only SD card, so it stores
little. It writes each sale as one small file in `spool_dir` before sending it and
deletes the file when the POK arrives. A sale interrupted by a power cut is
therefore still on disk. openeet resends unconfirmed sales automatically (the law
allows up to 48 hours). If `spool_dir` is not writable, the sale still goes
through. openeet then keeps unsent sales only in memory and the register shows a
warning at each payment. See
[docs/rpi-setup.md](rpi-setup.md).

Czech README and user manual: [../README.md](../README.md),
[uzivatelska-prirucka.md](uzivatelska-prirucka.md).

Status (23 Dec 2026): the EET 2.0 side is done and tested against the official
Playground. The Quorion QMP 2000 driver is done. The register side was tested on the
real register against the box emulator (echo, sale, storno, offline, error 997,
warning). openeet itself has also run a full day with the register against the Playground
([hw-test.md](hw-test.md)). Ready-to-copy Raspberry Pi packages are built
by GitHub Actions ("Raspberry Pi build"; a `v*` tag publishes them under Releases).

## What EET 2.0 needs

The summary of the official specification is in
[docs/eet2-spec/EET2_API_requirements.md](eet2-spec/EET2_API_requirements.md),
with the official XSD, WSDL and sample request next to it. In short:

- No certification of the software or hardware exists. The taxpayer registers
  the evidence unit and generates a cashier certificate (.p12) in DIS+ on MOJE daně.
- One signed SOAP message per sale; only `porad_cis` (receipt number),
  `dat_trzby` (time of payment) and `celk_trzba` (total in CZK, negative for a
  storno) come from the register. The rest comes from the config.
- The answer is a POK or an error. Without an answer within the time limit
  (at least 2 s) the sale is resent with a new UUID and `prvni_zaslani=false`.

## Build and try it

```sh
cargo build --release
cp openeet.example.toml openeet.toml        # uses the public Playground test certificate
./target/release/openeet check              # verification mode: checks setup and certificate
./target/release/openeet sale 1 123.40      # records a test sale on the Playground
./target/release/openeet status
```

OpenSSL 3 needs its legacy provider for the CA EET `.p12` files (RC2
encryption). It ships with the normal `openssl` package on Debian / Raspberry Pi OS.

Commands: `run`, `sale`, `check`, `retry`, `requeue`, `status`, `sign`
(see `openeet --help`).

## Register side

Everything register-specific is behind the `RegisterLink` trait in
[src/register.rs](../src/register.rs): `next()` delivers a sale or an echo test,
`report()` sends the outcome back.

With `register_link = "line"`, `openeet run` speaks a line protocol on
stdin/stdout, for tests and other registers:

```
register → SALE|<receipt no>|<YYYY-MM-DD HH:MM:SS>|<amount>[|<register id>[|<prepaid top-up>[|<prepaid draw>]]]
bridge   → OK|<receipt no>|<POK>[|TEST]
           QUEUED|<receipt no>|<reason>
           ERR|<receipt no>|<code>|<text>
           INVALID|<receipt no>|<text>
```

### Quorion QMP 2000

`register_link = "quorion"` makes openeet take the place of the old Quorion EET box:
[src/quorion/](../src/quorion/) speaks the box protocol on `register_device`
(USB: register parameter 203 = 19, `/dev/ttyACM0`; RS232: 203 = port number).
The total (150) and receipt number (155) go to EET. The sale time comes from the
Raspberry Pi clock, or from the register (120) until that clock is synchronised.
The POK goes back in the FIK field (002), which has the same 39-character format. The echo test on the
register (6000 + TYPE) sends a verification message to EET, so "Echo OK" means that
the register link, the certificate and the EET connection work.
[tools/qmp_register_sim.py](../tools/qmp_register_sim.py) simulates the register for
tests without hardware (`--pty`).

The register's own box link (used by the old EET box and the German TSE-Box) uses
DLE/STX framing, CRC-16/MODBUS and ACK/NAK replies.
[tools/qmp_box_emulator.py](../tools/qmp_box_emulator.py) is a logging box emulator for
testing on the real register (echo test 6000 + TYPE, then one sale).
The Czech EET message API (tags `NNN=value`, FIK/BKP/PKP reply) is in
[docs/quorion-protocol/eet-box-api.md](quorion-protocol/eet-box-api.md), with the
matching emulator [tools/qmp_eet_box_emulator.py](../tools/qmp_eet_box_emulator.py).

## Production checklist

1. In DIS+ (MOJE daně): activate EET, create the evidence unit, generate the cashier certificate.
2. Set `eic_popl`, `id_jednotky`, `id_pokl`, `certificate` and `environment = "production"`.
3. Put the certificate password in `OPENEET_CERT_PASSWORD`, not in the file.
4. Give the Raspberry Pi internet access so its clock is correct (openeet sends it as the sale time). Put `spool_dir` on a writable data partition (rpi-setup.md).
5. Renew the certificate before it expires (valid 366 days; `status` shows the date).

## Ready to ship when

- [x] EET 2.0 client (signing, sending, resend within 48 h), tested on the Playground
- [x] Quorion QMP 2000 driver, tested against the register simulator
- [x] Raspberry Pi packages (aarch64, armhf) built by CI, install script with read-only system
- [x] Echo, sale, void and a full day of sales from the real register, against the Playground
- [ ] Power-cut test on the Raspberry Pi ([docs/hw-test.md](hw-test.md), section 6)
- [ ] Production certificate from DIS+ and first live sale checked in DIS+ (section 7)

## Tests

Every answer the EET 2.0 interface can give (all error and warning codes, SOAP faults, no answer,
broken answers) and what the register then gets is listed, with the test that covers it, in
[eet-odpovedi.md](eet-odpovedi.md) (`tests/register_flow.rs`).

`cargo test` runs unit tests, a signature check with the official Playground
test certificate, service tests with a scripted server, the real HTTP connection
against a mock server (`tests/http.rs`), config and certificate loading, and the
program's commands including `openeet run` with the register on a pseudo-terminal
(`tests/cli.rs`). CI shows line coverage (`cargo llvm-cov`) in each run's summary (Dec 2026: 90 %).
`tools/check_c14n.py` cross-checks the canonical form and XSD validity with
lxml (CI runs it). A live Playground send on 5 Dec 2026 returned a valid test POK.

## Licence

MIT, see [LICENSE](../LICENSE). The files in [eet2-spec/](eet2-spec/) come from the Czech
Financial Administration's official documentation and are not covered by the MIT licence.
openeet is not affiliated with the Financial Administration or with Quorion. It comes
without warranty; the taxpayer is responsible for correct sales records.
See [CONTRIBUTING.md](../CONTRIBUTING.md) and [SECURITY.md](../SECURITY.md).
