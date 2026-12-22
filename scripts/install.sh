#!/usr/bin/env bash
# Installs Legion Control from the source code on this machine (unofficial, not affiliated with
# Lenovo).
#
# Run as your normal user from the repo root:
#   ./scripts/install.sh [--no-kernel | --rebuild-kernel] [--macros | --no-macros] [--sensors]
# The DKMS step is skipped when kernel/ matches the installed, loaded module; --no-kernel builds and
# loads no kernel module at all, the sensors module (5.) neither. The programs are built first, and
# refused if they hold the fake laptops' support entries (feature fake-laptops).
# Builds as you, then uses sudo for the system parts. Every installed path is recorded in
# /var/lib/legion-control/installed-files so ./scripts/uninstall.sh can remove exactly those.
# Not next to the Debian package (packaging/deb): this script stops while the package is
# installed, or removed but not purged, and the package does not install while that file exists.
#
#   1. kernel module legion_control_wmi via DKMS (signed with your enrolled MOK key, rebuilt on
#      kernel updates), then loaded: hwmon sensors and the firmware settings.
#      Only on the machine types it knows (MODULE_MACHINE_TYPES); elsewhere it would not bind.
#   2. legion-controld (system service, D-Bus activated) + D-Bus policy + polkit action, and the
#      GPU start-up helper legion-control-gpu-boot.service (enabled only on the machine types of the
#      GPU modes, GPU_MACHINE_TYPES: runs before udev in every boot and changes nothing unless
#      "iGPU only" is chosen in the app), and the lock service legion-control-gpu-auto.service
#      (enabled only on GPU_MACHINE_TYPES too: skipped unless "Hybrid-Auto" is chosen in the app),
#      and legion-control-power-modes.service (enabled: starts legion-controld at boot, skipped unless
#      switching the mode with the charger is on in the app or a charging mode was chosen in it).
#   3. legion-control (the app) + desktop entry + metainfo + icons, under /usr/local, and the user unit
#      legion-control-refresh-rate.service (not enabled: the app's switch does that).
#   4. Only with --macros: the udev rule that lets the logged-in user's app use /dev/uinput and read
#      the keyboards (macros). It lets every program of that user read the keyboards, so it is not
#      installed by default. Without either option an installed rule is kept (and updated);
#      --no-macros removes it and has udev process the devices again, so nobody who logs in later
#      gets the access (scripts/keyboard-access.sh); what was given ends with the next restart.
#   5. On the machine types the kernel module is not for: the source of the read-only sensors module
#      (kernel/sensors) and its command, /usr/sbin/legion-control-sensors, as the package has them.
#      Nothing is built unless --sensors runs `legion-control-sensors enable` at the end, or the
#      module is turned on already: then it is built again if its source changed. On a machine type
#      that has got the kernel module since, the sensors module is turned off and removed.
set -euo pipefail

cd "$(dirname "$0")/.."
# shellcheck source=keyboard-access.sh
source scripts/keyboard-access.sh
# shellcheck source=package.sh
source scripts/package.sh
# shellcheck source=sensors-module.sh
source scripts/sensors-module.sh
KVER_PKG=legion-control-wmi
KVER_VER=$(sed -n 's/^PACKAGE_VERSION="\(.*\)"/\1/p' kernel/dkms.conf)
APP_ID=io.github.legioncontrol.LegionControl
BUS=io.github.legioncontrol.Daemon
MANIFEST_DIR=/var/lib/legion-control
MANIFEST=$MANIFEST_DIR/installed-files
UDEV_RULE=/usr/lib/udev/rules.d/70-legion-control.rules
WITH_KERNEL=1
FORCE_KERNEL=0
WITH_MACROS=0
WITHOUT_MACROS=0
WITH_SENSORS=0
NO_KERNEL=0
for arg in "$@"; do
  case $arg in
    --no-kernel) WITH_KERNEL=0; NO_KERNEL=1 ;;
    --rebuild-kernel) FORCE_KERNEL=1 ;;
    --macros) WITH_MACROS=1 ;;
    --no-macros) WITHOUT_MACROS=1 ;;
    --sensors) WITH_SENSORS=1 ;;
    *)
      echo "Usage: $0 [--no-kernel | --rebuild-kernel] [--macros | --no-macros] [--sensors]"
      exit 2 ;;
  esac
done
if (( !WITH_KERNEL && FORCE_KERNEL )); then
  echo "--no-kernel and --rebuild-kernel contradict each other."; exit 2
fi
if (( NO_KERNEL && WITH_SENSORS )); then
  echo "--no-kernel and --sensors contradict each other."; exit 2
fi
if (( WITH_MACROS && WITHOUT_MACROS )); then
  echo "--macros and --no-macros contradict each other."; exit 2
fi

