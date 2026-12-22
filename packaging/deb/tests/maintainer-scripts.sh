#!/usr/bin/env bash
# Runs the Debian package's maintainer scripts, its keyboard-access command and its sensors command
# as dpkg and the user would call them, on a pretend system, and checks what they do. Nothing is
# installed: each step runs in a bubblewrap sandbox (bwrap; no root needed) in which
#   - /usr is the system's, read-only, with the package's files laid over it while the package is
#     "installed" (from unpacking on, until its removal), and no Legion Control installed from
#     the source code (/usr/local, the service in /usr/libexec and the udev rule are hidden);
#   - /var/lib, /var/log, /run, /etc/systemd/system, /etc/udev, /etc/modules-load.d,
#     /usr/lib/modules and /sys are folders of the scenario that last from step to step (so is
#     /usr/local, should the scenario make one). /sys has only the loaded modules, the sensors
#     module's status, the EFI variables and a made-up DMI; the only kernel with headers is the
#     running one, unless the scenario says otherwise. None of these has to exist on the system:
#     the test also runs in a container without udev, kernel headers or EFI;
#   - dkms, modprobe, systemctl, deb-systemd-invoke, udevadm, busctl, dpkg-query and sudo are
#     stubs that write each call to a log (deb-systemd-helper is the real one, logged), and DKMS's
#     real /usr/lib/dkms/common.postinst drives the dkms stub. uname -r gives the scenario's
#     STUB_KERNEL, if it has one.
#
#   packaging/deb/tests/maintainer-scripts.sh PACKAGE.deb [WORK_DIR]
#
# WORK_DIR (default: a folder next to the package) keeps the unpacked package, the stubs, and per
# scenario its folders, the output and the calls. Prints "ok"/"FAIL" lines and "N of M checks
# passed".
set -euo pipefail

DEB=$(realpath "${1:?usage: maintainer-scripts.sh PACKAGE.deb [WORK_DIR]}")
WORK=$(realpath -m "${2:-$(dirname "$DEB")/maintainer-scripts}")
REPO=$(realpath "$(dirname "$0")/../../..")
command -v bwrap >/dev/null || { echo "needs bwrap (bubblewrap)"; exit 2; }

rm -rf "$WORK"
mkdir -p "$WORK/root" "$WORK/stubs" "$WORK/runs"
dpkg-deb -x "$DEB" "$WORK/root"
dpkg-deb -e "$DEB" "$WORK/control"
DKMS_VERSION=$(sed -n 's/^PACKAGE_VERSION="\(.*\)"/\1/p' "$WORK/root"/usr/src/legion-control-wmi-*/dkms.conf)
VERSION=$(sed -n 's/^Version: //p' "$WORK/control/control")

# ---- stubs -----------------------------------------------------------------------------------
stub() { # stub NAME BODY: logs "NAME ARGS" to $CALLS, then runs BODY
  printf '#!/bin/bash\necho "%s $*" >> "$CALLS"\n%s\n' "$1" "$2" >"$WORK/stubs/$1"
  chmod 0755 "$WORK/stubs/$1"
}
# DKMS keeps a state per kernel: /var/lib/dkms/NAME/VERSION/KERNEL/{built,installed}. As DKMS
# does, a build leaves its log in the build folder if it fails, and the next build removes it.
stub dkms '
action=$1; shift
# In a file of its own: whether this call may ask questions (a Secure Boot key).
echo "$action ${DEBIAN_FRONTEND:-asks}" >>"$CALLS-frontend"
name= version= kernel=
while (( $# )); do
  case $1 in -m) name=$2; shift ;; -v) version=$2; shift ;; -k) kernel=$2; shift ;; esac
  shift
