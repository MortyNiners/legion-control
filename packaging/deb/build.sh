#!/usr/bin/env bash
# Builds the Debian package of Legion Control (unofficial, not affiliated with Lenovo) for
# Ubuntu 26.04 and Debian 13, amd64, with dpkg-deb alone: no debhelper, no cargo-deb.
#
#   packaging/deb/build.sh [OUTPUT_DIR]       default: target/deb ($CARGO_TARGET_DIR/deb)
#
# 1. Builds the release binaries (cargo build --release --locked), and refuses programs that name
#    a folder of this computer or hold the fake laptops' support entries (feature fake-laptops).
# 2. Lays out the package's files in OUTPUT_DIR/root, as scripts/install.sh installs them but
#    under /usr: /usr/bin, /usr/libexec, the units, D-Bus and polkit files, the desktop entry, the
#    AppStream metainfo and icons, the kernel module's source for DKMS, the source of the sensors
#    module with its command (nothing builds it until that command is run), the inactive udev rule of
#    macros with its command, documentation. Then DEBIAN/: control (the version is the first line of the changelog and has
#    to match Cargo.toml's: 0.2.0-beta.1 there is 0.2.0~beta1 here), md5sums, maintainer scripts.
# 3. Checks that the programs need no library the Depends do not name, and no newer C library.
# 4. OUTPUT_DIR/legion-control_<version>_amd64.deb, owned by root, compressed with xz.
#
# Needs: cargo, dpkg-deb, gzip, readelf (binutils), python3. Run it as your user.
set -euo pipefail
umask 022
cd "$(dirname "$0")/../.."
REPO=$PWD
DEB=packaging/deb
TARGET=${CARGO_TARGET_DIR:-$REPO/target}
OUT=${1:-$TARGET/deb}
PACKAGE=legion-control
APP_ID=io.github.legioncontrol.LegionControl
BUS=io.github.legioncontrol.Daemon

die() {
  echo "build.sh: $*" >&2
  exit 1
}

