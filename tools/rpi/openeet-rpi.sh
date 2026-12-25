#!/bin/bash
# openeet-rpi.sh: sets up openeet on a Raspberry Pi with a read-only system.
#
# Layout:
#   /usr/local/bin/openeet           program (system partition, read-only once protected)
#   /usr/local/bin/openeet-rpi       this script, so "sudo openeet-rpi status" works anywhere
#   /etc/openeet/                    fallback copy of settings + certificate (read-only)
#   /data/openeet/                   settings, certificate, password, spool (writable partition "data")
#
# Commands (run as root):
#   install <openeet-binary> <openeet.toml> <certificate.p12>
#   update  <openeet-binary>         replace the program (protection must be off)
#   apply                            use the settings and certificate changed in /data/openeet:
#                                    check them, renew the fallback copy, restart the service
#   ro-on                            turn the read-only protection on (reboot)
#   ro-off                           turn it off for maintenance (reboot)
#   status                           show protection, data partition and service state
#   log                              follow the service log (Ctrl+C to stop)
#   debug on|off                     detailed service log incl. the XML sent to EET
#                                    and its reply (stays on after reboot until "off")
#   debug save                       save the service log to /data/openeet/log/
#   wifi on|off                      turn the wifi radio on or off (stays so after reboot;
#                                    "off --force" also when there is no other connection)
#
# install and update also turn wifi power saving off (NetworkManager default).
#
# The protection uses Raspberry Pi OS's overlayroot (as raspi-config does) with
# "recurse=0", so only the system is frozen and /data stays writable.

set -euo pipefail

DATA_LABEL=data
DATA_DIR=/data
APP_DIR=$DATA_DIR/openeet
FALLBACK_DIR=/etc/openeet
SETTINGS="openeet.toml certifikat.p12 heslo"
BIN=/usr/local/bin/openeet
START=/usr/local/bin/openeet-start
SELF=/usr/local/bin/openeet-rpi
SELF_NAME=$(basename "$0")
UNIT=/etc/systemd/system/openeet.service
DEBUG_CONF=/etc/systemd/system/openeet.service.d/debug.conf
WIFI_UNIT=/etc/systemd/system/openeet-wifi.service
# openeet=trace adds the signed XML request and EET's reply to the log.
DEBUG_LEVEL="debug,openeet=trace"

if [ -e /boot/firmware/cmdline.txt ]; then
  BOOT=/boot/firmware
else
  BOOT=/boot
fi
CMDLINE=$BOOT/cmdline.txt

die() { echo "chyba: $*" >&2; exit 1; }
need_root() { [ "$(id -u)" -eq 0 ] || die "spusťte přes sudo"; }

overlay_active() { grep -q "overlayroot=tmpfs" /proc/cmdline; }
overlay_configured() { grep -q "overlayroot=tmpfs" "$CMDLINE"; }
need_rw_system() {
  overlay_active && die "ochrana systému je zapnutá; nejdřív 'sudo $0 ro-off' a restart"
  return 0
}

# Runs a command on the real (lower) system when the overlay is active,
# otherwise directly.
on_real_system() {
  if overlay_active; then
    command -v overlayroot-chroot >/dev/null || die "chybí overlayroot-chroot"
    overlayroot-chroot "$@"
  else
    "$@"
  fi
}

with_boot_rw() {
  local was_ro=no
  if findmnt -no OPTIONS "$BOOT" | grep -qw ro; then
    mount -o remount,rw "$BOOT" || die "nelze zapisovat na $BOOT"
    was_ro=yes
  fi
  "$@"
  if [ "$was_ro" = yes ]; then mount -o remount,ro "$BOOT" || true; fi
}