done
dir=/var/lib/dkms/$name/$version
case $action in
  add) mkdir -p "$dir"; ln -sfn "/usr/src/$name-$version" "$dir/source" ;;
  build)
    rm -rf "$dir/build"
    if [[ -n ${STUB_DKMS_BUILD_FAIL:-} || " ${STUB_DKMS_BUILD_FAIL_KERNELS:-} " == *" $kernel "* ]]; then
      mkdir -p "$dir/build"
      printf "DKMS (dkms-3.2.2) make.log for %s/%s for kernel %s (x86_64)\nmake: *** failed\n" \
        "$name" "$version" "$kernel" >"$dir/build/make.log"
      echo "Error! Bad return status for module build on kernel: $kernel (x86_64)" >&2
      echo "Consult $dir/build/make.log for more information." >&2; exit 10
    fi
    mkdir -p "$dir/$kernel"; touch "$dir/$kernel/built" ;;
  install) touch "$dir/$kernel/installed" ;;
  remove) rm -rf "$dir" ;;
  status)
    [[ -d $dir ]] || exit 0
    found=
    for k in "$dir"/*/; do
      k=$(basename "$k"); [[ $k == source ]] && continue
      [[ -z $kernel || $k == "$kernel" ]] || continue
      if [[ -e $dir/$k/installed ]]; then echo "$name/$version, $k, x86_64: installed"; found=1
      elif [[ -e $dir/$k/built ]]; then echo "$name/$version, $k, x86_64: built"; found=1; fi
    done
    [[ -n $found || -n $kernel ]] || echo "$name/$version: added" ;;
esac
exit 0'
stub modprobe '
if [[ $1 == -r ]]; then
  if [[ -n ${STUB_MODPROBE_IN_USE:-} || -e /sys/module/$2/initstate ]]; then echo "modprobe: FATAL: Module $2 is in use." >&2; exit 1; fi
  rmdir "/sys/module/$2" 2>/dev/null || true
  if [[ $2 == legion_control_sensors ]]; then rm -f "$SENSORS/status"; fi
  exit 0
fi
if [[ $1 == legion_control_sensors && -e /etc/modules-load.d/legion-control-sensors.conf ]]; then
  echo "the next start would load it too" >>"$CALLS-modprobe"
fi
# As a module that crashes while it is loaded: the kernel kills modprobe, and keeps the module half
# loaded.
if [[ -n ${STUB_MODPROBE_CRASH:-} ]]; then
  mkdir -p "/sys/module/$1"; echo coming >"/sys/module/$1/initstate"
  kill -KILL $$
fi
if [[ -n ${STUB_MODPROBE_FAIL:-} ]]; then
  echo "modprobe: ERROR: could not insert '\''$1'\'': $STUB_MODPROBE_FAIL" >&2; exit 1
fi
mkdir -p "/sys/module/$1"
# The sensors module says what it finds in the firmware.
if [[ $1 == legion_control_sensors ]]; then
  printf "g0-sensors-a NO_GUID\ng1-sensors-a %s\ng2-fan-d WDG_MAP\n" "${STUB_SENSORS_CODE:-OK}" \
    >"$SENSORS/status"
fi'
stub systemctl '
# Offline work on unit files (deb-systemd-helper enables with "systemctl --root=/ preset").
if [[ $* == *--root=* ]]; then exec /usr/bin/systemctl "$@"; fi
if [[ $* == *"list-units user@*.service"* ]]; then
  echo "  user@1000.service loaded active running User Manager for UID 1000"
fi
exit 0'
stub deb-systemd-invoke '
if [[ -n ${STUB_GPU_AUTO_FAILS:-} && $* == "try-restart legion-control-gpu-auto.service" ]]; then
  echo "Job for legion-control-gpu-auto.service failed." >&2; exit 1
fi
exit 0'
stub deb-systemd-helper 'exec /usr/bin/deb-systemd-helper "$@"'
stub udevadm 'exit 0'
stub busctl 'exit 0'
stub sudo 'exit 1'
# Not for a module the scenario says is in use (the kernel refuses it).
stub rmmod 'exit 1'
stub dpkg-query 'echo -n "${STUB_PACKAGE_STATUS:-not-installed}"'
# Not logged: every script asks it.
# shellcheck disable=SC2016 # for the stub to expand
printf '#!/bin/bash\nif [[ $* == -r && -n ${STUB_KERNEL:-} ]]; then echo "$STUB_KERNEL"; exit; fi
exec /usr/bin/uname "$@"\n' >"$WORK/stubs/uname"
chmod 0755 "$WORK/stubs/uname"

# What a user has of them without /usr/sbin in the PATH, where Debian has dkms.
mkdir -p "$WORK/stubs-user"
cp "$WORK/stubs/uname" "$WORK/stubs-user/"

# ---- the sandbox -----------------------------------------------------------------------------
K=$(uname -r)
# Laid over the system's /usr: the folders that the sandbox mounts something on, which a container
# may not have (nothing can be made in a read-only /usr).
mkdir -p "$WORK/points"/{lib/modules,lib/udev/rules.d,libexec,local}
# /etc, entry by entry, for the same reason: the system's, but with the scenario's /etc/udev and
# /etc/modules-load.d.
ETC=(--tmpfs /etc)
for entry in /etc/*; do
  if [[ $entry == /etc/udev || $entry == /etc/modules-load.d ]]; then
    continue
  elif [[ -L $entry ]]; then
    ETC+=(--symlink "$(readlink "$entry")" "$entry")
  else
    ETC+=(--ro-bind "$entry" "$entry")
  fi
done

# begin NAME MACHINE_TYPE SECURE_BOOT(0/1/-) [VAR=VALUE...]: a new scenario. The variables go to
# every step (the stubs read them). BINDS is more for bwrap, in the steps after it is set.
begin() {
  RUN=$WORK/runs/$1
  S=$RUN/state
  mkdir -p "$RUN/dmi" "$S"/{var-lib,var-log,run/systemd/system,run/dbus,etc-systemd,etc-udev,etc-modules-load,modules,efivars,sensors}
  kernels "$K"
  : >"$RUN/calls"
  : >"$RUN/out"
  echo LENOVO >"$RUN/dmi/sys_vendor"
  echo "$2" >"$RUN/dmi/product_name"
  if [[ $3 != - ]]; then
    printf '\x06\x00\x00\x00\x0'"$3" >"$S/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c"
  fi
  # The system bus is there (a socket; its path may be too long to bind other than relative).
  python3 -I -c 'import os, socket, sys; os.chdir(sys.argv[1]); socket.socket(socket.AF_UNIX).bind("system_bus_socket")' \
    "$S/run/dbus"
  shift 3
  ENV=()
  for kv in "$@"; do ENV+=(--setenv "${kv%%=*}" "${kv#*=}"); done
  BINDS=()
  INSTALLED=0
  echo "---- $(basename "$RUN")"
}

# step [--user] COMMAND ARGS...: COMMAND is a maintainer script (preinst, postinst, prerm, postrm)
# or a command, run as root (as the user with --user) in the sandbox. A scenario's own copy of a
# maintainer script in $RUN/control goes before the package's. The output and the exit status go
# to $RUN/out, the stubs' calls and the step to $RUN/calls.
step() {
  local shown="$*" as=(--uid 0 --gid 0)
  if [[ $1 == --user ]]; then
    as=()
    shift
  fi
  local usr=(--overlay-src /usr --overlay-src "$WORK/points")
  if ((INSTALLED)); then usr+=(--overlay-src "$WORK/root/usr"); fi
  usr+=(--ro-overlay /usr)
  # Without what an installation from the source code put in /usr/libexec and the udev rules
  # (the package has its service in /usr/libexec).
  local hidden=(--tmpfs /usr/libexec --tmpfs /usr/lib/udev/rules.d)
  local entry
  for entry in /usr/libexec/* /usr/lib/udev/rules.d/*; do
    [[ -e $entry ]] || continue
    case $entry in
      /usr/libexec/legion-controld | /usr/lib/udev/rules.d/70-legion-control.rules) ;;
      *) hidden+=(--ro-bind "$entry" "$entry") ;;
    esac
  done
  # Nor the source of the sensors module that the system has.
  for entry in /usr/src/legion-control-sensors-*; do
    if [[ -d $entry && ! -d $WORK/root$entry ]]; then hidden+=(--tmpfs "$entry"); fi
  done
  if ((INSTALLED)); then
    hidden+=(--ro-bind "$WORK/root/usr/libexec/legion-controld" /usr/libexec/legion-controld)
  fi
  local local_=(--tmpfs /usr/local)
  if [[ -d $S/usr-local ]]; then local_=(--bind "$S/usr-local" /usr/local); fi
  local command=("$@") script=()
  if [[ -x $RUN/control/$1 ]]; then
    command=("/tmp/t/run/control/$1" "${@:2}")
  elif [[ -x $WORK/control/$1 ]]; then
    command=("/tmp/t/control/$1" "${@:2}")
  fi
  if [[ -x $RUN/control/$1 || -x $WORK/control/$1 ]]; then
    # What dpkg tells a maintainer script (deb-systemd-helper refuses to run without it).
    script=(--setenv DPKG_MAINTSCRIPT_PACKAGE legion-control --setenv DPKG_MAINTSCRIPT_NAME "$1"
      --setenv DPKG_MAINTSCRIPT_ARCH amd64 --setenv DPKG_ROOT "")
  fi
  echo "### $shown" | tee -a "$RUN/calls" >>"$RUN/out"
  local status=0
  bwrap --unshare-all --die-with-parent "${as[@]}" \
    --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp \
    "${usr[@]}" "${local_[@]}" "${hidden[@]}" "${ETC[@]}" --tmpfs /sys \
    --bind "$S/lib-modules" /usr/lib/modules \
    --bind "$S/var-lib" /var/lib --bind "$S/var-log" /var/log --bind "$S/run" /run \
    --bind "$S/etc-systemd" /etc/systemd/system --bind "$S/etc-udev" /etc/udev/rules.d \
    --bind "$S/etc-modules-load" /etc/modules-load.d \
    --bind "$S/sensors" /sys/devices/platform/legion_control_sensors \
    --bind "$S/modules" /sys/module --bind "$S/efivars" /sys/firmware/efi/efivars \
    --ro-bind "$RUN/dmi" /sys/class/dmi/id \
    --ro-bind "$WORK/control" /tmp/t/control --ro-bind "$WORK/stubs" /tmp/t/stubs \
    --ro-bind "$WORK/stubs-user" /tmp/t/stubs-user "${BINDS[@]}" \
    --ro-bind "$REPO" /tmp/t/repo --bind "$RUN" /tmp/t/run \
    --clearenv --setenv PATH /tmp/t/stubs:/usr/sbin:/usr/bin:/sbin:/bin \
    --setenv SENSORS /sys/devices/platform/legion_control_sensors \
    --setenv CALLS /tmp/t/run/calls --setenv HOME /tmp --setenv LANG C.UTF-8 "${ENV[@]}" "${script[@]}" \
    "${command[@]}" >>"$RUN/out" 2>&1 || status=$?
  echo "### exit $status" | tee -a "$RUN/calls" >>"$RUN/out"
}
unpack() { INSTALLED=1; }        # dpkg puts the files in place
kernels() { # kernels KERNEL...: the scenario's /lib/modules has these too, each with headers
  local kernel
  for kernel in "$@"; do mkdir -p "$S/lib-modules/$kernel/build/include"; done
}
unpacked_away() { INSTALLED=0; } # dpkg removes them

# ---- checks ----------------------------------------------------------------------------------
PASSED=0
TOTAL=0
check() { # check DESCRIPTION COMMAND...
  TOTAL=$((TOTAL + 1))
  if "${@:2}"; then
    PASSED=$((PASSED + 1))
    echo "ok   $1"
  else
    echo "FAIL $1"
  fi
}
called() { grep -qxF -- "$1" "$RUN/calls"; }
not_called() { ! grep -q -- "$1" "$RUN/calls"; }
said() { grep -qF -- "$1" "$RUN/out"; }
not_said() { ! grep -qF -- "$1" "$RUN/out"; }
# The exit status of the first step that is exactly "### STEP" in the output.
ended() { # ended STEP STATUS
  awk -v step="### $1" '$0 == step { on = 1; next } on && /^### exit/ { print; exit }' \
    "$RUN/out" | grep -qxF "### exit $2"
}
# Whether the first step that is exactly "### STEP" made the call.
step_called() { # step_called STEP CALL
  awk -v step="### $1" '$0 == step { on = 1; next } on && /^### exit/ { exit } on' "$RUN/calls" |
    grep -qxF -- "$2"
}
step_called_like() { # step_called_like STEP PATTERN
  awk -v step="### $1" '$0 == step { on = 1; next } on && /^### exit/ { exit } on' "$RUN/calls" |
    grep -q -- "$2"
}
exists() { [[ -e $S/$1 || -L $S/$1 ]]; }
missing() { ! exists "$1"; }

N=legion-control-wmi
RULE_LINK=etc-udev/70-legion-control.rules

# 1. The 82RG without Secure Boot: install, keyboard access, upgrade, remove, purge.
begin 82rg-lifecycle 82RG 0
step preinst install
unpack
step postinst configure ''
step legion-control-keyboard-access status
step legion-control-keyboard-access enable
step legion-control-keyboard-access enable
check "install: no development installation, so preinst goes on" ended "preinst install" 0
check "install: DKMS adds the source" called "dkms add -m $N -v $DKMS_VERSION"
check "  builds it for the running kernel" called "dkms build -m $N -v $DKMS_VERSION -k $K"
check "  and installs it" called "dkms install -m $N -v $DKMS_VERSION -k $K"
check "install: the module is loaded" called "modprobe legion_control_wmi"
check "  and it says so" said "Kernel module legion_control_wmi: built and loaded."
check "install: the power-modes unit is enabled" \
  called "deb-systemd-helper enable legion-control-power-modes.service"
check "  the GPU start-up helper" called "deb-systemd-helper enable legion-control-gpu-boot.service"
check "  Hybrid-Auto's lock service" called "deb-systemd-helper enable legion-control-gpu-auto.service"
check "  linked: power modes and Hybrid-Auto by graphical.target, the helper by sysinit.target" \
  test -L "$S/etc-systemd/graphical.target.wants/legion-control-power-modes.service" -a \
  -L "$S/etc-systemd/graphical.target.wants/legion-control-gpu-auto.service" -a \
  -L "$S/etc-systemd/sysinit.target.wants/legion-control-gpu-boot.service"
check "install: systemd reloads" called "systemctl --system daemon-reload"
check "  the service restarts if it runs" called "deb-systemd-invoke try-restart legion-controld.service"
check "  so does Hybrid-Auto's lock service" called "deb-systemd-invoke try-restart legion-control-gpu-auto.service"
check "install: the users' refresh-rate units are reloaded" \
  called "systemctl --user --machine=1000@ try-restart legion-control-refresh-rate.service"
check "install: D-Bus reloads its configuration" \
  called "busctl call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig"
check "install: says how to start it, and that macros are off" said "Macros need keyboard access, which is off"
check "install: udev is left alone (no keyboard access)" \
  bash -c "! grep -q udevadm <(awk '/^### postinst/,/^### exit/' '$RUN/calls')"
check "keyboard access: not set up at first" said "Keyboard access for macros is not set up."
check "keyboard access: enable links the rule" \
  test "$(readlink "$S/$RULE_LINK")" = /usr/share/legion-control/70-legion-control.rules
check "  and has udev apply it" \
  called "udevadm trigger --subsystem-match=input --property-match=ID_INPUT_KEYBOARD=1"
check "  a second time it says it is set up" said "Keyboard access for macros is already set up."

step preinst upgrade "$VERSION"
step prerm upgrade "$VERSION"
step postinst configure "$VERSION"
check "upgrade: preinst goes on over the package's own files" ended "preinst upgrade $VERSION" 0
check "upgrade: the old version leaves DKMS" \
  step_called "prerm upgrade $VERSION" "dkms remove -m $N -v $DKMS_VERSION --all"
check "  the loaded module is replaced" \
  step_called "postinst configure $VERSION" "modprobe -r legion_control_wmi"
check "  udev reads the rule of the new version" \
  step_called "postinst configure $VERSION" "udevadm control --reload"
check "  the units' state is kept (an administrator's disable would stay)" \
  step_called "postinst configure $VERSION" "deb-systemd-helper --quiet was-enabled legion-control-gpu-boot.service"
check "  the first-install message only once" \
  test "$(grep -c 'Legion Control is installed. Start it' "$RUN/out")" = 1
check "  keyboard access stays" test -L "$S/$RULE_LINK"

mkdir -p "$S/var-lib/legion-controld" && touch "$S/var-lib/legion-controld/gpu-boot.json"
step prerm remove
unpacked_away
step postrm remove
check "remove: keyboard access ends (udev processes the devices again)" \
  step_called "prerm remove" "udevadm trigger --action=change --subsystem-match=input --property-match=ID_INPUT_KEYBOARD=1"
check "  the link of the rule is gone" missing "$RULE_LINK"
check "remove: Hybrid-Auto's lock stops first" \
  bash -c "grep 'deb-systemd-invoke stop' '$RUN/calls' | head -n 1 | grep -q gpu-auto"
check "  then the GPU start-up helper and the service" \
  step_called "prerm remove" "deb-systemd-invoke stop legion-control-gpu-boot.service legion-control-power-modes.service legion-controld.service"
check "  and the users' refresh-rate units" \
  step_called "prerm remove" "systemctl --user --machine=1000@ stop legion-control-refresh-rate.service"
check "  the module is unloaded" step_called "prerm remove" "modprobe -r legion_control_wmi"
check "  and leaves DKMS" step_called "prerm remove" "dkms remove -m $N -v $DKMS_VERSION --all"
check "remove: systemd and D-Bus reload" \
  step_called "postrm remove" "busctl call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig"
check "remove: the service's settings stay until purge" exists var-lib/legion-controld/gpu-boot.json
check "  and it says so" said "settings stay in /var/lib/legion-controld."
check "  the units are masked (as dh_installsystemd does)" \
  test "$(readlink "$S/etc-systemd/legion-control-gpu-boot.service")" = /dev/null -a \
  "$(readlink "$S/etc-systemd/legion-control-gpu-auto.service")" = /dev/null -a \
  "$(readlink "$S/etc-systemd/legion-control-power-modes.service")" = /dev/null
check "  their links stay for a reinstallation" \
  test -L "$S/etc-systemd/sysinit.target.wants/legion-control-gpu-boot.service"
check "  no iGPU-only note in a Hybrid start" not_said "runs as iGPU only"

# Installed again over what the removal left (dpkg gives the version removed, as for an upgrade).
step preinst install "$VERSION" "$VERSION"
unpack
step postinst configure "$VERSION"
check "reinstall: the masks are gone" \
  bash -c "! find '$S/etc-systemd' -lname /dev/null | grep -q ."
check "  the units are enabled again" \
  test -L "$S/etc-systemd/graphical.target.wants/legion-control-power-modes.service" -a \
  -L "$S/etc-systemd/graphical.target.wants/legion-control-gpu-auto.service" -a \
  -L "$S/etc-systemd/sysinit.target.wants/legion-control-gpu-boot.service"
check "  it says how to start it, and that macros are off (again)" \
  test "$(grep -c 'Macros need keyboard access, which is off' "$RUN/out")" = 2

step prerm remove
unpacked_away
step postrm remove
mkdir -p "$S/run/legion-control-gpu-boot" "$S/var-log/legion-control"
touch "$S/run/legion-control-gpu-boot/status.json" "$S/var-log/legion-control/dkms-$K.log"
step postrm purge
check "purge: the units' state is forgotten" \
  called "deb-systemd-helper purge legion-control-power-modes.service legion-control-gpu-boot.service legion-control-gpu-auto.service"
check "  so are their links and masks" bash -c "! find '$S/etc-systemd' -name 'legion-control*' | grep -q ."
check "  and the service's settings" missing var-lib/legion-controld
check "  and it says so" said "The service's settings in /var/lib/legion-controld are removed."
check "  the GPU start-up helper's state of this boot" missing run/legion-control-gpu-boot
check "  the logs of failed builds" missing var-log/legion-control
check "every step ended with 0" bash -c "! grep '^### exit' '$RUN/calls' | grep -qv 'exit 0'"

# 1a. Removed and purged without the service ever started, in an iGPU-only start.
begin 82rg-remove-unused 82RG 0
unpack
step postinst configure ''
step prerm remove
unpacked_away
mkdir -p "$S/run/modprobe.d" && touch "$S/run/modprobe.d/legion-control-igpu-only.conf"
step postrm remove
step postrm purge
check "remove without settings: no word of them" not_said "settings stay"
check "  nor at the purge" not_said "are removed."
check "  says the iGPU-only start stays so until the next" \
  said "This start runs as iGPU only: the NVIDIA GPU stays off until the next start."
check "  the driver block of this start stays" exists run/modprobe.d/legion-control-igpu-only.conf
check "  every step ended with 0" bash -c "! grep '^### exit' '$RUN/calls' | grep -qv 'exit 0'"

# 1b. Removed, then installed from the source code (install.sh refuses that now; an installation
#     made all the same): purging the package keeps its links and the service's settings.
begin 82rg-source-after-remove 82RG 0
unpack
step postinst configure ''
mkdir -p "$S/var-lib/legion-controld" && touch "$S/var-lib/legion-controld/gpu-boot.json"
step prerm remove
unpacked_away
step postrm remove
# install.sh: its list of files, and "systemctl enable" links the units at the same paths.
mkdir -p "$S/var-lib/legion-control"
echo /usr/libexec/legion-controld >"$S/var-lib/legion-control/installed-files"
mkdir -p "$S/etc-systemd/multi-user.target.wants"
ln -s /usr/lib/systemd/system/other.service "$S/etc-systemd/multi-user.target.wants/other.service"
check "purge after a source install: the package's state was there" \
  exists var-lib/systemd/deb-systemd-helper-enabled/legion-control-power-modes.service.dsh-also
step postrm purge
check "  and is forgotten" \
  missing var-lib/systemd/deb-systemd-helper-enabled/legion-control-power-modes.service.dsh-also
check "  the links stay" test -L "$S/etc-systemd/graphical.target.wants/legion-control-power-modes.service" -a \
  -L "$S/etc-systemd/graphical.target.wants/legion-control-gpu-auto.service" -a \
  -L "$S/etc-systemd/sysinit.target.wants/legion-control-gpu-boot.service"
check "  pointing where they did" \
  test "$(readlink "$S/etc-systemd/sysinit.target.wants/legion-control-gpu-boot.service")" = \
  /usr/lib/systemd/system/legion-control-gpu-boot.service
check "  another unit's link is left alone" test -L "$S/etc-systemd/multi-user.target.wants/other.service"
check "  the removal's masks are gone, not put back" bash -c "! find '$S/etc-systemd' -lname /dev/null | grep -q ."
check "  so are the service's settings" exists var-lib/legion-controld/gpu-boot.json
check "  and it says so" said "Legion Control is also installed from its source code"
check "  every step ended with 0" bash -c "! grep '^### exit' '$RUN/calls' | grep -qv 'exit 0'"

# 2. Secure Boot on, the key made but not enrolled: the module does not load, the install goes on.
begin 82rg-secure-boot 82RG 1 "STUB_MODPROBE_FAIL=Key was rejected by service"
mkdir -p "$S/var-lib/shim-signed/mok" && echo cert >"$S/var-lib/shim-signed/mok/MOK.der"
unpack
step postinst configure ''
check "Secure Boot: modprobe was tried" called "modprobe legion_control_wmi"
check "  its error is shown" said "Key was rejected by service"
check "  says what to run" said "sudo update-secureboot-policy --enroll-key"
check "  and what the blue screen asks" said "Choose \"Enroll MOK\", \"Continue\", \"Yes\", type"
check "  the units are enabled all the same" called "deb-systemd-helper enable legion-control-gpu-auto.service"
check "  postinst ends with 0" ended "postinst configure " 0

# 3. Secure Boot on, a key waits for the next start (DKMS just asked for its password).
begin 82rg-key-pending 82RG 1 "STUB_MODPROBE_FAIL=Key was rejected by service"
touch "$S/efivars/MokNew-605dab50-e046-4300-abb6-3dd810dd8b23"
mkdir -p "$S/var-lib/shim-signed/mok" && echo cert >"$S/var-lib/shim-signed/mok/MOK.der"
unpack
step postinst configure ''
check "key waiting for the next start: says to restart and enroll it" said "A key waits to be enrolled. Restart the laptop"
check "  no command to enroll it again" not_said "update-secureboot-policy --enroll-key"
check "  postinst ends with 0" ended "postinst configure " 0

# 4. Debian's DKMS key, not enrolled.
begin 82rg-debian-key 82RG 1 "STUB_MODPROBE_FAIL=Key was rejected by service"
mkdir -p "$S/var-lib/dkms" && echo cert >"$S/var-lib/dkms/mok.pub"
unpack
step postinst configure ''
check "Debian's key: says to import it with mokutil" said "sudo mokutil --import /var/lib/dkms/mok.pub"

# 4a. Secure Boot on and no key of DKMS: the module is not signed.
begin 82rg-no-key 82RG 1 "STUB_MODPROBE_FAIL=Key was rejected by service"
unpack
step postinst configure ''
check "no key: says so" said "No key of DKMS was found"
check "  and how to make one and build again" \
  said "sudo apt install shim-signed && sudo dpkg-reconfigure legion-control"

# 4b. Secure Boot on and a key, but modprobe fails for another reason: no word of the key.
begin 82rg-other-load-error 82RG 1 "STUB_MODPROBE_FAIL=No such device"
mkdir -p "$S/var-lib/shim-signed/mok" && echo cert >"$S/var-lib/shim-signed/mok/MOK.der"
unpack
step postinst configure ''
check "another load error under Secure Boot: its error is shown" said "No such device"
check "  nothing about enrolling the key" not_said "not enrolled"
check "  nor about Secure Boot" not_said "Secure Boot is on"
check "  says it loads once the cause is gone, and where to look" \
  said "Once its cause is gone it loads by itself at the next start"
check "  postinst ends with 0" ended "postinst configure " 0
begin 82rg-load-error 82RG 0 "STUB_MODPROBE_FAIL=Invalid argument"
unpack
step postinst configure ''
check "load error without Secure Boot: no promise that it loads \"again\"" not_said "loaded again"
check "  says what the System page tells" said "says under \"Kernel module\" what keeps it away."

# 5. DKMS cannot build it: the installation goes on and says why.
begin 82rg-build-fails 82RG 0 STUB_DKMS_BUILD_FAIL=1
unpack
step postinst configure ''
check "build fails: the running kernel gets a try of its own" called "dkms build -m $N -v $DKMS_VERSION -k $K"
check "  says DKMS could not build it, with its log" said "  /var/log/legion-control/dkms-$K.log"
check "  which is kept" grep -q "for kernel $K " "$S/var-log/legion-control/dkms-$K.log"
check "  nothing is loaded" not_called "modprobe legion_control_wmi"
check "  the units are enabled all the same" called "deb-systemd-helper enable legion-control-power-modes.service"
check "  postinst ends with 0" ended "postinst configure " 0
begin 82rg-no-headers 82RG 0
rm -r "$S/lib-modules/$K/build"
unpack
step postinst configure ''
check "no headers: nothing is built" not_called "dkms build"
check "  says which headers to install" said "sudo apt install linux-headers-$K"
check "  and to restart the service after loading the module by hand" \
  said "sudo modprobe legion_control_wmi && sudo systemctl restart legion-controld"
check "  nothing is loaded" not_called "modprobe legion_control_wmi"
check "  postinst ends with 0" ended "postinst configure " 0

# An older kernel the module does not build for stops DKMS's common.postinst (oldest first): the
# running kernel and a newer one that waits for the next start are built all the same.
OLD=6.17.0-5-generic
NEW=99.0.0-1-generic
begin 82rg-old-kernel-fails 82RG 0 "STUB_DKMS_BUILD_FAIL_KERNELS=$OLD"
kernels "$OLD" "$NEW"
unpack
step postinst configure ''
check "old kernel fails: it was tried" called "dkms build -m $N -v $DKMS_VERSION -k $OLD"
check "  once (DKMS's run stopped at it)" \
  test "$(grep -cxF "dkms build -m $N -v $DKMS_VERSION -k $OLD" "$RUN/calls")" = 1
check "  the running kernel is built and installed" called "dkms install -m $N -v $DKMS_VERSION -k $K"
check "  so is the newer one" called "dkms install -m $N -v $DKMS_VERSION -k $NEW"
check "  the module is loaded" said "Kernel module legion_control_wmi: built and loaded."
check "  says which kernel it failed for" said "DKMS could not build it for Linux $OLD."
check "  with its log, kept after the later builds removed DKMS's" \
  bash -c "grep -qxF '  /var/log/legion-control/dkms-$OLD.log' '$RUN/out' &&
    grep -q 'for kernel $OLD ' '$S/var-log/legion-control/dkms-$OLD.log' &&
    [[ ! -e '$S/var-lib/dkms/$N/$DKMS_VERSION/build' ]]"
check "  no other log" bash -c "! grep -q 'build/make.log$' <(sed -n '/could not build it for Linux/,\$p' '$RUN/out')"
check "  and how to try again" said "sudo dkms install $N/$DKMS_VERSION -k $OLD"
check "  not that the running kernel is missing it" not_said "not built for the running kernel"
check "  postinst ends with 0" ended "postinst configure " 0
begin 82rg-running-kernel-fails 82RG 0 "STUB_DKMS_BUILD_FAIL_KERNELS=$OLD $K"
kernels "$OLD" "$NEW"
unpack
step postinst configure ''
check "old and running kernel fail: the newer one is built all the same" \
  called "dkms install -m $N -v $DKMS_VERSION -k $NEW"
check "  both are named" said "DKMS could not build it for Linux $OLD, $K."
check "  to try again with one of them" said "sudo dkms install $N/$DKMS_VERSION -k <one of those kernels>"
check "  the running kernel misses it" said "not built for the running kernel, Linux $K."
check "  the log of each, once" \
  test "$(grep -cxF "  /var/log/legion-control/dkms-$OLD.log" "$RUN/out")" = 1 -a \
  "$(grep -cxF "  /var/log/legion-control/dkms-$K.log" "$RUN/out")" = 1
check "  each is kept" exists "var-log/legion-control/dkms-$K.log"
check "  nothing is loaded" not_called "modprobe legion_control_wmi"
check "  postinst ends with 0" ended "postinst configure " 0
ENV=() # the builds work now
step postinst configure "$VERSION"
check "  a configuration that builds for every kernel forgets the logs" missing var-log/legion-control

# 6. Hybrid-Auto's lock service fails to restart: a warning, not a failure.
begin 82rg-gpu-auto-fails 82RG 0 STUB_GPU_AUTO_FAILS=1
unpack
step postinst configure ''
check "lock service fails: warned" said "Warning: Hybrid-Auto's lock service did not start"
check "  postinst ends with 0" ended "postinst configure " 0

# 7. Another model: no DKMS, no GPU units.
begin other-model 83KY -
unpack
step postinst configure ''
check "other model: says the module is not needed" said "Kernel module legion_control_wmi: not needed on this model."
check "  DKMS is not used" not_called "dkms"
check "  the power-modes unit is enabled" called "deb-systemd-helper enable legion-control-power-modes.service"
check "  the GPU units are not" not_called "enable legion-control-gpu"
check "  postinst ends with 0" ended "postinst configure " 0

# 7a. A machine type whose owner tested the GPU modes without the kernel module (the support list
#     has none in this version, so a copy of the postinst names one): no DKMS, the GPU units.
begin gpu-only 8ZZZ 0
mkdir -p "$RUN/control"
sed 's/^GPU_MACHINE_TYPES="82RG"$/GPU_MACHINE_TYPES="82RG 8ZZZ"/' "$WORK/control/postinst" \
  >"$RUN/control/postinst"
chmod 0755 "$RUN/control/postinst"
check "gpu only: the copy of the postinst names the machine type" \
  grep -qxF 'GPU_MACHINE_TYPES="82RG 8ZZZ"' "$RUN/control/postinst"
step preinst install
unpack
step postinst configure ''
check "gpu only: says the module is not needed" said "Kernel module legion_control_wmi: not needed on this model."
check "  DKMS is not used" not_called "dkms"
check "  the power-modes unit is enabled" called "deb-systemd-helper enable legion-control-power-modes.service"
check "  the GPU start-up helper" called "deb-systemd-helper enable legion-control-gpu-boot.service"
check "  Hybrid-Auto's lock service" called "deb-systemd-helper enable legion-control-gpu-auto.service"
check "  linked: power modes and Hybrid-Auto by graphical.target, the helper by sysinit.target" \
  test -L "$S/etc-systemd/graphical.target.wants/legion-control-power-modes.service" -a \
  -L "$S/etc-systemd/graphical.target.wants/legion-control-gpu-auto.service" -a \
  -L "$S/etc-systemd/sysinit.target.wants/legion-control-gpu-boot.service"
check "  Hybrid-Auto's lock service restarts if it runs" \
  called "deb-systemd-invoke try-restart legion-control-gpu-auto.service"
check "  no word that GPU modes are not used" not_said "GPU modes are not used on this model"
step preinst upgrade "$VERSION"
step prerm upgrade "$VERSION"
step postinst configure "$VERSION"
check "gpu only, upgrade: the units' state is kept" \
  step_called "postinst configure $VERSION" "deb-systemd-helper --quiet was-enabled legion-control-gpu-boot.service"
check "  still enabled" \
  test -L "$S/etc-systemd/graphical.target.wants/legion-control-gpu-auto.service" -a \
  -L "$S/etc-systemd/sysinit.target.wants/legion-control-gpu-boot.service"
check "  DKMS still builds nothing" bash -c "! grep -qE '^dkms (add|build|install)' '$RUN/calls'"
check "  no module is loaded" not_called "modprobe legion_control_wmi"
check "  every step ended with 0" bash -c "! grep '^### exit' '$RUN/calls' | grep -qv 'exit 0'"

# 8. An installation from the source code (./scripts/install.sh) is there: the package refuses.
begin dev-install 82RG 0
mkdir -p "$S/var-lib/legion-control"
echo /usr/local/bin/legion-control >"$S/var-lib/legion-control/installed-files"
step preinst install
step preinst upgrade "$VERSION"
check "development install: refused on install (its list of files)" ended "preinst install" 1
check "  and on upgrade" ended "preinst upgrade $VERSION" 1
check "  says what to do" said "./scripts/uninstall.sh"
# uninstall.sh refuses while the package is installed or not purged; the purge keeps what
# install.sh set up.
check "  on upgrade: to purge the package, then run uninstall.sh" \
  bash -c "sed -n '/^### preinst upgrade/,\$p' '$RUN/out' | grep -qxF '  sudo apt purge legion-control'"
check "  not on install" bash -c "! sed -n '/^### preinst upgrade/q;p' '$RUN/out' | grep -q 'apt purge'"
check "  no line wider than 80 columns" bash -c "! awk 'length > 80' '$RUN/out' | grep -q ."
check "  nothing else ran" bash -c "! grep -qv '^###' '$RUN/calls'"
rm -r "$S/var-lib/legion-control"
: >"$RUN/out"
unpack # as if install.sh had put only the service there
step preinst install
check "  refused with only the service in /usr/libexec" said "found /usr/libexec/legion-controld"
check "  which no list names: says how to delete it" said "  sudo rm /usr/libexec/legion-controld"
: >"$RUN/out"
step preinst upgrade "$VERSION"
check "  an upgrade over the package's own service goes on" ended "preinst upgrade $VERSION" 0
unpacked_away
mkdir -p "$S/usr-local/bin" && echo '#!/bin/sh' >"$S/usr-local/bin/legion-control"
step preinst install
check "  refused with only the app in /usr/local" said "found /usr/local/bin/legion-control"
check "  says how to delete it" said "  sudo rm /usr/local/bin/legion-control"
check "  still no line wider than 80 columns" bash -c "! awk 'length > 80' '$RUN/out' | grep -q ."

# 9. The keyboard-access command's refusals.
begin keyboard-refusals 82RG 0
unpack
step legion-control-keyboard-access frobnicate
echo '# mine' >"$S/$RULE_LINK"
step legion-control-keyboard-access enable
step legion-control-keyboard-access disable
step --user legion-control-keyboard-access status
step --user legion-control-keyboard-access disable
check "keyboard access: an unknown action is refused (2)" ended "legion-control-keyboard-access frobnicate" 2
check "  a rule that is not the package's is left alone" \
  test "$(grep -c "is not Legion Control's: left as it is." "$RUN/out")" = 2
check "  and stays" grep -qxF "# mine" "$S/$RULE_LINK"
check "  nothing was done with udev" not_called "udevadm"
check "as the user: status works" said "Keyboard access for macros is not set up."
check "  disable says to use sudo" said "Run it as root: sudo legion-control-keyboard-access disable"
check "  and fails" ended "--user legion-control-keyboard-access disable" 1

# 10. scripts/install.sh and uninstall.sh stop while the package is installed (dpkg-query), and
#     while it is removed but not purged.
begin scripts-installed 82RG 0 STUB_PACKAGE_STATUS=installed
step --user bash /tmp/t/repo/scripts/install.sh --no-kernel
step --user bash /tmp/t/repo/scripts/uninstall.sh
check "install.sh stops while the package is installed" said "Legion Control is installed as a package (legion-control). Remove it first:"
check "  uninstall.sh too" said "Remove it with: sudo apt remove legion-control"
check "  neither asked for sudo" not_called "sudo"
begin scripts-config-files 82RG 0 STUB_PACKAGE_STATUS=config-files
step --user bash /tmp/t/repo/scripts/uninstall.sh
check "removed but not purged: uninstall.sh stops (it would disable the package's units)" \
  ended "--user bash /tmp/t/repo/scripts/uninstall.sh" 1
check "  says to purge it first" said "  sudo apt purge legion-control"
check "  without asking for sudo" not_called "sudo"
begin scripts-purged 82RG 0 STUB_PACKAGE_STATUS=not-installed
step --user bash /tmp/t/repo/scripts/uninstall.sh
check "with the package purged, uninstall.sh goes on to sudo" called "sudo -v"
begin scripts-not-purged 82RG 0 STUB_PACKAGE_STATUS=config-files
step --user bash /tmp/t/repo/scripts/install.sh --no-kernel
check "removed but not purged: install.sh stops" ended "--user bash /tmp/t/repo/scripts/install.sh --no-kernel" 1
check "  says to purge it first" said "  sudo apt purge legion-control"
check "  without asking for sudo" not_called "sudo"

# 11. The sensors module of other models, an opt-in (legion-control-sensors), on a kernel it is for
#     whatever this computer runs. DKMS has nothing of it until "enable".
SN=legion-control-sensors
SM=legion_control_sensors
SV=$(sed -n 's/^PACKAGE_VERSION="\(.*\)"/\1/p' "$WORK/root/usr/src/$SN"-*/dkms.conf)
SK=7.0.0-1-generic
OPT_IN=etc-modules-load/legion-control-sensors.conf
# A version after the first one with the sensors module, and the last one without it: the package
# that is tested may have the number of either.
NEXT=0.2.0~beta9-1
BEFORE=0.2.0~beta4-1
SB_REFUSED="Key was rejected by service"
# begin_sensors NAME MACHINE_TYPE SECURE_BOOT [VAR=VALUE...]: the package is installed.
begin_sensors() {
  begin "$1" "$2" "$3" "STUB_KERNEL=$SK" "${@:4}"
  kernels "$SK"
  unpack
}
opted_in() { grep -qxF "$SM" "$S/$OPT_IN" 2>/dev/null; }
opted_out() { missing "$OPT_IN"; }
# The call came this many times, in all the steps so far.
times() { test "$(grep -cxF -- "$2" "$RUN/calls")" = "$1"; } # times N CALL
# No modprobe of it so far while the file was there that would load it at the next start too.
file_after_load() { [[ ! -e $RUN/calls-modprobe ]]; }
last_ended() { test "$(grep '^### exit' "$RUN/out" | tail -n 1)" = "### exit $1"; }
no_sensors_calls() { not_called "legion[-_]control[-_]sensors -\|$SM"; }