# True when the DKMS copy matches kernel/ and that exact build is installed and loaded, so the
# slow DKMS rebuild (several minutes) can be skipped. --rebuild-kernel forces it anyway.
kernel_up_to_date() {
  local src=/usr/src/$KVER_PKG-$KVER_VER f
  for f in legion_control_wmi.c Makefile dkms.conf; do
    cmp -s "kernel/$f" "$src/$f" || return 1
  done
  dkms status -m "$KVER_PKG" -v "$KVER_VER" -k "$(uname -r)" 2>/dev/null | grep -q ': installed' \
    || return 1
  [[ -r /sys/module/legion_control_wmi/srcversion ]] || return 1
  [[ $(cat /sys/module/legion_control_wmi/srcversion) == \
     "$(modinfo -F srcversion legion_control_wmi 2>/dev/null)" ]]
}

[[ $EUID -ne 0 ]] || { echo "Run as your normal user (the script calls sudo itself)."; exit 1; }
[[ $(cat /sys/class/dmi/id/sys_vendor) == LENOVO ]] || { echo "Not a Lenovo machine."; exit 1; }
# Two copies would share the service's name, its units and the kernel module's DKMS entry, and
# uninstall.sh would remove the package's files. The package refuses a development install too.
if package_installed; then
  echo "Legion Control is installed as a package (legion-control). Remove it first:"
  echo "  $(package_remove_command)"
  echo "then run this script again."
  exit 1
fi
# Removed but not purged: a later `apt purge` would remove the links of the units and the service's
# settings that this script sets up (the same paths), while its service runs.
if package_not_purged; then
  echo "The package legion-control was removed, but not purged: purging it later would also remove"
  echo "what this script sets up. Purge it first (that also removes the service's stored settings):"
  echo "  sudo apt purge legion-control"
  echo "then run this script again."
  exit 1
fi

# The machine types the kernel module binds on: its DMI allowlist. A test keeps this list equal to
# it and to crates/legion-control-core/src/support.rs.
MODULE_MACHINE_TYPES=(82RG)
# The machine types the GPU modes are used on: those, and the ones whose owner tested them without
# the kernel module. A test keeps this list equal to support::gpu_unit_machine_types().
GPU_MACHINE_TYPES=(82RG)
MACHINE_TYPE=$(cat /sys/class/dmi/id/product_name)
MODULE_MODEL=0
for mt in "${MODULE_MACHINE_TYPES[@]}"; do
  if [[ $MACHINE_TYPE == "$mt" ]]; then MODULE_MODEL=1; fi
done
GPU_MODEL=0
for mt in "${GPU_MACHINE_TYPES[@]}"; do
  if [[ $MACHINE_TYPE == "$mt" ]]; then GPU_MODEL=1; fi
done
if (( !MODULE_MODEL )); then
  echo "==> Kernel module not needed on this model"
  WITH_KERNEL=0
  FORCE_KERNEL=0
fi

echo "==> Building release binaries (as $USER)"
~/.cargo/bin/cargo build --release -p legion-controld -p legion-control 2>/dev/null \
  || cargo build --release -p legion-controld -p legion-control
# The machine type of the fake laptops' test-only support entries: a program that holds it was
# built with the feature fake-laptops, which only the tests use.
for program in target/release/legion-control target/release/legion-controld; do
  if grep -a -q -F fake-mainline "$program"; then
    echo "$program contains the fake laptops' support entries (feature fake-laptops)" >&2
    exit 1
  fi
done

echo "==> sudo is needed for the system parts"
sudo -v
sudo install -d -m 0755 "$MANIFEST_DIR"
sudo touch "$MANIFEST"

put() { # put MODE SRC DST
  sudo install -D -m "$1" "$2" "$3"
  grep -qxF "$3" <(sudo cat "$MANIFEST") || echo "$3" | sudo tee -a "$MANIFEST" >/dev/null
}

unput() { # unput DST: removes a file that put installed, and its line in the manifest
  sudo rm -f -- "$1"
  { sudo grep -vxF -- "$1" "$MANIFEST" || true; } | sudo tee "$MANIFEST.new" >/dev/null
  sudo mv -- "$MANIFEST.new" "$MANIFEST"
}

if (( WITH_KERNEL && !FORCE_KERNEL )) && kernel_up_to_date; then
  echo "==> Kernel module $KVER_PKG $KVER_VER unchanged and loaded, skipping DKMS" \
       "(./scripts/install.sh --rebuild-kernel forces it)"
  WITH_KERNEL=0
fi