setup_data_partition() {
  local dev
  dev=$(blkid -L "$DATA_LABEL" || true)
  [ -n "$dev" ] || die "nenašel jsem oddíl s popiskem '$DATA_LABEL' (ext4). Vytvořte ho (viz docs/rpi-setup.md) nebo připojte USB disk s tímto popiskem."
  mkdir -p "$DATA_DIR"
  if ! grep -q "LABEL=${DATA_LABEL}[[:space:]]" /etc/fstab; then
    echo "LABEL=$DATA_LABEL  $DATA_DIR  ext4  defaults,noatime,nofail,x-systemd.device-timeout=5s  0  2" >> /etc/fstab
    systemctl daemon-reload
  fi
  mountpoint -q "$DATA_DIR" || mount "$DATA_DIR"
  mkdir -p "$APP_DIR/spool"
}

write_start_script() {
  cat > "$START" <<'EOF'
#!/bin/sh
# Starts openeet with settings from the data partition, or the fallback copy.
for dir in /data/openeet /etc/openeet; do
  if [ -r "$dir/openeet.toml" ] && [ -r "$dir/heslo" ]; then
    [ "$dir" = /etc/openeet ] && echo "openeet: datový oddíl nefunguje, použita záložní kopie nastavení" >&2
    if [ "$dir" = /data/openeet ]; then
      /usr/local/bin/openeet-rpi compare >&2
      # Unsent sales from a time when the data partition was missing.
      for sub in . rejected confirmed; do
        for sale in "/etc/openeet/spool/$sub"/*.json; do
          [ -e "$sale" ] || continue
          mkdir -p "$dir/spool/$sub"
          mv -n "$sale" "$dir/spool/$sub/" && echo "openeet: převzata tržba ze záložního úložiště" >&2
        done
      done
    fi
    OPENEET_CERT_PASSWORD=$(cat "$dir/heslo")
    export OPENEET_CERT_PASSWORD
    exec /usr/local/bin/openeet -c "$dir/openeet.toml" run
  fi
done
echo "openeet: nenalezeno nastavení" >&2
exit 1
EOF
  chmod 755 "$START"
}

write_unit() {
  cat > "$UNIT" <<EOF
[Unit]
Description=openeet EET 2.0 bridge
After=network-online.target data.mount
Wants=network-online.target

[Service]
ExecStart=$START
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
EOF
}

# Wifi power saving off: on 2026-12-15 the RPi's wifi hung and stayed down
# for hours; power saving makes weak connections worse. A NetworkManager
# default covers every wifi connection, also ones netplan regenerates.
NM_WIFI_CONF=/etc/NetworkManager/conf.d/99-openeet-wifi-powersave.conf
wifi_powersave_off() {
  [ -d /etc/NetworkManager ] || return 0
  mkdir -p "$(dirname "$NM_WIFI_CONF")"
  printf '[connection]\n# 2 = vypnuto (openeet-rpi)\nwifi.powersave = 2\n' > "$NM_WIFI_CONF"
  systemctl reload NetworkManager 2>/dev/null || true
  # Takes effect now as well, without reconnecting.
  if command -v iw >/dev/null; then
    for dev in /sys/class/net/*/wireless; do
      [ -e "$dev" ] || continue
      dev=$(basename "$(dirname "$dev")")
      iw dev "$dev" set power_save off 2>/dev/null || true
    done
  fi
  echo "Úspora energie wifi vypnuta."
}