begin_sensors sensors-lifecycle 83DH 0
kernels "$OLD" "$NEW"
step postinst configure ''
check "sensors module: the installation builds nothing of it" not_called "dkms"
check "  loads nothing" not_called "modprobe"
check "  and leaves it off" opted_out
step --user legion-control-sensors status
check "  status, as the user: off, not built, not loaded" \
  bash -c "grep -qxF 'Turned on: no' '$RUN/out' && grep -qxF 'Built for Linux $SK: no' '$RUN/out' &&
    grep -qxF 'Loaded: no' '$RUN/out'"
step legion-control-sensors enable
check "sensors enable: DKMS adds the source" called "dkms add -m $SN -v $SV"
check "  builds it for the running kernel" called "dkms build -m $SN -v $SV -k $SK"
check "  and installs it" called "dkms install -m $SN -v $SV -k $SK"
check "  for a newer kernel too, which may be the next to start" \
  called "dkms install -m $SN -v $SV -k $NEW"
check "  not for one before Linux 7.0" not_called "$OLD"
check "  the module is loaded" called "modprobe $SM"
check "  now and at each start: the file is written" opted_in
check "  for everybody to read" test "$(stat -c %a "$S/$OPT_IN")" = 644
check "  with the command that made it" grep -q 'legion-control-sensors enable' "$S/$OPT_IN"
check "  and nothing beside it" test "$(ls "$S/etc-modules-load")" = legion-control-sensors.conf
check "  only once the module is loaded: after a crash the next start is without it" file_after_load
check "  shows what the module finds in the firmware" said "  g1-sensors-a OK"
check "  and how to turn it off" said "To turn it off: sudo legion-control-sensors disable"
check "  no word of showing nothing" not_said "No line says OK"
check "  ends with 0" ended "legion-control-sensors enable" 0
check "  the full kernel module is left alone" not_called "legion[-_]control[-_]wmi"
step --user legion-control-sensors status
check "  status, as the user: on, built and loaded" \
  bash -c "grep -qF 'Turned on: yes' '$RUN/out' && grep -qF 'Built for Linux $SK: yes' '$RUN/out' &&
    grep -qxF 'Loaded: yes' '$RUN/out'"