if (( WITH_KERNEL )); then
  echo "==> Kernel module $KVER_PKG $KVER_VER via DKMS"
  SRC=/usr/src/$KVER_PKG-$KVER_VER
  # This version, and the older ones an earlier installation from the source code left with DKMS
  # (the package does not install next to this script, so every copy here is this script's).
  for dir in /usr/src/$KVER_PKG-*; do
    [[ -e $dir/dkms.conf || $dir == "$SRC" ]] || continue
    sudo dkms remove "$KVER_PKG/${dir#/usr/src/$KVER_PKG-}" --all >/dev/null 2>&1 || true
    sudo rm -rf "$dir"
  done
  sudo install -d "$SRC"
  sudo install -m 0644 kernel/legion_control_wmi.c kernel/Makefile kernel/dkms.conf "$SRC/"
  sudo dkms add "$KVER_PKG/$KVER_VER"
  sudo dkms install "$KVER_PKG/$KVER_VER"
  # Reload, so a module that is already loaded is replaced by the new build.
  sudo modprobe -r legion_control_wmi 2>/dev/null || true
  sudo modprobe legion_control_wmi
  for h in /sys/class/hwmon/hwmon*; do
    if [[ $(cat "$h/name") == legion_control ]]; then
      echo "    hwmon $h: fan1 $(cat "$h/fan1_input") rpm, fan2 $(cat "$h/fan2_input") rpm," \
           "EC CPU $(( $(cat "$h/temp1_input") / 1000 )) °C"
    fi
  done
fi

echo "==> System service legion-controld"
put 0755 target/release/legion-controld /usr/libexec/legion-controld
put 0644 data/legion-controld.service /usr/lib/systemd/system/legion-controld.service
put 0644 data/legion-control-gpu-boot.service /usr/lib/systemd/system/legion-control-gpu-boot.service
put 0644 data/legion-control-gpu-auto.service /usr/lib/systemd/system/legion-control-gpu-auto.service
put 0644 data/legion-control-power-modes.service /usr/lib/systemd/system/legion-control-power-modes.service
# Skipped only in an iGPU-only start-up (a ConditionPathExists on the helper's /run file).
for unit in gpu-manager nvidia-powerd; do
  put 0644 data/$unit.service.d/50-legion-control-igpu-only.conf \
    /usr/lib/systemd/system/$unit.service.d/50-legion-control-igpu-only.conf
done
put 0644 data/$BUS.service /usr/share/dbus-1/system-services/$BUS.service
put 0644 data/$BUS.conf /usr/share/dbus-1/system.d/$BUS.conf
put 0644 data/io.github.legioncontrol.policy /usr/share/polkit-1/actions/io.github.legioncontrol.policy
sudo systemctl daemon-reload
# Make the bus pick up the new policy (dbus-broker and dbus-daemon both implement ReloadConfig).
sudo busctl call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig >/dev/null
sudo systemctl try-restart legion-controld.service
# Starts legion-controld at boot; a condition skips it until the app's switch is on.
sudo systemctl enable legion-control-power-modes.service
if (( GPU_MODEL )); then
  # Not started now: "iGPU only" is offered after the next restart, once the helper has run.
  sudo systemctl enable legion-control-gpu-boot.service
  # A condition skips it until "Hybrid-Auto" is chosen; the app's choice then starts it at once. If
  # it runs already, it restarts with the new binary (on battery the lock engages again after ~3 s).
  sudo systemctl enable legion-control-gpu-auto.service
  # Optional and fails open: without it the laptop is plain Hybrid, so the rest is installed anyway.
  sudo systemctl try-restart legion-control-gpu-auto.service \
    || echo "Warning: Hybrid-Auto's lock service did not start; the laptop runs as plain Hybrid" \
            "(journalctl -u legion-control-gpu-auto)"
else
  echo "    GPU modes are not used on this model: their services stay off"
fi

echo "==> App legion-control"
put 0755 target/release/legion-control /usr/local/bin/legion-control
put 0644 data/$APP_ID.desktop /usr/local/share/applications/$APP_ID.desktop
put 0644 data/$APP_ID.metainfo.xml /usr/local/share/metainfo/$APP_ID.metainfo.xml
put 0644 data/icons/hicolor/scalable/apps/$APP_ID.svg /usr/local/share/icons/hicolor/scalable/apps/$APP_ID.svg
put 0644 data/icons/hicolor/symbolic/apps/$APP_ID-symbolic.svg /usr/local/share/icons/hicolor/symbolic/apps/$APP_ID-symbolic.svg
put 0644 data/legion-control-refresh-rate.service /usr/lib/systemd/user/legion-control-refresh-rate.service
# "Adaptive refresh rate" runs from this user's session, so without sudo. The app's switch enables it;
# if it runs already, it restarts with the new binary and keeps the rate.
systemctl --user daemon-reload || true
systemctl --user try-restart legion-control-refresh-rate.service || true
sudo gtk-update-icon-cache -q -t -f /usr/local/share/icons/hicolor 2>/dev/null || true
sudo update-desktop-database -q /usr/local/share/applications 2>/dev/null || true

# Keyboard access for macros: kept where it is installed, so earlier installs keep their macros.
if (( WITH_MACROS )); then
  MACROS=on