wifi_powersave_state() {
  command -v iw >/dev/null || { echo "neznámá (chybí iw)"; return; }
  local dev out=""
  for dev in /sys/class/net/*/wireless; do
    [ -e "$dev" ] || continue
    dev=$(basename "$(dirname "$dev")")
    out="$out$dev $(iw dev "$dev" get power_save 2>/dev/null | awk '{print $NF}') "
  done
  echo "${out:-žádná wifi}"
}

# Writes settings and certificate to a folder in the form the service uses.
# Files are 600: the toml may still contain a password until it is removed here.
write_settings() {
  # Each step returns on failure: `set -e` is off when the caller tests the result.
  local dir=$1 toml=$2 cert=$3
  install -m 600 "$toml" "$dir/openeet.toml" || return 1
  [ "$cert" -ef "$dir/certifikat.p12" ] || install -m 600 "$cert" "$dir/certifikat.p12" || return 1
  # Point the settings at the copied certificate and the local spool.
  sed -i -E \
    -e 's#^[[:space:]]*certificate[[:space:]]*=.*#certificate = "certifikat.p12"#' \
    -e 's#^[[:space:]]*spool_dir[[:space:]]*=.*#spool_dir = "spool"#' \
    -e '/^[[:space:]]*certificate_password[[:space:]]*=/d' \
    "$dir/openeet.toml" || return 1
  grep -q '^spool_dir' "$dir/openeet.toml" || echo 'spool_dir = "spool"' >> "$dir/openeet.toml" || return 1
  # As a service there is no stdin: the register is always the Quorion link.
  sed -i -E 's#^[[:space:]]*register_link[[:space:]]*=.*#register_link = "quorion"#' "$dir/openeet.toml" || return 1
  grep -q '^register_link' "$dir/openeet.toml" || echo 'register_link = "quorion"' >> "$dir/openeet.toml"
}

# What the fallback copy should contain now, written to folder $1.
expected_fallback() {
  local out=$1 cert
  cert=$(sed -n -E 's#^[[:space:]]*certificate[[:space:]]*=[[:space:]]*["'"'"']([^"'"'"']*)["'"'"'].*#\1#p' "$APP_DIR/openeet.toml" | head -n 1)
  case "$cert" in /*) ;; *) cert=$APP_DIR/$cert ;; esac
  write_settings "$out" "$APP_DIR/openeet.toml" "$cert" && install -m 600 "$APP_DIR/heslo" "$out/heslo"
}

# Compares the fallback copy with the settings in /data. Without the right to
# read them, or without /data, the answer is "neznámá".
fallback_state() {
  local tmp state=neznámá
  if [ -r "$APP_DIR/openeet.toml" ] && [ -r "$APP_DIR/heslo" ]; then
    tmp=$(mktemp -d)
    if expected_fallback "$tmp" 2>/dev/null; then
      state=shodná
      for f in $SETTINGS; do cmp -s "$tmp/$f" "$FALLBACK_DIR/$f" || state=odlišná; done
    fi
    rm -rf "$tmp"
  fi
  echo "$state"
}

cmd_apply() {
  need_root
  local tmp f
  if [ ! -r "$APP_DIR/openeet.toml" ] || [ ! -r "$APP_DIR/heslo" ]; then
    die "v $APP_DIR chybí openeet.toml nebo heslo (je datový oddíl připojen?)"
  fi
  # Reads settings, certificate and password without sending or storing anything.
  OPENEET_CERT_PASSWORD=$(cat "$APP_DIR/heslo") "$BIN" -c "$APP_DIR/openeet.toml" sign >/dev/null \
    || die "nastavení v $APP_DIR je chybné, nic se nezměnilo"
  tmp=$(mktemp -d)
  # shellcheck disable=SC2064
  trap "rm -rf '$tmp'" EXIT
  expected_fallback "$tmp" || die "záložní kopii nejde připravit, nic se nezměnilo"
  OPENEET_CERT_PASSWORD=$(cat "$tmp/heslo") "$BIN" -c "$tmp/openeet.toml" sign >/dev/null \
    || die "záložní kopie by nefungovala, nic se nezměnilo"
  # With the protection on, the copy goes to the real system (to survive a
  # reboot) and to the running one. Contents go through a pipe, never through
  # arguments, which other users could read.
  for f in $SETTINGS; do
    if overlay_active; then
      on_real_system sh -c "umask 077; mkdir -p '$FALLBACK_DIR'; cat > '$FALLBACK_DIR/$f.new' && mv '$FALLBACK_DIR/$f.new' '$FALLBACK_DIR/$f'" < "$tmp/$f"
      on_real_system cat "$FALLBACK_DIR/$f" | cmp -s - "$tmp/$f" || die "záložní kopii $f se nepodařilo zapsat"
    fi
    ( umask 077; mkdir -p "$FALLBACK_DIR"; cat "$tmp/$f" > "$FALLBACK_DIR/$f.new"; mv "$FALLBACK_DIR/$f.new" "$FALLBACK_DIR/$f" )
  done
  sync
  [ "$(fallback_state)" = shodná ] || die "záložní kopie nastavení nesouhlasí"
  systemctl restart openeet.service
  sleep 2
  cmd_status
}

# For the start script: a line for the log when the copies differ.
cmd_compare() {
  [ "$(fallback_state)" != odlišná ] \
    || echo "openeet: záložní kopie nastavení je jiná než $APP_DIR; spusťte sudo openeet-rpi apply"
}

cmd_install() {
  need_root; need_rw_system
  [ $# -eq 3 ] || die "použití: $0 install <openeet> <openeet.toml> <certifikat.p12>"
  local bin=$1 toml=$2 cert=$3
  if [ ! -f "$bin" ] || [ ! -f "$toml" ] || [ ! -f "$cert" ]; then die "soubor neexistuje"; fi
  # A bare name ("openeet") would be looked up in PATH: run it by full path.
  bin=$(readlink -f "$bin")
  "$bin" --version >/dev/null || die "$bin nejde spustit (je pro tuto architekturu?)"

  setup_data_partition
  install -m 755 "$bin" "$BIN"
  install_self

  read -r -s -p "Heslo k certifikátu: " pw; echo
  for dir in "$APP_DIR" "$FALLBACK_DIR"; do
    ( umask 077; mkdir -p "$dir"; write_settings "$dir" "$toml" "$cert"; printf '%s' "$pw" > "$dir/heslo" )
  done
  unset pw

  # ModemManager (if installed) would probe the register's USB port; keep it away.
  echo 'SUBSYSTEM=="tty", KERNEL=="ttyACM[0-9]*", ENV{ID_MM_DEVICE_IGNORE}="1"' > /etc/udev/rules.d/99-openeet.rules
  udevadm control --reload-rules 2>/dev/null || true

  wifi_powersave_off

  write_start_script
  write_unit
  systemctl daemon-reload
  systemctl enable --now openeet.service
  sleep 2
  cmd_status || true
  echo
  echo "Hotovo. Vyzkoušejte prodej, pak zapněte ochranu: sudo $0 ro-on"
}

# Copies this script to $SELF (skipped when it already runs from there).
install_self() {
  local me
  me=$(readlink -f "$0")
  [ "$me" = "$SELF" ] || install -m 755 "$me" "$SELF"
}

cmd_update() {
  need_root; need_rw_system
  if [ $# -ne 1 ] || [ ! -f "$1" ]; then die "použití: $0 update <openeet>"; fi
  local bin
  bin=$(readlink -f "$1")
  "$bin" --version >/dev/null || die "$1 nejde spustit"
  # Copy next to the old binary first and swap in one step, so a power cut
  # during the copy cannot leave a half-written program.
  install -m 755 "$bin" "$BIN.new"
  sync
  mv -f "$BIN.new" "$BIN"
  install_self
  write_start_script
  sync
  wifi_powersave_off
  systemctl restart openeet.service
  "$BIN" --version
}

cmd_ro_on() {
  need_root
  if overlay_configured; then echo "Ochrana už je nastavená."; return 0; fi
  [ "$(awk '/MemTotal/{print $2; exit}' /proc/meminfo)" -gt 262144 ] || die "overlay potřebuje aspoň 512 MB RAM"
  dpkg -s overlayroot >/dev/null 2>&1 || apt-get install -y overlayroot
  # Boot partition read-only (as raspi-config does).
  sed -i -E "s#^([^#].*[[:space:]]${BOOT}[[:space:]]+vfat[[:space:]]+)defaults([^,ro]|$)#\1defaults,ro\2#" /etc/fstab
  # Root as overlay in RAM; recurse=0 keeps /data writable.
  with_boot_rw sed -i "1 s#^#overlayroot=tmpfs:recurse=0 #" "$CMDLINE"
  echo "Ochrana zapnuta, projeví se po restartu (sudo reboot)."
}

cmd_ro_off() {
  need_root
  if overlay_configured; then
    with_boot_rw sed -i -E "s#overlayroot=tmpfs[^ ]* ##" "$CMDLINE"
  fi
  on_real_system sed -i -E "s#^([^#].*[[:space:]]${BOOT}[[:space:]]+vfat[[:space:]]+)defaults,ro#\1defaults#" /etc/fstab
  echo "Ochrana vypnuta, projeví se po restartu (sudo reboot)."
}

cmd_status() {
  echo "ochrana systému: $(overlay_active && echo zapnutá || echo vypnutá) (po restartu: $(overlay_configured && echo zapnutá || echo vypnutá))"
  echo "boot oddíl:      $(findmnt -no OPTIONS "$BOOT" | grep -qw ro && echo 'jen pro čtení' || echo zapisovatelný)"
  if mountpoint -q "$DATA_DIR" && findmnt -no OPTIONS "$DATA_DIR" | grep -qw rw; then
    echo "datový oddíl:    $DATA_DIR připojen, zapisovatelný"
  else
    echo "datový oddíl:    NENÍ připojen nebo je jen pro čtení"
  fi
  echo "wifi:            $(wifi_radio_state)"
  echo "úspora wifi:     $(wifi_powersave_state)"
  case "$(fallback_state)" in
    shodná)  echo "záložní kopie:   shodná s nastavením v $APP_DIR" ;;
    odlišná) echo "záložní kopie:   JINÁ než nastavení v $APP_DIR; spusťte: sudo $SELF_NAME apply" ;;
    *)       echo "záložní kopie:   nelze porovnat (spusťte přes sudo, s připojeným oddílem $DATA_DIR)" ;;
  esac
  echo "služba:          $(systemctl is-active openeet.service 2>/dev/null || true)"
  echo "debug log:       $(debug_state)"
  local dir=$APP_DIR
  [ -r "$dir/openeet.toml" ] || dir=$FALLBACK_DIR
  if [ -r "$dir/openeet.toml" ] && [ -r "$dir/heslo" ]; then
    OPENEET_CERT_PASSWORD=$(cat "$dir/heslo") "$BIN" -c "$dir/openeet.toml" status
  fi
}

cmd_log() {
  journalctl -u openeet.service -n 100 -f
}

debug_state() {
  if [ -f "$DEBUG_CONF" ]; then echo "zapnutý ($DEBUG_LEVEL)"; else echo vypnutý; fi
}

# Writes (or with "-" removes) the debug drop-in on the running system and,
# when the protection is on, also on the real system so it survives a reboot.
set_debug_conf() {
  local body=$1
  local script
  if [ "$body" = - ]; then
    script="rm -f '$DEBUG_CONF'"
  else
    script="mkdir -p '$(dirname "$DEBUG_CONF")' && printf '%s\n' '[Service]' 'Environment=RUST_LOG=$DEBUG_LEVEL' > '$DEBUG_CONF'"
  fi
  sh -c "$script"
  if overlay_active; then on_real_system sh -c "$script"; fi
}

cmd_debug() {
  need_root
  case "${1:-}" in
    on)
      set_debug_conf on
      systemctl daemon-reload
      systemctl restart openeet.service
      sleep 2
      echo "Debug ZAPNUT: RUST_LOG=$DEBUG_LEVEL, služba $(systemctl is-active openeet.service || true)."
      echo "V logu bude i XML odeslané do EET a odpověď. Sledování: sudo $SELF_NAME log"
      echo "Uložení do souboru: sudo $SELF_NAME debug save   Vypnutí: sudo $SELF_NAME debug off"
      ;;
    off)
      set_debug_conf -
      systemctl daemon-reload
      systemctl restart openeet.service
      echo "Debug VYPNUT, služba $(systemctl is-active openeet.service || true)."
      ;;
    save)
      mountpoint -q "$DATA_DIR" || die "datový oddíl $DATA_DIR není připojen"
      local f
      f=$APP_DIR/log/openeet-$(date +%Y%m%d-%H%M%S).log
      mkdir -p "$APP_DIR/log"
      journalctl -u openeet.service --no-pager > "$f"
      sync
      echo "Uloženo: $f ($(du -h "$f" | cut -f1)). Log v paměti začíná posledním startem RPi."
      ;;
    "") echo "debug: $(debug_state)" ;;
    *) die "použití: $SELF_NAME debug on|off|save" ;;
  esac
}

wifi_radio_state() {
  command -v nmcli >/dev/null || { echo "neznámá (chybí nmcli)"; return; }
  case "$(LC_ALL=C nmcli radio wifi 2>/dev/null || true)" in
    enabled)  echo zapnutá ;;
    disabled) echo vypnutá ;;
    *)        echo "neznámá (neběží NetworkManager?)" ;;
  esac
}

# True when a default route goes through a physical non-wifi device.
wired_connection() {
  local dev
  for dev in $(ip -o route show default | sed -n 's/.* dev \([^ ]*\).*/\1/p'); do
    if [ -e "/sys/class/net/$dev/device" ] && [ ! -e "/sys/class/net/$dev/wireless" ]; then
      return 0
    fi
  done
  return 1
}