step legion-control-sensors enable
check "  a second time it says that it is on" said "The sensors module is already on and loaded."
BINDS=(--ro-bind "$WORK/stubs/dkms" /usr/sbin/dkms)
: >"$RUN/out"
step --user env PATH=/tmp/t/stubs-user:/usr/bin:/bin /usr/sbin/legion-control-sensors status
check "  status, as a user without /usr/sbin in the PATH: built all the same" \
  said "Built for Linux $SK: yes"
BINDS=()
check "  and builds and loads nothing again" \
  bash -c "[[ \$(grep -cxF 'dkms build -m $SN -v $SV -k $SK' '$RUN/calls') == 1 &&
    \$(grep -cxF 'modprobe $SM' '$RUN/calls') == 1 ]]"

step preinst upgrade "$VERSION"
step prerm upgrade "$NEXT"
check "sensors module, upgrade: the old version leaves DKMS" \
  step_called "prerm upgrade $NEXT" "dkms remove -m $SN -v $SV --all"
check "  it stays turned on" opted_in
check "  DKMS could ask about a key in enable" grep -qx "build asks" "$RUN/calls-frontend"
: >"$RUN/calls-frontend"
step postinst configure "$VERSION"
check "  the new version is built" \
  step_called "postinst configure $VERSION" "dkms install -m $SN -v $SV -k $SK"
