#!/bin/bash
# Tests "openeet-rpi wifi" on a copy of the script whose system paths point to a
# temporary folder, with stand-ins for nmcli, ip and systemctl. Needs no root.
set -euo pipefail

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
SCRIPT=$(dirname "$0")/../tools/rpi/openeet-rpi.sh
mkdir -p "$T/bin" "$T/net/eth0/device" "$T/net/wlan0/device" "$T/net/wlan0/wireless" "$T/net/tun0"
sed -e "s#/etc/systemd/system#$T/units#g" -e "s#/sys/class/net#$T/net#g" \
    -e "s#/proc/cmdline#$T/cmdline#g" "$SCRIPT" > "$T/openeet-rpi"

stub() { printf '#!/bin/sh\n%s\n' "$2" > "$T/bin/$1"; chmod +x "$T/bin/$1"; }
stub id 'echo 0'
stub systemctl 'exit 0'
stub ip "cat $T/routes"
stub nmcli "case \"\$3\" in on) echo enabled > $T/radio;; off) echo disabled > $T/radio;; *) cat $T/radio;; esac"
# Stands for the real (lower) system: records that the unit was written there too.
stub overlayroot-chroot "echo real >> $T/real; exec \"\$@\""
export PATH="$T/bin:$PATH"

UNIT=$T/units/openeet-wifi.service
fail() { echo "FAIL: $*" >&2; exit 1; }
rpi() { bash "$T/openeet-rpi" "$@"; }
reset() {
  rm -rf "$T/units" "$T/real"
  echo enabled > "$T/radio"
  echo "root=/dev/sda" > "$T/cmdline"
  echo "default via 192.0.2.1 dev $1 proto dhcp" > "$T/routes"
}

reset eth0
rpi wifi off >/dev/null
[ "$(cat "$T/radio")" = disabled ] || fail "off must turn the radio off"
grep -qx 'ExecStart=/usr/bin/nmcli radio wifi off' "$UNIT" || fail "off must be kept for the next boot"
[ -e "$T/units/multi-user.target.wants/openeet-wifi.service" ] || fail "boot unit must be enabled"
[ ! -e "$T/real" ] || fail "no overlay: nothing to write to the lower system"
[ "$(rpi wifi)" = "wifi: vypnutá" ] || fail "state must show off"
rpi wifi on >/dev/null
[ "$(cat "$T/radio")" = enabled ] || fail "on must turn the radio on"
grep -qx 'ExecStart=/usr/bin/nmcli radio wifi on' "$UNIT" || fail "on must be kept for the next boot"

for dev in wlan0 tun0; do
  reset "$dev"
  if rpi wifi off 2>/dev/null; then fail "off must refuse when only $dev is connected"; fi
  [ "$(cat "$T/radio")" = enabled ] || fail "a refused off must not touch the radio"
  [ ! -e "$UNIT" ] || fail "a refused off must not be kept"
done
rpi wifi off --force >/dev/null
[ "$(cat "$T/radio")" = disabled ] || fail "--force must turn the radio off"

reset eth0
echo "overlayroot=tmpfs:recurse=0 root=/dev/sda" > "$T/cmdline"
rpi wifi off >/dev/null
[ -e "$T/real" ] || fail "with the protection on, the real system must be written too"

for args in "bogus" "on --force" "off --bogus" "off --force x"; do
  reset eth0
  # shellcheck disable=SC2086
  if rpi wifi $args 2>/dev/null; then fail "'wifi $args' must be refused"; fi
  [ ! -e "$UNIT" ] || fail "'wifi $args' must change nothing"
done
echo "rpi_wifi: ok"