# A boot unit sets the radio, because NetworkManager remembers it only in /var,
# which is in RAM when the protection is on. Written to the running system and,
# with the protection on, also to the real one (like the debug drop-in).
set_wifi_unit() {
  local state=$1
  local wants=/etc/systemd/system/multi-user.target.wants
  local script="mkdir -p $wants && printf '%s\n' \
    '[Unit]' 'Description=openeet: wifi radio $state' \
    'After=NetworkManager.service' 'Before=NetworkManager-wait-online.service' '' \
    '[Service]' 'Type=oneshot' 'ExecStart=/usr/bin/nmcli radio wifi $state' '' \
    '[Install]' 'WantedBy=multi-user.target' > $WIFI_UNIT && ln -sf $WIFI_UNIT $wants/"
  sh -c "$script"
  if overlay_active; then on_real_system sh -c "$script"; fi
  systemctl daemon-reload
}

cmd_wifi() {
  local usage="použití: $SELF_NAME wifi on|off [--force]"
  case "${1:-}" in
    on|off) ;;
    "") echo "wifi: $(wifi_radio_state)"; return ;;
    *) die "$usage" ;;
  esac
  if [ $# -gt 2 ] || { [ $# -eq 2 ] && [ "$1 $2" != "off --force" ]; }; then die "$usage"; fi
  need_root
  command -v nmcli >/dev/null || die "chybí nmcli (NetworkManager)"
  if [ "$1" = off ] && [ "${2:-}" != --force ] && ! wired_connection; then
    die "RPi není připojené kabelem; bez wifi by nešly odesílat tržby ani vzdálené připojení. Připojte kabel, nebo použijte: sudo $SELF_NAME wifi off --force"
  fi
  # Saved first: turning wifi off may cut the ssh session running this script.
  set_wifi_unit "$1"
  nmcli radio wifi "$1"
  echo "Wifi: $(wifi_radio_state). Platí i po restartu."
}

case "${1:-}" in
  install) shift; cmd_install "$@" ;;
  update)  shift; cmd_update "$@" ;;
  apply)   cmd_apply ;;
  compare) cmd_compare ;;
  ro-on)   cmd_ro_on ;;
  ro-off)  cmd_ro_off ;;
  status)  cmd_status ;;
  log)     cmd_log ;;
  debug)   shift; cmd_debug "$@" ;;
  wifi)    shift; cmd_wifi "$@" ;;
  *) sed -n '2,26p' "$0" | sed 's/^# \{0,1\}//'; exit 1 ;;
esac