check "  for the newer kernel too" \
  step_called "postinst configure $VERSION" "dkms install -m $SN -v $SV -k $NEW"
check "  and replaces the loaded one" \
  bash -c "awk '/^### postinst configure $VERSION/,/^### exit/' '$RUN/calls' | grep '^modprobe' |
    tr '\n' , | grep -qxF 'modprobe -r $SM,modprobe $SM,'"
check "  and it says so" said "The sensors module is built and loaded."
check "  it stays turned on for the next start" opted_in
check "  written again only once the module is loaded" file_after_load
check "  DKMS is told to ask nothing" \
  bash -c "grep -qx 'build noninteractive' '$RUN/calls-frontend' && ! grep -q asks '$RUN/calls-frontend'"

step prerm remove
check "sensors module, remove: unloaded" step_called "prerm remove" "modprobe -r $SM"
check "  DKMS forgets it" step_called "prerm remove" "dkms remove -m $SN -v $SV --all"
check "  with its builds" missing "var-lib/dkms/$SN/$SV"
check "  it is turned off" opted_out
unpacked_away
step postrm remove
step postrm purge
check "  every step ended with 0" bash -c "! grep '^### exit' '$RUN/calls' | grep -qv 'exit 0'"

# 11a. Turned off again, with and without DKMS's part.
begin_sensors sensors-disable 83DH 0
step legion-control-sensors enable
step legion-control-sensors disable
check "sensors disable: the module is unloaded" called "modprobe -r $SM"
check "  the file is gone" opted_out
check "  DKMS keeps the build" not_called "dkms remove"
check "  and it says how to end that" said "  sudo legion-control-sensors disable --purge"
check "  ends with 0" ended "legion-control-sensors disable" 0
step prerm upgrade "$NEXT"
step postinst configure "$VERSION"
check "  an upgrade then takes it from DKMS" \
  step_called "prerm upgrade $NEXT" "dkms remove -m $SN -v $SV --all"
