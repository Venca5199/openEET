//! Quorion QMP 2000 (Czech EET firmware H4191024CZ) as the register link.
//!
//! The register talks to "the EET box" over USB (param 203 = 19, appears on the
//! Raspberry Pi as `/dev/ttyACM0`) or RS232 (param 203 = 1..8). openeet takes
//! the box's place. Protocol (see docs/quorion-protocol/eet-box-api.md):
//!
//! - Frame: `10 02` + payload (each `10` doubled) + `10 03` + CRC-16/MODBUS, high byte first.
//! - Payload = one text line `NNN=value`. Every frame is acknowledged with a
//!   one-byte frame `06` (ACK) or `15` (NAK, sender repeats).
//! - The register sends its request line by line and ends it with `999=... <kind>`
//!   (kind `receipt`, `offline`, `echo`, `test`). The box then answers line by
//!   line the same way and ends with `999=`.
//! - Status poll (P-mode 6009): the single line `000=V1.10`, ACK only.
//!
//! What the register gets back (reply tags the register reads):
//! - `001` status (`0` = OK), `002` FIK = 39 chars hex with dashes. The EET 2.0
//!   POK has exactly this shape (UUID + `-` + 2 hex), so it goes into `002` and
//!   the register prints it where it used to print the FIK.
//! - `006` BKP (44 chars), `010..018` error text lines, `000` box release,
//!   `005` / `007` shown on the echo slip.

mod frame;
mod link;
mod messages;

pub use frame::{build_frame, crc16_modbus};
pub use link::{QuorionLink, open_register};
pub use messages::*;
