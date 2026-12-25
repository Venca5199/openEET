//! Frames and text encoding on the wire.

const DLE: u8 = 0x10;
const STX: u8 = 0x02;
const ETX: u8 = 0x03;
pub(super) const ACK: u8 = 0x06;
pub(super) const NAK: u8 = 0x15;

pub fn crc16_modbus(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
        }
    }
    crc
}

pub fn build_frame(payload: &[u8]) -> Vec<u8> {
    let crc = crc16_modbus(payload);
    let mut f = Vec::with_capacity(payload.len() + 6);
    f.extend_from_slice(&[DLE, STX]);
    for &b in payload {
        f.push(b);
        if b == DLE {
            f.push(DLE);
        }
    }
    f.extend_from_slice(&[DLE, ETX, (crc >> 8) as u8, crc as u8]);
    f
}

/// Longest frame payload kept; anything longer is garbage.
const MAX_FRAME: usize = 1024;

/// Byte-by-byte frame decoder (DLE STX / DLE ETX framing).
#[derive(Default)]
pub(super) struct Decoder {
    state: u8,
    buf: Vec<u8>,
    crc_hi: u8,
}

impl Decoder {
    /// Feeds one byte; returns a complete frame with a good CRC.
    pub(super) fn push(&mut self, x: u8) -> Option<Vec<u8>> {
        match self.state {
            1 => {
                self.state = 0;
                match x {
                    STX => self.buf.clear(),
                    ETX => self.state = 2,
                    _ => self.buf.push(x),
                }
            }
            2 => {
                self.crc_hi = x;
                self.state = 3;
            }
            3 => {
                self.state = 0;
                let data = std::mem::take(&mut self.buf);
                if (((self.crc_hi as u16) << 8) | x as u16) == crc16_modbus(&data) {
                    return Some(data);
                }
                log::warn!("quorion: bad CRC, frame dropped: {:02x?}", data);
            }
            _ if x == DLE => self.state = 1,
            _ => {
                // Line noise or a wrong baud rate must not grow memory
                // forever (the register itself caps a frame at 255 bytes).
                if self.buf.len() >= MAX_FRAME {
                    self.buf.clear();
                }
                self.buf.push(x)
            }
        }
        None
    }
}

const CP1250: &[(char, u8)] = &[
    ('á', 0xE1), ('č', 0xE8), ('ď', 0xEF), ('é', 0xE9), ('ě', 0xEC), ('í', 0xED), ('ň', 0xF2),
    ('ó', 0xF3), ('ř', 0xF8), ('š', 0x9A), ('ť', 0x9D), ('ú', 0xFA), ('ů', 0xF9), ('ý', 0xFD),
    ('ž', 0x9E), ('Á', 0xC1), ('Č', 0xC8), ('Ď', 0xCF), ('É', 0xC9), ('Ě', 0xCC), ('Í', 0xCD),
    ('Ň', 0xD2), ('Ó', 0xD3), ('Ř', 0xD8), ('Š', 0x8A), ('Ť', 0x8D), ('Ú', 0xDA), ('Ů', 0xD9),
    ('Ý', 0xDD), ('Ž', 0x8E),
];

/// Text to the register's code page (cp1250, Czech letters; others become '?').
pub fn encode_cp1250(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() {
                c as u8
            } else {
                CP1250.iter().find(|(k, _)| *k == c).map(|(_, v)| *v).unwrap_or(b'?')
            }
        })
        .collect()
}

pub fn decode_cp1250(b: &[u8]) -> String {
    b.iter()
        .map(|&x| {
            if x.is_ascii() {
                x as char
            } else {
                CP1250.iter().find(|(_, v)| *v == x).map(|(k, _)| *k).unwrap_or('?')
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_known_value() {
        // CRC-16/MODBUS check value for "123456789".
        assert_eq!(crc16_modbus(b"123456789"), 0x4B37);
    }

    #[test]
    fn frame_roundtrip_with_dle() {
        let p = b"155=1\x10x";
        let f = build_frame(p);
        let mut d = Decoder::default();
        let out: Vec<_> = f.iter().filter_map(|&b| d.push(b)).collect();
        assert_eq!(out, vec![p.to_vec()]);
    }

    #[test]
    fn bad_crc_dropped() {
        let mut f = build_frame(b"001=0");
        let n = f.len();
        f[n - 1] ^= 1;
        let mut d = Decoder::default();
        assert!(f.iter().all(|&b| d.push(b).is_none()));
    }

    #[test]
    fn line_noise_does_not_grow_memory() {
        let mut d = Decoder::default();
        for i in 0..100_000u32 {
            assert!(d.push((i % 200) as u8 + 0x20).is_none());
        }
        assert!(d.buf.len() <= MAX_FRAME);
        // A good frame after the noise still comes through.
        let p = b"999=";
        let out: Vec<_> = build_frame(p).iter().filter_map(|&b| d.push(b)).collect();
        assert_eq!(out, vec![p.to_vec()]);
    }

    #[test]
    fn cp1250_czech() {
        assert_eq!(encode_cp1250("Žluťoučký"), b"\x8Elu\x9Dou\xE8k\xFD");
        assert_eq!(decode_cp1250(b"\x8Elu\x9Dou\xE8k\xFD"), "Žluťoučký");
    }
}