check "  and does not build it again" times 1 "dkms build -m $SN -v $SV -k $SK"
step legion-control-sensors disable
check "  off already: says so" said "The sensors module is not turned on."
step legion-control-sensors enable
step legion-control-sensors disable --purge
check "sensors disable --purge: DKMS forgets it" \
  step_called "legion-control-sensors disable --purge" "dkms remove -m $SN -v $SV --all"
check "  the file is gone" opted_out
check "  ends with 0" ended "legion-control-sensors disable --purge" 0

# As the package's downgrade to a version that knows nothing of the module.
begin_sensors sensors-downgrade 83DH 0
step legion-control-sensors enable
mkdir -p "$S/var-log/legion-control" && touch "$S/var-log/legion-control/dkms-sensors-$SK.log"
step prerm upgrade "$BEFORE"
check "downgrade to a version without the sensors module: the file is gone" opted_out
check "  the module is unloaded" step_called "prerm upgrade $BEFORE" "modprobe -r $SM"
check "  DKMS forgets it" missing "var-lib/dkms/$SN/$SV"
check "  the log of a failed build goes too" missing var-log/legion-control
check "  prerm ends with 0" ended "prerm upgrade $BEFORE" 0

# 11b. Refused: nothing is built, nothing is written.
for refused in "82rg 82RG" "82rg-longer 82RGX" "not-lenovo 83DH" "old-kernel 83DH" "lll 83DH"; do
  read -r why type <<<"$refused"
  begin_sensors "sensors-refused-$why" "$type" 0
  case $why in
    82rg*) text="Not needed on this model" ;;
    not-lenovo) echo ASUS >"$RUN/dmi/sys_vendor"; text="This is not a Lenovo laptop" ;;
    old-kernel) ENV+=(--setenv STUB_KERNEL "$OLD"); kernels "$OLD"; text="needs Linux 7.0 or newer; this is Linux $OLD." ;;
    lll) mkdir -p "$S/modules/legion_laptop"; text="LenovoLegionLinux's module (legion_laptop) is loaded" ;;
  esac
  step legion-control-sensors enable
  check "sensors enable refused ($why): says why" said "$text"
  check "  ends with 1" ended "legion-control-sensors enable" 1
  check "  DKMS builds nothing" not_called "dkms"
  check "  nothing is loaded" not_called "modprobe"
  check "  nothing is written" opted_out
done

# 11c. Nothing of it on the tested laptop, from the installation to the purge.
begin sensors-nothing-on-82rg 82RG 0
step preinst install
unpack
step postinst configure ''
step prerm upgrade "$NEXT"
step postinst configure "$VERSION"
step prerm upgrade "$BEFORE"
step postinst configure "$VERSION"
step prerm remove
unpacked_away
step postrm remove
step postrm purge
check "82RG: no step does anything about the sensors module" no_sensors_calls
check "  nor says a word of it" bash -c "! grep -qi 'sensors module\|$SN' '$RUN/out'"