# ---- versions -------------------------------------------------------------------------------
VERSION=$(sed -n '1s/^legion-control (\([^)]*\)) .*/\1/p' $DEB/changelog)
[[ -n $VERSION ]] || die "no version on the first line of $DEB/changelog"
UPSTREAM=${VERSION%-*}
CARGO_VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
if [[ $CARGO_VERSION == *-* ]]; then
  # A pre-release sorts before the release in Debian only with "~": 0.2.0-beta.1 -> 0.2.0~beta1.
  PRE=${CARGO_VERSION#*-}
  EXPECTED="${CARGO_VERSION%%-*}~${PRE//./}"
else
  EXPECTED=$CARGO_VERSION
fi
[[ $UPSTREAM == "$EXPECTED" ]] ||
  die "$DEB/changelog has $UPSTREAM, Cargo.toml $CARGO_VERSION (that is $EXPECTED here)"
MAINTAINER=$(sed -n 's/^ -- \(.*>\)  .*$/\1/p' $DEB/changelog | head -n 1)
CHANGED=$(sed -n 's/^ -- .*>  \(.*\)$/\1/p' $DEB/changelog | head -n 1)
[[ -n $MAINTAINER && -n $CHANGED ]] || die "no maintainer line in $DEB/changelog"
# Every file gets the time of the last changelog entry: the same sources give the same package.
SOURCE_DATE_EPOCH=$(date -d "$CHANGED" +%s)
export SOURCE_DATE_EPOCH
DKMS_VERSION=$(sed -n 's/^PACKAGE_VERSION="\(.*\)"/\1/p' kernel/dkms.conf)
[[ -n $DKMS_VERSION ]] || die "no PACKAGE_VERSION in kernel/dkms.conf"
SENSORS_VERSION=$(sed -n 's/^PACKAGE_VERSION="\(.*\)"/\1/p' kernel/sensors/dkms.conf)
[[ -n $SENSORS_VERSION ]] || die "no PACKAGE_VERSION in kernel/sensors/dkms.conf"

# ---- 1. programs -----------------------------------------------------------------------------
# With the target named, cargo builds in a folder of its own (TARGET/x86_64-unknown-linux-gnu), so
# this and scripts/install.sh do not rebuild each other's programs. No path of this computer goes
# into them (panic messages name source files): the crates' folder, the repository and the target
# folder are written as /cargo, /legion-control and /target.
TRIPLE=x86_64-unknown-linux-gnu
CARGO_DIR=${CARGO_HOME:-$HOME/.cargo}
SEP=$'\x1f'
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$CARGO_DIR=/cargo$SEP\
--remap-path-prefix=$REPO=/legion-control$SEP--remap-path-prefix=$TARGET=/target"
echo "==> Building the release binaries"
cargo build --release --locked --target $TRIPLE -p legion-controld -p legion-control
BIN=$TARGET/$TRIPLE/release
for program in "$BIN/legion-control" "$BIN/legion-controld"; do
  if grep -a -q -F -e "$HOME/" -e "$REPO" -e "$CARGO_DIR" "$program"; then
    die "$program names a folder of this computer"
  fi
done
# The machine type of the fake laptops' test-only support entries: a program that holds it was
# built with the feature fake-laptops, which only the tests use.
for program in "$BIN/legion-control" "$BIN/legion-controld"; do
  if grep -a -q -F fake-mainline "$program"; then
    die "$program contains the fake laptops' support entries (feature fake-laptops)"
  fi
done

# ---- 2. files --------------------------------------------------------------------------------
echo "==> Laying out $PACKAGE $VERSION"
ROOT=$OUT/root
rm -rf "$ROOT"
mkdir -p "$ROOT/DEBIAN"

put() { # put MODE SOURCE DESTINATION
  install -D -m "$1" "$2" "$3"
}

put 0755 "$BIN/legion-control" "$ROOT/usr/bin/legion-control"
put 0755 "$BIN/legion-controld" "$ROOT/usr/libexec/legion-controld"

for unit in legion-controld legion-control-gpu-boot legion-control-gpu-auto \
  legion-control-power-modes; do
  put 0644 data/$unit.service "$ROOT/usr/lib/systemd/system/$unit.service"
done
for unit in gpu-manager nvidia-powerd; do
  put 0644 data/$unit.service.d/50-legion-control-igpu-only.conf \
    "$ROOT/usr/lib/systemd/system/$unit.service.d/50-legion-control-igpu-only.conf"
done
# The user unit of the adaptive refresh rate runs the app, which is in /usr/bin here.
USER_UNIT=$ROOT/usr/lib/systemd/user/legion-control-refresh-rate.service
mkdir -p "$(dirname "$USER_UNIT")"
sed 's#^ExecStart=/usr/local/bin/legion-control #ExecStart=/usr/bin/legion-control #' \
  data/legion-control-refresh-rate.service >"$USER_UNIT"
chmod 0644 "$USER_UNIT"
grep -q '^ExecStart=/usr/bin/legion-control --refresh-rate-service$' "$USER_UNIT" ||
  die "the user unit's ExecStart= did not change to /usr/bin"

put 0644 data/$BUS.service "$ROOT/usr/share/dbus-1/system-services/$BUS.service"
put 0644 data/$BUS.conf "$ROOT/usr/share/dbus-1/system.d/$BUS.conf"
put 0644 data/io.github.legioncontrol.policy \
  "$ROOT/usr/share/polkit-1/actions/io.github.legioncontrol.policy"
put 0644 data/$APP_ID.desktop "$ROOT/usr/share/applications/$APP_ID.desktop"
put 0644 data/$APP_ID.metainfo.xml "$ROOT/usr/share/metainfo/$APP_ID.metainfo.xml"
put 0644 data/icons/hicolor/scalable/apps/$APP_ID.svg \
  "$ROOT/usr/share/icons/hicolor/scalable/apps/$APP_ID.svg"
put 0644 data/icons/hicolor/symbolic/apps/$APP_ID-symbolic.svg \
  "$ROOT/usr/share/icons/hicolor/symbolic/apps/$APP_ID-symbolic.svg"

# Keyboard access for macros: the rule inactive, and the command that links it (opt-in).
put 0644 data/70-legion-control.rules "$ROOT/usr/share/legion-control/70-legion-control.rules"
put 0644 scripts/keyboard-access.sh "$ROOT/usr/share/legion-control/keyboard-access.sh"
put 0755 packaging/deb/legion-control-keyboard-access "$ROOT/usr/sbin/legion-control-keyboard-access"

# The kernel module's source, built by DKMS in the postinst (on the machine types it is for).
SRC=$ROOT/usr/src/legion-control-wmi-$DKMS_VERSION
for file in legion_control_wmi.c Makefile dkms.conf; do
  put 0644 kernel/$file "$SRC/$file"
done

# The read-only sensors module of other machine types: its source and the command that has DKMS
# build it (opt-in; the postinst builds it again only where it is turned on).
SRC=$ROOT/usr/src/legion-control-sensors-$SENSORS_VERSION
for file in legion_control_sensors.c lcs_index.c lcs_index.h lcs_known.h Makefile dkms.conf; do
  put 0644 kernel/sensors/$file "$SRC/$file"
done
put 0644 scripts/sensors-module.sh "$ROOT/usr/share/legion-control/sensors-module.sh"
put 0755 packaging/deb/legion-control-sensors "$ROOT/usr/sbin/legion-control-sensors"

DOC=$ROOT/usr/share/doc/$PACKAGE
put 0644 $DEB/copyright "$DOC/copyright"
# Over 4 kB, so compressed as Debian's policy (12.3) asks of the documentation.
gzip -9n <$DEB/README.Debian >"$DOC/README.Debian.gz"
gzip -9n <$DEB/changelog >"$DOC/changelog.Debian.gz"
# The licences of the Rust crates linked into the programs (the copyright file refers to it).
cargo tree --locked -e normal,no-proc-macro --prefix none --format $'{p}\t{l}\t{r}' \
  --target $TRIPLE -p legion-control -p legion-controld |
  python3 -I $DEB/third-party-licenses.py "$VERSION" | gzip -9n >"$DOC/third-party-licenses.txt.gz"
mkdir -p "$ROOT/usr/share/man/man1" "$ROOT/usr/share/man/man8"
gzip -9n <$DEB/legion-control.1 >"$ROOT/usr/share/man/man1/legion-control.1.gz"
gzip -9n <$DEB/legion-control-keyboard-access.8 \
  >"$ROOT/usr/share/man/man8/legion-control-keyboard-access.8.gz"
gzip -9n <$DEB/legion-control-sensors.8 >"$ROOT/usr/share/man/man8/legion-control-sensors.8.gz"
chmod 0644 "$DOC"/*.gz "$ROOT"/usr/share/man/man*/*.gz

# ---- 3. what the programs need ---------------------------------------------------------------
# The Depends name the package of every library the programs load (dpkg-shlibdeps on Ubuntu
# 26.04 gave the versions; GTK 4.16 and libadwaita 1.6 are what Cargo.toml builds against, newer
# than the symbols alone need). A new library, or a newer C library, has to be added there first.
NEEDED=$(readelf -d "$ROOT/usr/bin/legion-control" "$ROOT/usr/libexec/legion-controld" |
  sed -n 's/.*(NEEDED).*Shared library: \[\(.*\)\]/\1/p' | LC_ALL=C sort -u | tr '\n' ' ')
KNOWN="ld-linux-x86-64.so.2 libadwaita-1.so.0 libc.so.6 libcairo.so.2 libgcc_s.so.1 \
libgdk_pixbuf-2.0.so.0 libgio-2.0.so.0 libglib-2.0.so.0 libgobject-2.0.so.0 libgraphene-1.0.so.0 \
libgtk-4.so.1 libm.so.6 libpango-1.0.so.0 "
[[ $NEEDED == "$KNOWN" ]] || die "the programs need other libraries: $NEEDED (Depends: $KNOWN)"
LIBC_MIN=$(sed -n 's/^Depends:.*libc6 (>= \([0-9.]*\)).*/\1/p' $DEB/control)
GLIBC=$(readelf -W --dyn-syms "$ROOT/usr/bin/legion-control" "$ROOT/usr/libexec/legion-controld" |
  grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -n 1)
[[ $(printf '%s\n%s\n' "$GLIBC" "$LIBC_MIN" | sort -V | tail -n 1) == "$LIBC_MIN" ]] ||
  die "the programs need glibc $GLIBC, the Depends say libc6 (>= $LIBC_MIN)"

# ---- DEBIAN/ ---------------------------------------------------------------------------------
for script in preinst postinst prerm postrm; do
  sed -e "s/@DKMS_VERSION@/$DKMS_VERSION/g" -e "s/@SENSORS_VERSION@/$SENSORS_VERSION/g" \
    $DEB/$script >"$ROOT/DEBIAN/$script"
  chmod 0755 "$ROOT/DEBIAN/$script"
done
# Before the times are set: dpkg-deb stores what it finds.
find "$ROOT" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
(cd "$ROOT" && find . -path ./DEBIAN -prune -o -type f -printf '%P\n' | LC_ALL=C sort |
  xargs -d '\n' md5sum) >"$ROOT/DEBIAN/md5sums"
# As dpkg-gencontrol counts it: KiB of each file or link, rounded up, and 1 for each directory.
INSTALLED_SIZE=$(cd "$ROOT" && find . -path ./DEBIAN -prune -o ! -path . \
  \( \( -type f -o -type l \) -printf '%s\n' -o -printf 'dir\n' \) |
  awk '$1 == "dir" { k += 1; next } { k += int(($1 + 1023) / 1024) } END { print k }')
sed -e "s|@VERSION@|$VERSION|" -e "s|@MAINTAINER@|$MAINTAINER|" \
  -e "s|@INSTALLED_SIZE@|$INSTALLED_SIZE|" $DEB/control >"$ROOT/DEBIAN/control"
chmod 0644 "$ROOT/DEBIAN/control" "$ROOT/DEBIAN/md5sums"
if grep -rn '@[A-Z_]*@' "$ROOT/DEBIAN"; then
  die "a placeholder was left in DEBIAN/"
fi
if grep -r -l -a -F -e "$HOME/" -e "$REPO" "$ROOT"; then
  die "these files name a folder of this computer"
fi
touch -h -d "@$SOURCE_DATE_EPOCH" "$ROOT/DEBIAN" "$ROOT/DEBIAN"/*

# ---- 4. the package --------------------------------------------------------------------------
FILE=$OUT/${PACKAGE}_${VERSION}_amd64.deb
dpkg-deb --root-owner-group -Zxz --build "$ROOT" "$FILE" >/dev/null
echo "==> $FILE ($(du -h "$FILE" | cut -f1), Installed-Size $INSTALLED_SIZE KiB)"
