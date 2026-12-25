#!/bin/bash
# Tests "openeet-rpi apply" and the start script with a real openeet binary, on
# a copy of the script whose system paths point to a temporary folder. Needs no
# root. Usage: tests/rpi_apply.sh [openeet binary]
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
OPENEET=$(readlink -f "${1:-$ROOT/target/debug/openeet}")
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
mkdir -p "$T/bin" "$T/data/openeet" "$T/etc" "$T/lower"
sed -e "s#/etc/openeet#$T/etc/openeet#g" -e "s#/data/openeet#$T/data/openeet#g" \
    -e "s#^DATA_DIR=.*#DATA_DIR=$T/data#" -e "s#/usr/local/bin#$T/bin#g" \
    -e "s#/proc/cmdline#$T/cmdline#g" -e "s#^CMDLINE=.*#CMDLINE=$T/cmdline#" \
    "$ROOT/tools/rpi/openeet-rpi.sh" > "$T/bin/openeet-rpi"
chmod +x "$T/bin/openeet-rpi"

stub() { printf '#!/bin/sh\n%s\n' "$2" > "$T/bin/$1"; chmod +x "$T/bin/$1"; }
stub id 'echo 0'
stub systemctl "echo \"\$@\" >> $T/systemctl"
stub sleep 'exit 0'
# Stands for the real (lower) system: its /etc/openeet is another folder.
cat > "$T/bin/overlayroot-chroot" <<STUB
#!/bin/bash
args=()
for a in "\$@"; do args+=("\${a//"$T/etc"/"$T/lower"}"); done
exec "\${args[@]}"
STUB
chmod +x "$T/bin/overlayroot-chroot"
# "run" shows which settings the service would use; all else is the real program.
stub openeet "for a in \"\$@\"; do last=\$a; done
[ \"\$last\" = run ] && exec grep ^environment \"\$2\"
exec $OPENEET \"\$@\""
export PATH="$T/bin:$PATH"

fail() { echo "FAIL: $*" >&2; exit 1; }
rpi() { bash "$T/bin/openeet-rpi" "$@"; }
# The start script as install writes it.
sed -n "/^  cat > \"\$START\" <<'EOF'/,/^EOF/p" "$T/bin/openeet-rpi" | sed '1d;$d' > "$T/start"
start() { sh "$T/start"; }

settings() {
  cat > "$T/data/openeet/openeet.toml" <<TOML
eic_popl = "CZ00000019"
id_jednotky = 11
id_pokl = "L0001"
certificate = "$2"   # comment
environment = "$1"
spool_dir = "spool"
register_link = "quorion"
TOML
}
cp "$ROOT/tests/fixtures/playground-CZ00000019.p12" "$T/data/openeet/certifikat.p12"
printf 'aaaa1111\n' > "$T/data/openeet/heslo"
echo "root=/dev/sda" > "$T/cmdline"

settings playground certifikat.p12
rpi apply > "$T/out" || fail "apply must work"
grep -q "záložní kopie: *shodná" "$T/out" || fail "status must say the copies match"
grep -q "restart openeet.service" "$T/systemctl" || fail "apply must restart the service"

# Changed only in /data: reported by status and by the start script.
settings production certifikat.p12
rpi status > "$T/out"
grep -q "záložní kopie: *JINÁ" "$T/out" || fail "status must show the difference"
start > "$T/out" 2>&1
grep -q "openeet-rpi apply" "$T/out" || fail "the start must log the difference"

rpi apply > /dev/null
[ -z "$(start 2>&1 >/dev/null)" ] || fail "nothing to log when the copies match"
[ "$(stat -c %a "$T/etc/openeet/heslo" "$T/etc/openeet/certifikat.p12" "$T/etc/openeet/openeet.toml" | sort -u)" = 600 ] \
  || fail "the copy must be readable only by root"

# A certificate under another name ends up in the copy too.
cp "$T/data/openeet/certifikat.p12" "$T/data/openeet/novy.p12"
settings production novy.p12
rpi apply > /dev/null
OPENEET_CERT_PASSWORD=aaaa1111 "$OPENEET" -c "$T/etc/openeet/openeet.toml" sign > /dev/null || fail "the copy must work on its own"

# Wrong settings change nothing.
before=$(cat "$T/etc/openeet/"*| sha256sum)
settings produkce novy.p12
if rpi apply > /dev/null 2>&1; then fail "wrong settings must be refused"; fi
settings playground novy.p12
echo wrong > "$T/data/openeet/heslo"
if rpi apply > /dev/null 2>&1; then fail "a wrong password must be refused"; fi
[ "$before" = "$(cat "$T/etc/openeet/"* | sha256sum)" ] || fail "a refused apply must not touch the copy"
echo aaaa1111 > "$T/data/openeet/heslo"

# Settings openeet can read but the copy cannot be made from.
settings playground novy.p12
sed -i 's/^certificate/"certificate"/' "$T/data/openeet/openeet.toml"
rm "$T/data/openeet/certifikat.p12"
if rpi apply > /dev/null 2>&1; then fail "a copy that cannot work must be refused"; fi
[ "$before" = "$(cat "$T/etc/openeet/"* | sha256sum)" ] || fail "the working copy must survive"

# With the protection on, the real system gets the copy as well.
echo "overlayroot=tmpfs:recurse=0 root=/dev/sda" > "$T/cmdline"
settings production novy.p12
rpi apply > /dev/null
diff -r "$T/etc/openeet" "$T/lower/openeet" || fail "the real system must have the same copy"

# Sales stored beside the copy are taken over once /data works.
mkdir -p "$T/etc/openeet/spool/rejected"
echo 1 > "$T/etc/openeet/spool/a.json"; echo 2 > "$T/etc/openeet/spool/rejected/b.json"
start > /dev/null 2>&1
[ "$(cat "$T/data/openeet/spool/a.json" "$T/data/openeet/spool/rejected/b.json")" = "$(printf '1\n2')" ] \
  || fail "the start must take over sales from the fallback spool"
[ ! -e "$T/etc/openeet/spool/a.json" ] || fail "a taken over sale must not stay behind"

# The data partition is gone: the service starts with production.
mv "$T/data/openeet" "$T/gone"
[ "$(start 2>/dev/null)" = 'environment = "production"' ] || fail "the fallback must use the applied settings"
if rpi apply 2>/dev/null; then fail "apply without /data must be refused"; fi
echo "rpi_apply: ok"