# 11d. A file of that name that somebody else made.
begin_sensors sensors-foreign-file 83DH 0
echo "# mine" >"$S/$OPT_IN"
step legion-control-sensors enable
step legion-control-sensors disable
step --user legion-control-sensors status
check "sensors module, a file that is not ours: enable refuses" ended "legion-control-sensors enable" 1
check "  disable ends with 1" ended "legion-control-sensors disable" 1
check "  both say why" test "$(grep -c "is not Legion Control's: left as it is." "$RUN/out")" = 2
check "  status says it too" said "(/etc/modules-load.d/legion-control-sensors.conf is not Legion Control's)"
step postinst configure "$VERSION"
step prerm remove
unpacked_away
step postrm remove
step postrm purge
check "  nothing is built or loaded, in an upgrade neither" bash -c "! grep -q '^dkms [^s]\|^modprobe $SM' '$RUN/calls'"
check "  the file outlives the package" grep -qxF "# mine" "$S/$OPT_IN"

# 11e. Secure Boot on. The certificate has bytes that a text tool would stumble over.
certificate() { printf '\x30\x82\x0a\x00\x05\n%s\xff\x00\n' "$1"; } # certificate NAME
enroll() { # enroll NAME: shim's list has another key, then this one
  { printf '\x06\x00\x00\x00'; certificate other; printf 'owner'; certificate "$1"; } \
    >"$S/efivars/MokListRT-605dab50-e046-4300-abb6-3dd810dd8b23"
}
begin_sensors sensors-secure-boot 83DH 1
mkdir -p "$S/var-lib/shim-signed/mok" && certificate ubuntu >"$S/var-lib/shim-signed/mok/MOK.der"
enroll another
step legion-control-sensors enable
check "sensors enable, Secure Boot, key not enrolled: ends with 2" ended "legion-control-sensors enable" 2
check "  says what to run" said "  sudo update-secureboot-policy --enroll-key"
check "  and what the blue screen asks" said "Choose \"Enroll MOK\", \"Continue\", \"Yes\", type that"
check "  the module is built" called "dkms install -m $SN -v $SV -k $SK"
check "  the file is written, for after the restart" opted_in
check "  and it says that enable need not run again" said "there is no need to run this again."
check "  the module is not loaded" not_called "modprobe"
step --user legion-control-sensors status
check "  status says the same" test "$(grep -c 'sudo update-secureboot-policy --enroll-key' "$RUN/out")" = 2
enroll ubuntu
step legion-control-sensors enable
check "  with the key enrolled it is loaded" called "modprobe $SM"
check "  which ends with 0" last_ended 0
begin_sensors sensors-key-waits 83DH 1
mkdir -p "$S/var-lib/shim-signed/mok" && certificate ubuntu >"$S/var-lib/shim-signed/mok/MOK.der"
touch "$S/efivars/MokNew-605dab50-e046-4300-abb6-3dd810dd8b23"
step legion-control-sensors enable
check "sensors enable, a key waits for the next start: ends with 2" ended "legion-control-sensors enable" 2
check "  says to restart" said "A key waits to be enrolled. Restart the laptop"
check "  no command to enroll it again" not_said "--enroll-key"
check "  the file is written" opted_in
check "  the module is not loaded" not_called "modprobe"
mkdir -p "$S/modules" && enroll ubuntu
step legion-control-sensors enable
check "  when it is another key that waits, and DKMS's is enrolled: loaded" called "modprobe $SM"
check "  which ends with 0" last_ended 0
begin_sensors sensors-debian-key 83DH 1
mkdir -p "$S/var-lib/dkms" && certificate debian >"$S/var-lib/dkms/mok.pub"
step legion-control-sensors enable
check "sensors enable, Debian's key: ends with 2" ended "legion-control-sensors enable" 2
check "  says to import it with mokutil" said "  sudo mokutil --import /var/lib/dkms/mok.pub"
check "  only says that the key is not in the list: the kernel may accept it all the same" \
  said "That key is not in the list of enrolled keys. Unless your kernel accepts it"
check "  and how to load the module then" said "  sudo modprobe $SM"
begin_sensors sensors-no-key 83DH 1 "STUB_MODPROBE_FAIL=$SB_REFUSED"
step legion-control-sensors enable
check "sensors enable, no key of DKMS: the kernel decides" called "modprobe $SM"
check "  says how to make one and build again" \
  bash -c "grep -qxF '  sudo apt install shim-signed' '$RUN/out' &&
    grep -qxF '  sudo legion-control-sensors disable --purge' '$RUN/out'"
check "  ends with 1" ended "legion-control-sensors enable" 1

# 11f. It cannot be built: nothing is turned on.
begin_sensors sensors-build-fails 83DH 0 STUB_DKMS_BUILD_FAIL=1
step legion-control-sensors enable
check "sensors enable, the build fails: ends with 1" ended "legion-control-sensors enable" 1
check "  no file is written" opted_out
check "  nothing is loaded" not_called "modprobe"
check "  names the log" said "/var/log/legion-control/dkms-sensors-$SK.log"
check "  which is kept" grep -q "for kernel $SK " "$S/var-log/legion-control/dkms-sensors-$SK.log"
check "  DKMS forgets it, so no new kernel tries it again" called "dkms remove -m $SN -v $SV --all"
step prerm remove
unpacked_away
step postrm remove
step postrm purge
check "  the purge removes the log" missing var-log/legion-control
begin_sensors sensors-log-purge 83DH 0 STUB_DKMS_BUILD_FAIL=1
step legion-control-sensors enable
touch "$S/var-log/legion-control/dkms-$SK.log"
step legion-control-sensors disable
check "sensors disable keeps the log of a failed build" exists "var-log/legion-control/dkms-sensors-$SK.log"
step legion-control-sensors disable --purge
check "  with --purge it goes" missing "var-log/legion-control/dkms-sensors-$SK.log"
check "  but not the full module's" exists "var-log/legion-control/dkms-$SK.log"
begin_sensors sensors-second-build-fails 83DH 0
step legion-control-sensors enable
kernels 7.0.0-2-generic
ENV+=(--setenv STUB_KERNEL 7.0.0-2-generic --setenv STUB_DKMS_BUILD_FAIL 1)
step legion-control-sensors enable
check "sensors enable while it is on, the build for a new kernel fails: ends with 1" last_ended 1
check "  DKMS keeps the module" not_called "dkms remove"
check "  it stays turned on" opted_in
check "  and nothing says that it is not" not_said "It was not turned on."
begin_sensors sensors-no-headers 83DH 0
rm -r "$S/lib-modules/$SK/build"
step legion-control-sensors enable
check "sensors enable without headers: ends with 1" ended "legion-control-sensors enable" 1
check "  says which to install" said "sudo apt install linux-headers-$SK"
check "  DKMS is told nothing" not_called "dkms \(add\|build\|install\)"
check "  no file is written" opted_out
begin_sensors sensors-other-kernel-fails 83DH 0 "STUB_DKMS_BUILD_FAIL_KERNELS=$NEW"
kernels "$NEW"
step legion-control-sensors enable
check "sensors enable, another kernel fails: says which" said "could not build the module for Linux $NEW"
check "  the running one has it" called "modprobe $SM"
check "  ends with 0" ended "legion-control-sensors enable" 0

# 11g. Built, but the kernel does not load it; loaded, but on another firmware.
begin_sensors sensors-load-fails 83DH 0 "STUB_MODPROBE_FAIL=Invalid argument"
step legion-control-sensors enable
check "sensors enable, modprobe fails: ends with 1" ended "legion-control-sensors enable" 1
check "  shows its error" said "Invalid argument"
check "  the file stays" opted_in
check "  and it names the command that turns it off" said "To turn it off: sudo legion-control-sensors disable"
check "  nothing about a key" not_said "key"
check "  it is written after modprobe" file_after_load
begin_sensors sensors-crash 83DH 0 STUB_MODPROBE_CRASH=1
step legion-control-sensors enable
check "sensors enable, the module crashes: ends with 1" ended "legion-control-sensors enable" 1
check "  the next start is without it" opted_out
check "  and it was never otherwise" file_after_load
check "  says so, and to restart and report it" \
  bash -c "grep -qF 'crashed while the kernel loaded it. It is turned off' '$RUN/out' &&
    grep -qF 'Restart the laptop now.' '$RUN/out' && grep -qxF '  journalctl -k -b -1' '$RUN/out'"
