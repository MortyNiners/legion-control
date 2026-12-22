#!/usr/bin/env bash
# Removes what ./scripts/install.sh installed (paths recorded in the manifest) and the DKMS modules.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=keyboard-access.sh
source scripts/keyboard-access.sh
# shellcheck source=package.sh
source scripts/package.sh
# shellcheck source=sensors-module.sh
source scripts/sensors-module.sh
MANIFEST=/var/lib/legion-control/installed-files
KVER_PKG=legion-control-wmi
KVER_VER=$(sed -n 's/^PACKAGE_VERSION="\(.*\)"/\1/p' kernel/dkms.conf)

[[ $EUID -ne 0 ]] || { echo "Run as your normal user (the script calls sudo itself)."; exit 1; }
# The package's files, units and kernel module are the package's to remove.
if package_installed; then
  echo "Legion Control is installed as a package (legion-control), not by ./scripts/install.sh."
  echo "Remove it with: $(package_remove_command)"
  if ! pacman_package; then
    echo "(sudo apt purge legion-control also removes the service's stored settings)"
  fi
  exit 1
fi
# Removed but not purged: the units' links and the service's settings are still the package's.
# Removing them here would leave the units disabled when it is installed again.
if package_not_purged; then
  echo "The package legion-control was removed, but not purged. Purge it first (an installation"
  echo "from the source code keeps its units and settings):"
  echo "  sudo apt purge legion-control"
  echo "then run this script again."
  exit 1
fi
sudo -v

# "Adaptive refresh rate" of this user (the link is in ~/.config/systemd/user).
systemctl --user disable --now legion-control-refresh-rate.service 2>/dev/null || true
# Hybrid-Auto's lock service first: stopping it unlocks the NVIDIA GPU.
sudo systemctl disable --now legion-control-gpu-auto.service 2>/dev/null || true
# The GPU start-up helper before the rest, so no later boot runs it (stopping it runs nothing). What
# it wrote in /run (a driver block, if iGPU only was applied to this boot) goes with the next restart.
sudo systemctl disable --now legion-control-gpu-boot.service 2>/dev/null || true
sudo systemctl disable legion-control-power-modes.service 2>/dev/null || true
sudo systemctl stop legion-controld.service 2>/dev/null || true
# The sensors module, with the command that turned it on: before its files go.
if [[ -x /usr/sbin/legion-control-sensors ]]; then
  sudo /usr/sbin/legion-control-sensors disable --purge --quiet || true
fi
# Keyboard access of macros (installed only with ./scripts/install.sh --macros).
HAD_MACROS=0
if [[ -e /usr/lib/udev/rules.d/70-legion-control.rules ]]; then HAD_MACROS=1; fi
HAD_MANIFEST=0
if sudo test -f "$MANIFEST"; then
  HAD_MANIFEST=1
  while IFS= read -r f; do
    case "$f" in
      /usr/libexec/legion-controld|/usr/lib/systemd/system/legion-controld.service|\
      /usr/lib/systemd/system/legion-control-gpu-boot.service|\
      /usr/lib/systemd/system/legion-control-gpu-auto.service|\
      /usr/lib/systemd/system/legion-control-power-modes.service|\
      /usr/lib/systemd/user/legion-control-refresh-rate.service|\
      /usr/lib/systemd/system/gpu-manager.service.d/50-legion-control-igpu-only.conf|\
      /usr/lib/systemd/system/nvidia-powerd.service.d/50-legion-control-igpu-only.conf|\
      /usr/share/dbus-1/system-services/io.github.legioncontrol.*|/usr/share/dbus-1/system.d/io.github.legioncontrol.*|\
      /usr/share/polkit-1/actions/io.github.legioncontrol.*|/usr/local/bin/legion-control|\
      /usr/local/share/applications/io.github.legioncontrol.*|/usr/local/share/icons/hicolor/*/apps/io.github.legioncontrol.*|\
      /usr/local/share/metainfo/io.github.legioncontrol.*|\
      /usr/sbin/legion-control-sensors|/usr/share/legion-control/sensors-module.sh|\
      "/usr/src/$SENSORS_DKMS-"*/*|\
      /usr/lib/udev/rules.d/70-legion-control.rules)
        sudo rm -f -- "$f" && echo "removed $f"
        # A drop-in directory of another package's unit goes too, unless something else uses it.
        [[ $f != */*.service.d/* ]] || sudo rmdir --ignore-fail-on-non-empty "$(dirname "$f")" || true
        # So do the folders that only the sensors module's files were in.
        case "$f" in
          /usr/share/legion-control/*|"/usr/src/$SENSORS_DKMS-"*)
            sudo rmdir --ignore-fail-on-non-empty "$(dirname "$f")" || true ;;
        esac ;;
      *) echo "skipping unexpected manifest entry: $f" ;;
    esac
  done < <(sudo cat "$MANIFEST")
  sudo rm -rf /var/lib/legion-control
fi
# Settings of the service (custom limits, fan curve, GPU overclock, GPU modes, modes per charger).
sudo rm -rf /var/lib/legion-controld /run/legion-controld
if (( HAD_MACROS )) && [[ ! -e /usr/lib/udev/rules.d/70-legion-control.rules ]]; then
  echo "Keyboard access for macros:"
  end_keyboard_access
else
  sudo udevadm control --reload 2>/dev/null || true
fi
sudo systemctl daemon-reload
systemctl --user daemon-reload 2>/dev/null || true
sudo busctl call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig >/dev/null || true

sudo modprobe -r legion_control_wmi 2>/dev/null || true
# This version and any older one an earlier installation left with DKMS.
for dir in /usr/src/$KVER_PKG-*; do
  [[ -e $dir/dkms.conf || $dir == "/usr/src/$KVER_PKG-$KVER_VER" ]] || continue
  sudo dkms remove "$KVER_PKG/${dir#/usr/src/$KVER_PKG-}" --all 2>/dev/null || true
  sudo rm -rf "$dir"
done
sudo gtk-update-icon-cache -q -t -f /usr/local/share/icons/hicolor 2>/dev/null || true
if (( HAD_MANIFEST )); then
  echo "Legion Control removed."
else
  echo "There is no list of installed files ($MANIFEST):"
  echo "only the units, the service's settings and the kernel module were removed,"
  echo "where there were any."
  # What the package's preinst looks for. Not the package's: this script stops while it is there.
  for f in /usr/local/bin/legion-control /usr/libexec/legion-controld; do
    if [[ -e $f || -L $f ]]; then
      echo "$f stays: no list of installed files names it."
      echo "If it is a copy of Legion Control, delete it:"
      echo "  sudo rm $f"
    fi
  done
fi
if (( HAD_MACROS )); then
  echo "Restart the laptop to end the keyboard access of macros given so far."
fi
