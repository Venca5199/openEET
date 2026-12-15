#!/usr/bin/env python3
"""Pretends to be the Quorion QMP 2000 (CZ EET firmware) talking to its EET box.

Use it to test openeet (register_link = "quorion") without the real register:

  * on one machine, with a pseudo-terminal:
        python3 tools/qmp_register_sim.py --pty
    prints e.g. /dev/pts/5; set register_device = "/dev/pts/5" and start `openeet run`.
  * between two machines / adapters (needs pyserial):
        python3 tools/qmp_register_sim.py /dev/ttyUSB0

It sends a status poll, an echo test (like P-mode 6000 + TYPE) and one sale with
two VAT rates, the way the register does (see docs/quorion-protocol/eet-box-api.md),
ACKs every reply line and prints what the "register" would print.
"""
import argparse, os, sys, time, tty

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


class FdPort:
    def __init__(self, fd):
        self.fd = fd
        os.set_blocking(fd, False)

    def read(self, n):
        try:
            return os.read(self.fd, n)
        except BlockingIOError:
            time.sleep(0.01)
            return b""

    def write(self, b):
        os.write(self.fd, b)


class Link:
    def __init__(self, port):
        self.port, self.state, self.buf, self.hi = port, 0, bytearray(), 0

    def read_frame(self, timeout):
        end = time.time() + timeout
        while time.time() < end:
            b = self.port.read(1)
            if not b:
                continue
            x = b[0]
            if self.state == 1:
                self.state = 0
                if x == STX: self.buf.clear()
                elif x == ETX: self.state = 2
                else: self.buf.append(x)
            elif self.state == 2:
                self.hi, self.state = x, 3
            elif self.state == 3:
                self.state = 0
                data = bytes(self.buf); self.buf.clear()
                if ((self.hi << 8) | x) == crc16_modbus(data):
                    return data
                print("  ! bad CRC")
            elif x == DLE:
                self.state = 1
            else:
                self.buf.append(x)
        return None

    def send_line(self, line):
        for _ in range(3):
            self.port.write(build_frame(line.encode("cp1250")))
            a = self.read_frame(2)
            if a == bytes([ACK]):
                print(f"REG -> {line}")
                return True
        print(f"REG -> {line}   (no ACK from box!)")
        return False

    def request(self, lines, wait=40):
        for l in lines:
            if not self.send_line(l):
                return None
        reply = {}
        while True:
            f = self.read_frame(wait)
            if f is None:
                print("  ! box did not answer")
                return None
            if len(f) <= 1:
                continue
            self.port.write(build_frame(bytes([ACK])))
            text = f.decode("cp1250", "replace")
            print(f"BOX -> {text}")
            if text.startswith("999"):
                return reply
            tag, _, value = text.partition("=")
            reply[tag] = value


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("device", nargs="?")
    ap.add_argument("--pty", action="store_true", help="create a pseudo-terminal for openeet")
    ap.add_argument("--baud", type=int, default=38400)
    ap.add_argument("--receipt", default=str(int(time.time()) % 100000))
    a = ap.parse_args()
    if a.pty:
        master, slave = os.openpty()
        tty.setraw(slave)
        print(f"register_device = \"{os.ttyname(slave)}\"   (start openeet now, Ctrl+C to stop)")
        port = FdPort(master)
        input("press Enter when openeet is running...")
    elif a.device:
        import serial  # pip install pyserial
        port = serial.Serial(a.device, a.baud, timeout=0.05)
    else:
        ap.error("give a device or --pty")
    link = Link(port)
    now = time.strftime("%Y-%m-%dT%H:%M:%S")

    print("\n== status poll (6009)")
    ok = link.send_line("000=V1.10")
    print("status poll:", "OK" if ok else "FAILED")

    print("\n== echo test (6000 + TYPE)")
    r = link.request(["000=V1.00", "100=V1.10", "159=0123456789", f"161={now}", "999=V1.10 echo"])
    if r is not None:
        print("slip: Release:", r.get("000"), "|", r.get("005"), r.get("007"),
              "|", "Echo OK" if r.get("001") == "0" else f"Echo Error {r.get('001')}",
              " ".join(r.get(f"{i:03d}", "") for i in range(10, 19)).strip())

    print("\n== sale 121.00 + 15.00 CZK (21 % and 12 %), receipt", a.receipt)
    r = link.request(["000=V1.00", "100=V1.10", f"120={now}", "121=100.00;21.00;21.00", "122=13.39;1.61;12.00",
                      "150=136.00", "154=L0101", f"155={a.receipt}", "159=0123456789", f"161={now}",
                      "999=V1.10 receipt"])
    if r is not None:
        if r.get("001") == "0" and r.get("002"):
            print("receipt: FIK:", r["002"], "| BKP:", r.get("006"))
        elif r.get("001") == "0":
            print("receipt: offline (no FIK) | BKP:", r.get("006"))
        else:
            print("register shows error", r.get("001"),
                  " ".join(r.get(f"{i:03d}", "") for i in range(10, 19)).strip())


if __name__ == "__main__":
    sys.exit(main())