elif (( WITHOUT_MACROS )); then
  MACROS=off
elif [[ -e $UDEV_RULE ]]; then
  MACROS=on
else
  MACROS=none
fi
case $MACROS in
  on)
    echo "==> Keyboard access for macros (./scripts/install.sh --no-macros removes it)"
    echo "    Every program you run can read the keyboards while it is installed."
    put 0644 data/70-legion-control.rules "$UDEV_RULE"
    start_keyboard_access ;;
  off)
    echo "==> Macros: no keyboard access (./scripts/install.sh --macros sets it up)"
    if [[ -e $UDEV_RULE ]]; then
      unput "$UDEV_RULE"
      echo "    The rule was removed."
      end_keyboard_access
    fi ;;
  none)
    echo "==> Macros: keyboard access is not set up (./scripts/install.sh --macros sets it up)" ;;
esac

if (( MODULE_MODEL )); then
  if (( WITH_SENSORS )); then
    echo "==> Sensors module not needed on this model: the kernel module has its sensors"
  fi
  # An earlier installation's, from before this machine type got the kernel module.
  if [[ -x /usr/sbin/legion-control-sensors ]]; then
    echo "==> Removing the sensors module: the kernel module has its sensors now"
    sudo /usr/sbin/legion-control-sensors disable --purge --quiet || true
    for f in "/usr/src/$SENSORS_DKMS"-*/* /usr/share/legion-control/sensors-module.sh \
      /usr/sbin/legion-control-sensors; do
      [[ -e $f ]] || continue
      unput "$f"
    done
    for dir in "/usr/src/$SENSORS_DKMS"-* /usr/share/legion-control; do
      [[ -d $dir ]] || continue
      sudo rmdir --ignore-fail-on-non-empty "$dir" || true
    done
  fi
else
  echo "==> Sensors module (read-only, experimental)"
  SENSORS_VER=$(sed -n 's/^PACKAGE_VERSION="\(.*\)"/\1/p' kernel/sensors/dkms.conf)
  SRC=/usr/src/$SENSORS_DKMS-$SENSORS_VER
  SENSORS_FILES=(legion_control_sensors.c lcs_index.c lcs_index.h lcs_known.h Makefile dkms.conf)
  if (( NO_KERNEL )) && [[ -d /var/lib/dkms/$SENSORS_DKMS ]]; then
    # A new source would need a new build.
    echo "    DKMS keeps the module as it is (--no-kernel)"
  else
    # An older version's source, with its builds.
    for dir in "/usr/src/$SENSORS_DKMS"-*; do
      [[ -e $dir && $dir != "$SRC" ]] || continue
      sudo dkms remove "$SENSORS_DKMS/${dir#"/usr/src/$SENSORS_DKMS-"}" --all >/dev/null 2>&1 || true
      for f in "$dir"/*; do unput "$f"; done
      sudo rm -rf "$dir"
    done
    # DKMS does not build a version it has built already, so it forgets one whose source changed.
    for f in "${SENSORS_FILES[@]}"; do
      cmp -s "kernel/sensors/$f" "$SRC/$f" && continue
      sudo dkms remove "$SENSORS_DKMS/$SENSORS_VER" --all >/dev/null 2>&1 || true
      break
    done
    for f in "${SENSORS_FILES[@]}"; do put 0644 "kernel/sensors/$f" "$SRC/$f"; done
  fi
  put 0644 scripts/sensors-module.sh /usr/share/legion-control/sensors-module.sh
  put 0755 packaging/deb/legion-control-sensors /usr/sbin/legion-control-sensors
  # Neither holds back the rest of the installation: the command says what is wrong. Its 2 is only
  # a Secure Boot key that waits for a restart.
  if (( WITH_SENSORS )); then
    sudo /usr/sbin/legion-control-sensors enable || true
  elif sensors_opted_in; then
    if (( !NO_KERNEL )); then sudo /usr/sbin/legion-control-sensors upgrade || true; fi
  else
    echo "    It is off (sudo legion-control-sensors enable turns it on)"
  fi
fi

echo "==> Checking the service over D-Bus"
busctl --system call $BUS /io/github/legioncontrol/Daemon io.github.legioncontrol.Daemon1 GetCapabilities \
  | head -c 400; echo

echo
echo "Done. Uninstall: ./scripts/uninstall.sh"
# The app runs once per session and stays in the tray, so starting it again only shows the old one.
# (--refresh-rate-service is the user unit, restarted above.)
if pgrep -u "$USER" -x -a legion-control | grep -v -e --refresh-rate-service >/dev/null; then
  echo "Legion Control is still running the old version: choose Quit in its tray menu, then start" \
       "it again."
else
  echo "Start \"Legion Control\" from the app menu, or run: legion-control"
fi