step legion-control-sensors enable
check "  again before the restart: refused" last_ended 1
check "  says to restart first" said "crashed while the kernel loaded it: restart the laptop first."
check "  nothing turned it on" opted_out
check "  nor loaded it again" times 1 "modprobe $SM"
step --user legion-control-sensors status
check "  status says it too" said "Loaded: no (it crashed while the kernel loaded it; restart the laptop)"
check "  the next start is without it, so neither names the command for that" not_said "Turn it off before"
# At the laptop's start, after a restart that enrolled the key, the file is there already.
begin_sensors sensors-crash-at-start 83DH 0
step legion-control-sensors enable
echo coming >"$S/modules/$SM/initstate"
step legion-control-sensors enable
check "sensors module crashed at the start: enable is refused" last_ended 1
check "  nothing is loaded again" times 1 "modprobe $SM"
check "  says to turn it off before the restart" said "The next start loads it again. Turn it off before you restart:"
step --user legion-control-sensors status
check "  status says it too" test "$(grep -cxF '  sudo legion-control-sensors disable' "$RUN/out")" = 2
step legion-control-sensors disable
check "  disable: the next start is without it" opted_out
begin_sensors sensors-unknown-firmware 83DH 0 STUB_SENSORS_CODE=DIGEST
step legion-control-sensors enable
check "sensors enable, another firmware: shows what the module says" said "  g1-sensors-a DIGEST"
check "  and that it shows nothing here" said "No line says OK: on this firmware it shows nothing."
check "  and how to turn it off" said "To turn it off: sudo legion-control-sensors disable"
check "  ends with 0" ended "legion-control-sensors enable" 0

# 11h. Upgrades where something is in the way: they go on.
begin_sensors sensors-upgrade-fails 83DH 0
step legion-control-sensors enable
step prerm upgrade "$NEXT"
ENV+=(--setenv STUB_DKMS_BUILD_FAIL 1)
step postinst configure "$VERSION"
check "upgrade, the sensors module does not build: postinst ends with 0" ended "postinst configure $VERSION" 0
check "  says so" said "DKMS could not build the sensors module for the running kernel, Linux $SK."
check "  it stays turned on" opted_in
begin_sensors sensors-upgrade-refused 83DH 1
step legion-control-sensors enable
step prerm upgrade "$NEXT"
ENV+=(--setenv STUB_MODPROBE_FAIL "$SB_REFUSED")
step postinst configure "$VERSION"
check "upgrade, the kernel refuses the sensors module: postinst ends with 0" \
  ended "postinst configure $VERSION" 0
check "  shows its error, and where to look" \
  bash -c "grep -qF '$SB_REFUSED' '$RUN/out' && grep -qxF 'To see why: legion-control-sensors status' '$RUN/out'"
begin_sensors sensors-upgrade-old-kernel 83DH 0
kernels "$OLD"
step legion-control-sensors enable
step prerm upgrade "$NEXT"
ENV+=(--setenv STUB_KERNEL "$OLD")
step postinst configure "$VERSION"
check "upgrade while an old kernel runs: built for the new one" \
  step_called "postinst configure $VERSION" "dkms install -m $SN -v $SV -k $SK"
check "  not for the old one" not_called "dkms [^s].* -k $OLD"
check "  not loaded now" bash -c "! awk '/^### postinst/,/^### exit/' '$RUN/calls' | grep -q '^modprobe'"
check "  postinst ends with 0" ended "postinst configure $VERSION" 0
begin_sensors sensors-upgrade-crash 83DH 0
step legion-control-sensors enable
step prerm upgrade "$NEXT"
ENV+=(--setenv STUB_MODPROBE_CRASH 1)
step postinst configure "$VERSION"
check "upgrade, the new sensors module crashes: the next start is without it" opted_out
check "  already when it was loaded" file_after_load
check "  says so" said "The sensors module crashed while the kernel loaded it. It is turned off"
check "  postinst ends with 0" ended "postinst configure $VERSION" 0
# At the laptop's start this time: the file is there, and stays.
begin_sensors sensors-upgrade-crashed-before 83DH 0
step legion-control-sensors enable
echo coming >"$S/modules/$SM/initstate"
step prerm upgrade "$NEXT"
step postinst configure "$VERSION"
check "upgrade after the sensors module crashed at the start: says so, and to restart" \
  said "The sensors module crashed while the kernel loaded it: restart the laptop."
check "  and that the next start loads it again, with the command that turns it off" \
  bash -c "grep -qxF 'The next start loads it again. Turn it off before you restart:' '$RUN/out' &&
    grep -qxF '  sudo legion-control-sensors disable' '$RUN/out'"
check "  not that it is in use" not_said "The sensors module is in use"
check "  the new version is built" \
  step_called "postinst configure $VERSION" "dkms install -m $SN -v $SV -k $SK"
check "  nothing is loaded again" times 1 "modprobe $SM"
check "  it stays turned on" opted_in
check "  postinst ends with 0" ended "postinst configure $VERSION" 0
begin_sensors sensors-upgrade-lll 83DH 0
step legion-control-sensors enable
step prerm upgrade "$NEXT"
mkdir -p "$S/modules/legion_laptop"
step postinst configure "$VERSION"
check "upgrade while LenovoLegionLinux's module is loaded: built" \
  step_called "postinst configure $VERSION" "dkms install -m $SN -v $SV -k $SK"
check "  not loaded" times 1 "modprobe $SM"
check "  says why" said "The sensors module is built, but not loaded while LenovoLegionLinux's is."
check "  it stays turned on" opted_in
begin_sensors sensors-upgrade-no-headers 83DH 0
step legion-control-sensors enable
step prerm upgrade "$NEXT"
rm -r "$S/lib-modules/$SK/build"
step postinst configure "$VERSION"
check "upgrade without the running kernel's headers: says which to install" \
  said "sudo apt install linux-headers-$SK"
check "  not built for it" times 1 "dkms build -m $SN -v $SV -k $SK"
check "  it stays turned on" opted_in
check "  postinst ends with 0" ended "postinst configure $VERSION" 0
begin_sensors sensors-upgrade-now-tested 83DH 0
step legion-control-sensors enable
echo 82RG >"$RUN/dmi/product_name" # as if the new version's full module were for this model
step prerm upgrade "$NEXT"
step postinst configure "$VERSION"
check "upgrade, the model got the full kernel module: the sensors module is turned off" opted_out
check "  and unloaded" step_called "postinst configure $VERSION" "modprobe -r $SM"
check "  and not built" times 1 "dkms build -m $SN -v $SV -k $SK"
check "  says why" said "The sensors module is not needed on this model any more"

# 11i. In use: gone after the next start.
begin_sensors sensors-in-use 83DH 0
step legion-control-sensors enable
ENV+=(--setenv STUB_MODPROBE_IN_USE 1)
step legion-control-sensors disable
check "sensors disable while it is in use: the file is gone" opted_out
check "  says when the module goes" said "The sensors module is in use: it is gone after the next start."
check "  ends with 1" ended "legion-control-sensors disable" 1

# 11j. The file is still there after a removal whose prerm could not run the command.
begin_sensors sensors-left-behind 83DH 0
step legion-control-sensors enable
cp "$S/$OPT_IN" "$RUN/opt-in"
unpacked_away
step postrm remove
check "sensors module, left behind: the postrm removes the file" opted_out
# An installation from the source code has one of its own.
mkdir -p "$S/var-lib/legion-control"
echo /usr/libexec/legion-controld >"$S/var-lib/legion-control/installed-files"
cp "$RUN/opt-in" "$S/$OPT_IN"
step postrm purge
check "  not at the purge, when Legion Control is there from its source code" opted_in
rm -r "$S/var-lib/legion-control"
step postrm purge
check "  else also at the purge" opted_out

# 11k. Wrong use of the command.
begin_sensors sensors-wrong-use 83DH 0
step legion-control-sensors
step legion-control-sensors enable --purge
step legion-control-sensors disable now
step legion-control-sensors --help
step --user legion-control-sensors enable
step --user legion-control-sensors disable
check "sensors command without an action: ends with 64" ended "legion-control-sensors" 64
check "  with an option of another action" ended "legion-control-sensors enable --purge" 64
check "  with a word it does not know" ended "legion-control-sensors disable now" 64
check "  --help ends with 0" ended "legion-control-sensors --help" 0
check "  as the user, enable and disable say to use sudo" \
  bash -c "grep -qxF 'Run it as root: sudo legion-control-sensors enable' '$RUN/out' &&
    grep -qxF 'Run it as root: sudo legion-control-sensors disable' '$RUN/out'"
check "  and fail" ended "--user legion-control-sensors enable" 1
check "  nothing was called" bash -c "! grep -qv '^###' '$RUN/calls'"
check "  no line wider than 100 columns" \
  bash -c "! cat '$WORK'/runs/sensors-*/out | awk 'length > 100 && !/^Created symlink/' | grep -q ."

echo
echo "$PASSED of $TOTAL checks passed (logs in $WORK/runs)"
[[ $PASSED == "$TOTAL" ]]
