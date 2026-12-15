#!/usr/bin/env python3
"""Minimal Quorion "box" emulator for testing the QMP 2000 box link (EET/TSE box).

Generic frame logger. For the Czech EET register use qmp_eet_box_emulator.py,
which speaks the full protocol (docs/quorion-protocol/eet-box-api.md).

Frame (both directions):  DLE STX <payload, every 0x10 doubled> DLE ETX <CRC hi> <CRC lo>
  DLE=0x10 STX=0x02 ETX=0x03
  CRC = CRC-16/MODBUS (poly 0xA001 reflected, init 0xFFFF, no final xor) over the
        unescaped payload, sent high byte first.
Register request payload: ASCII, first byte = sequence char ('1'..'9', or 'x' for echo),
  e.g. b"x;echo" for the echo test (code 6000 + TYPE on a CZ register).
Box reply payload: <same seq char> <status> <err hi> <err lo> [data...]
  status 0x06 = ACK (done), 0x15 = NAK (register resends), 0x16 = busy (register keeps waiting)
  err = 16-bit error code, 0 = OK (non-zero is returned to the register as an error).

This script only logs every frame and answers ACK with error 0. Use it first with the echo test.
Usage: python3 qmp_box_emulator.py /dev/ttyACM0 [baud]     (RS232 link must be 38400 Bd)
"""
import sys, time
import serial  # pip install pyserial

DLE, STX, ETX = 0x10, 0x02, 0x03

def crc16_modbus(data: bytes) -> int:
    crc = 0xFFFF
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ 0xA001 if crc & 1 else crc >> 1
    return crc

def build_frame(payload: bytes) -> bytes:
    body = payload.replace(bytes([DLE]), bytes([DLE, DLE]))
    c = crc16_modbus(payload)
    return bytes([DLE, STX]) + body + bytes([DLE, ETX, c >> 8, c & 0xFF])

def frames(port):
    state, buf, crc_hi = 0, bytearray(), 0
    while True:
        b = port.read(1)
        if not b:
            continue
        x = b[0]
        if state == 1:            # after DLE
            if x == STX:
                buf.clear(); state = 0
            elif x == ETX:
                state = 2
            else:                 # DLE DLE -> data 0x10
                buf.append(x); state = 0
        elif state == 2:
            crc_hi = x; state = 3
        elif state == 3:
            crc = (crc_hi << 8) | x
            ok = crc == crc16_modbus(bytes(buf))
            yield bytes(buf), ok
            buf.clear(); state = 0
        elif x == DLE:
            state = 1
        else:
            buf.append(x)

def main():
    dev = sys.argv[1]
    baud = int(sys.argv[2]) if len(sys.argv) > 2 else 38400
    with serial.Serial(dev, baud, timeout=0.1) as port, open("qmp_box_log.txt", "a") as log:
        print(f"listening on {dev} @ {baud}")
        for payload, ok in frames(port):
            line = f"{time.strftime('%H:%M:%S')} crc_ok={ok} len={len(payload)} hex={payload.hex(' ')} ascii={payload!r}"
            print(line); log.write(line + "\n"); log.flush()
            if ok and payload:
                reply = bytes([payload[0], 0x06, 0x00, 0x00])
                port.write(build_frame(reply))
                print("   -> ACK", build_frame(reply).hex(' '))

if __name__ == "__main__":
    main()
