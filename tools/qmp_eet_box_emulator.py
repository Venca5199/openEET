#!/usr/bin/env python3
"""Quorion EET box emulator for the QMP 2000 CZ firmware (H4191024CZ).

Protocol: see docs/quorion-protocol/eet-box-api.md.
  * link: DLE STX <payload, 0x10 doubled> DLE ETX <CRC hi> <CRC lo>, CRC-16/MODBUS
  * the register sends one text line per frame ("NNN=value", no CR/LF),
    the box answers every frame with a 1-byte frame 0x06 (ACK) or 0x15 (NAK, resend)
  * the request ends with a line starting "999="
  * then the box sends its reply lines the same way, one per frame; the register
    ACKs each with a 1-byte frame 0x06; the reply also ends with a "999=" line.

Default reply = success with a dummy FIK/BKP so you can watch what the register prints.
Use --offline to answer like an unreachable EET server (no FIK, BKP+PKP only),
--error N to answer with status N (e.g. 999).

Usage: python3 qmp_eet_box_emulator.py /dev/ttyACM0 [--baud 38400] [--offline | --error 999]
"""
import argparse, time
import serial  # pip install pyserial

DLE, STX, ETX, ACK, NAK = 0x10, 0x02, 0x03, 0x06, 0x15

def crc16_modbus(data: bytes) -> int:
    crc = 0xFFFF
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ 0xA001 if crc & 1 else crc >> 1
    return crc

def build_frame(payload: bytes) -> bytes:
    c = crc16_modbus(payload)
    return bytes([DLE, STX]) + payload.replace(b"\x10", b"\x10\x10") + bytes([DLE, ETX, c >> 8, c & 0xFF])

class Link:
    def __init__(self, port, log):
        self.port, self.log = port, log
        self.state, self.buf, self.crc_hi = 0, bytearray(), 0

    def read_frame(self, timeout):
        end = time.time() + timeout
        while time.time() < end:
            b = self.port.read(1)
            if not b:
                continue
            x = b[0]
            if self.state == 1:
                if x == STX: self.buf.clear(); self.state = 0
                elif x == ETX: self.state = 2
                else: self.buf.append(x); self.state = 0
            elif self.state == 2:
                self.crc_hi = x; self.state = 3
            elif self.state == 3:
                self.state = 0
                data = bytes(self.buf); self.buf.clear()
                if ((self.crc_hi << 8) | x) == crc16_modbus(data):
                    return data
                self.note(f"bad CRC, dropped {data!r}")
            elif x == DLE:
                self.state = 1
            else:
                self.buf.append(x)
        return None

    def send(self, payload: bytes):
        self.port.write(build_frame(payload))

    def note(self, s):
        line = f"{time.strftime('%Y-%m-%d %H:%M:%S')} {s}"
        print(line); self.log.write(line + "\n"); self.log.flush()

DUMMY_FIK = "b3a09b52-7c87-4014-8496-4c7a53cf9e64-ff"          # 39 chars, tag 002
DUMMY_BKP = "01234567-89abcdef-01234567-89abcdef-01234567"     # 44 chars, tag 006
DUMMY_PKP = "A" * 344                                          # tags 031..035 (80+80+80+80+24)

def build_reply(req, args):
    is_echo = any(l.startswith("999=") and "echo" in l for l in req)
    status = args.error if args.error is not None else 0
    r = ["000=EMULATOR 1.0", f"001={status}", "005=CZ00000019", "007=11", "101=0"]
    if not is_echo and status == 0:
        r.append("004=" + time.strftime("%Y-%m-%dT%H:%M:%S") + "+01")  # 24-char field, meaning unknown
        r.append("006=" + DUMMY_BKP)
        if args.offline:
            r += [f"{31+i:03d}=" + DUMMY_PKP[i*80:(i+1)*80] for i in range(5)]
        else:
            r.append("002=" + DUMMY_FIK)
    elif status:
        r += ["010=EMULATOR TEST ERROR", "006=" + DUMMY_BKP]
    r.append("999=")
    return r

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("device"); ap.add_argument("--baud", type=int, default=38400)
    ap.add_argument("--offline", action="store_true"); ap.add_argument("--error", type=int)
    args = ap.parse_args()
    with serial.Serial(args.device, args.baud, timeout=0.05) as port, open("qmp_eet_log.txt", "a") as log:
        link = Link(port, log)
        link.note(f"listening on {args.device} @ {args.baud}")
        req = []
        while True:
            f = link.read_frame(3600)
            if f is None:
                continue
            text = f.decode("cp1250", "replace")
            link.note(f"REG -> {text!r}")
            link.send(bytes([ACK]))
            req.append(text)
            if text.startswith("000=V1.10") and len(req) == 1 and len(text) == 9:
                req = []           # status poll (code 6009): single line, ACK only
                continue
            if text.startswith("999"):
                for line in build_reply(req, args):
                    for attempt in range(3):
                        link.send(line.encode("cp1250"))
                        link.note(f"BOX -> {line!r}")
                        a = link.read_frame(5)
                        if a == bytes([ACK]):
                            break
                        link.note(f"   register answered {a!r}, resending")
                req = []

if __name__ == "__main__":
    main()
