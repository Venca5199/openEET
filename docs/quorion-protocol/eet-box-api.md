# QMP 2000 CZ ↔ EET box API

How the Quorion QMP 2000 with the Czech EET firmware (H4191024CZ) talks to an external EET box,
as used by openeet. Most of it is confirmed on a real register (2026-12-10).
Labels: **[GUESS]** not yet confirmed on the register.

## 1. Link layer
- Frame: `10 02` + payload (each `10` doubled) + `10 03` + CRC-16/MODBUS (init FFFF, poly A001), high byte first.
  Bad CRC: frame silently dropped.
- Port = parameter 203: `% 10` = port (1..8), 9 = USB; 99 = EET off.
  `/10 % 10` (tens digit) and `>200` change behaviour (see 153/156/157 below).
- **The payload is one text line, without CR/LF.** Max ~127 bytes per request line, 255 per reply line.
- Every frame is acknowledged by a **1-byte frame**: `06` ACK, `15` NAK (sender repeats).
  Code page of texts: cp1250 [GUESS].

## 2. Conversation
1. The register writes the whole request into a temporary file as lines `NNN=value\r\n`.
2. It sends the lines one per frame and waits for `06` after each: 2 s timeout, 3 tries per line.
   `15` = send the line again. A line beginning `999` ends the request.
3. Then the box sends reply lines, one per frame, `NNN=value` (3-digit tag, `=`, value, no CR/LF).
   The register answers each with `06` (or `15` if it can't store it). A line with the same tag as the previous one is
   ACKed but not stored again. **A line starting `999` ends the reply.** Waiting: 5 s per line, up to 8 times
   (≈40 s); the register keeps the keyboard alive meanwhile.
4. Status poll (code 6009): the register sends the single line `000=V1.10` and expects `06` within 500 ms (3 tries).

## 3. Request lines (register → box)
| Tag | Value | Meaning |
|---|---|---|
| 000 | `V1.00` | protocol version |
| 100 | `V1.10` | register EET module version |
| 120 | `YYYY-MM-DDTHH:MM:SS` | sale date/time (openeet uses the RPi clock instead, see below) |
| 121…128 | `<rate>;<base>;<VAT>` | one line per VAT group 1…8 (tag = 120 + group): VAT rate %, base without VAT, VAT amount. **Confirmed on the real register 2026-12-10**: `121=21.00;121.49;25.51`, `122=12.00;109.82;13.18`, sum = 150 |
| 129 | `<amt>` | amount outside VAT (group with the non-VAT flag, or whole total when no VAT) → `zakl_nepodl_dph` [GUESS] |
| 150 | `<amt>` | receipt total → `celk_trzba` |
| 153 | `1` | repeated send of an older receipt → `prvni_zaslani=false` [GUESS] |
| 154 | `Lxxyy` | **register designation** (`L0001`; report 109 prints it as the register number, 2026-12-10). openeet uses `id_pokl` from its config instead. |
| 155 | `<n>` | receipt number, last 6 digits (4 if a flag is set), leading zeros removed → `porad_cis` |
| 156 | `1` | sent when the hundreds/tens digit of param 203 selects it [GUESS: test/`overeni` mode] |
| 157 | `1` | sent when param 203 > 200 [GUESS: simplified regime `rezim=1`] |
| 158 | `<n>` | number passed by caller [unknown] |
| 159 | 10 chars | register serial number [GUESS: matches error 991 "serial mismatch"] |
| 161 | `YYYY-MM-DDTHH:MM:SS` | time of sending [GUESS] |
| 170 | text | BKP of the original receipt, sent together with `153=1` [GUESS] |
| 999 | text + ` receipt` / ` offline` / ` echo` / ` test` | end of request + kind of request |

Echo test (P-mode 6000 + TYPE) sends `000`, `100`, `159`, `161`, `999=echo`.

### Real register log (QMP 2000, H4191024CZ, USB, 2026-12-10)
Echo: `000=V1.00`, `100=V1.10`, `159=01234567` (8-char serial), `161=<time>`, `999=echo`.
Status polls `000=V1.10` arrive alone, several times before a sale.
Sale 270.00 CZK in two VAT rates: `000=V1.00`, `100=V1.10`, `120=2026-12-10T17:28:35`, `121=21.00;121.49;25.51`,
`122=12.00;109.82;13.18`, `150=270.00`, `154=L0001`, `155=136942`, `159=01234567`, `161=2026-12-10T17:28:35`, `999=receipt`.
Storno of it: same lines with negative amounts (`121=21.00;-121.49;-25.51`, `150=-270.00`) and its own receipt number `155=136943`.
On the printed receipt the register's own 154 (`L0001`) and 155 (`136943`) appear at the end of the receipt.
Offline reply exactly as openeet sends it (`001=0`, `002=` empty, `006` filler, `004`, no 031–035): the register
finished the sale with no error and printed only the BKP line, no FIK and no PKP line (2026-12-10). With the
emulator's PKP filler (031–035) it prints "PKP:" and the filler lines below.
So 120 = sale time, 150 = total with VAT, 155 = receipt number are confirmed; the end line has no version prefix.

Report 109 + TYPE (X mode) after two offline receipts answered with `001=0` sent nothing (2026-12-10): with
status 0 the register treats the receipt as done even without FIK, so resending is entirely openeet's job.

Error reply (`001=997` + `010=EMULATOR TEST ERROR`): the register displays the 010 text and code 997 (2026-12-10).
The sale does **not** complete: the register stays in an error state and the payment is refused (CLEAR, then tender
again: the account stays open, and with a working box the same receipt then completes, 2026-12-10). So any non-zero status blocks the cashier. openeet currently answers 997 when EET rejects a sale or the
data is invalid, putting `EET chyba <code>: <text>` (or `Chybna data: …`) into 010–018. 
A rejection by EET blocks the sale so the cashier sees it at once; a network outage
or a temporary EET error (-1, 8) answers `001=0` with empty FIK and openeet resends later. When the cashier tenders
the rejected receipt again, openeet sends it again (it does not repeat the stored rejection).

### Offline warning (openeet)
When an unsent sale is older than `offline_warning_minutes` (default 60), every successful reply (status 0)
also carries `101=1` and `110…=EET OFFLINE: <n> neodeslanych, nejstarsi <age>. Zkontrolujte internet.`
The cashier sees it on the display, the sale is not blocked, and it stops once the sales are sent.

### Sale time
openeet sends the **RPi's clock** as `dat_trzby`, not tag 120 (the register clock was ~4.5 min off). The time taken
when a receipt first arrives is reused if the register sends the same receipt number and amount again (retry after
CLEAR), and it is stored with the sale in the spool, so resends carry the same time. While the RPi clock is not
NTP-synchronised yet (`/run/systemd/timesync/synchronized` missing, e.g. boot without internet; the RPi has no
battery clock) the register's 120 time is used and a warning is logged.

### Receipt labels (2026-12-10)
The labels "Provozovna:", "DIC POV:", "Pokladna:" are texts programmed in the register.
The register reads only reply tags 002, 004, 005, 006, 007, 101, 010–018, 110–118, 031–035. "Pokladna:" is filled
from the register's own data: sending 003/008 printed nothing there [TESTED].

### No box at all (2026-12-10)
When nothing answers on the port (RPi off, openeet not running), the register reports a log error and blocks the
sale; it does not store the sale for later. So the register never holds unsent sales: status 0 = handled by the box,
no answer = sale blocked. All resending is openeet's job.

### Register resending a receipt (153=1 / `999=… offline`)
openeet resends unconfirmed sales by itself. If the register also resends one, openeet matches it by
receipt number + time + amount. If the sale is still in the spool, openeet sends that entry (no new sale). If it is
among the last 1000 confirmed sales, openeet returns the same POK without sending. Only after an RPi restart can an already confirmed
sale go out twice; EET 2.0 treats matching data as the same sale (interface spec § 4).

## 4. Reply lines (box → register)
The register looks reply lines up by tag, value read up to CR or the max length.
| Tag | Max len | Use |
|---|---|---|
| 000 | 48 | box software release, printed after "Release:" on the echo slip |
| 001 | 5 | **status.** Optional prefix `S`/`s`/`W`, optional `-`, then digits. `0` = OK. Missing = 999. |
| 010…018 | 39 each | error text lines, printed when status ≠ 0 |
| 101 | 5 | **non-blocking warning code** (read only when 001 is 0 or 998). Non-zero: the register shows the text of tags **110–118** on the display, the sale completes normally and the receipt gets a marker next to the DIČ (`101=5` → "(W005)"-like). Tested 2026-12-10. |
| 002 | 39 | **FIK** `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx-xx`. Parsed as hex (dashes skipped) into 16+1 bytes and printed as "FIK:". Empty = offline. |
| 006 | 44 | **BKP** `xxxxxxxx-xxxxxxxx-xxxxxxxx-xxxxxxxx-xxxxxxxx` (40 hex), stored and printed as "BKP:" |
| 031…035 | 80 each | **PKP** (base64, 344 chars = 4×80 + 24), read only when 002 is empty (offline receipt) and printed as "PKP:" |
| 004 | 24 | **printed after "Provozovna:"** (seen on the real register 2026-12-10). openeet sends `id_jednotky`. |
| 005 | 12 | **printed as the taxpayer's DIČ** (seen 2026-12-10). openeet sends `eic_popl`. |
| 007 | 12 | **printed on the receipt as "DIC POV:"** = DIČ of the delegating taxpayer (EET `dic_poverujiciho` / `eic_poverujiciho`). Can be omitted, the sale still completes (2026-12-10). openeet sends it only when `eic_poverujiciho` is set in the config. |

### Status values
- `0` → success, receipt gets FIK (or BKP+PKP when 002 empty).
- `998` → handled like accepted (reads 005, 101, …) [GUESS: "saved, will be sent later"].
- `989`, `999` → still printable as offline if 006 has 44 chars and 005 has > 7 chars; otherwise error.
- `990`, `-1` (S-1), `8` → error handled separately.
- Any other non-zero → register shows message 86 with the 3-digit code (the 991…999 codes from the old manual: 991 serial
  mismatch, 992 XML libraries, 995 no certificate, 996 no settings, 997 server error, 998 signature check, 999 no server).

## 5. Echo slip
Prints "Version: V1.10", "Release: <000>", two lines with values of 005 and 007, then "Echo OK" if 001 = 0, else
"Echo Error" and the code.

## 6. Test tool
[tools/qmp_eet_box_emulator.py](../../tools/qmp_eet_box_emulator.py) speaks this protocol: logs every request line,
ACKs it, and after `999` answers with status 0 + dummy FIK/BKP (or `--offline` → BKP+PKP, `--error N`).
Use it to confirm the [GUESS] rows: make an echo, then a sale with known amounts in 2 VAT groups, and compare the log.

## 7. How openeet uses this
From each sale openeet takes the total (150) and the receipt number (155). The sale time comes from the RPi clock
(see "Sale time" above). For a confirmed sale openeet answers with status 0 and puts the EET 2.0 confirmation code (POK, 39 chars) into 002,
which the register prints as FIK. When EET did not answer, the status is also 0 and 002 is empty. EET 2.0 has no BKP, so 006 carries
only zeros.
