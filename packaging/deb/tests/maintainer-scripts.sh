#!/usr/bin/env bash
# Runs the Debian package's maintainer scripts and its keyboard-access command as dpkg would call
# them, on a pretend system, and checks what they do. Nothing is installed: each step runs in a
# bubblewrap sandbox (bwrap; no root needed) in which
#   - /usr is the system's, read-only, with the package's files laid over it while the package is
#     "installed" (from unpacking on, until its removal), and no Legion Control installed from
#     the source code (/usr/local, the service in /usr/libexec and the udev rule are hidden);
#   - /var/lib, /var/log, /run, /etc/systemd/system, /etc/udev, /usr/lib/modules and /sys are
#     folders of the scenario that last from step to step (so is /usr/local, should the scenario
#     make one). /sys has only the loaded modules, the EFI variables and a made-up DMI; the only
#     kernel with headers is the running one, unless the scenario says otherwise. None of these
#     has to exist on the system: the test also runs in a container without udev, kernel headers
#     or EFI;
#   - dkms, modprobe, systemctl, deb-systemd-invoke, udevadm, busctl, dpkg-query and sudo are
#     stubs that write each call to a log (deb-systemd-helper is the real one, logged), and DKMS's
#     real /usr/lib/dkms/common.postinst drives the dkms stub.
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
if [[ $1 == -r ]]; then rmdir "/sys/module/$2" 2>/dev/null || true; exit 0; fi
if [[ -n ${STUB_MODPROBE_FAIL:-} ]]; then
  echo "modprobe: ERROR: could not insert '\''$1'\'': $STUB_MODPROBE_FAIL" >&2; exit 1
fi
mkdir -p "/sys/module/$1"'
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
stub dpkg-query 'echo -n "${STUB_PACKAGE_STATUS:-not-installed}"'

# ---- the sandbox -----------------------------------------------------------------------------
K=$(uname -r)
# Laid over the system's /usr: the folders that the sandbox mounts something on, which a container
# may not have (nothing can be made in a read-only /usr).
mkdir -p "$WORK/points"/{lib/modules,lib/udev/rules.d,libexec,local}
# /etc, entry by entry, for the same reason: the system's, but with the scenario's /etc/udev.
ETC=(--tmpfs /etc)
for entry in /etc/*; do
  if [[ $entry == /etc/udev ]]; then
    continue
  elif [[ -L $entry ]]; then
    ETC+=(--symlink "$(readlink "$entry")" "$entry")
  else
    ETC+=(--ro-bind "$entry" "$entry")
  fi
done

# begin NAME MACHINE_TYPE SECURE_BOOT(0/1/-) [VAR=VALUE...]: a new scenario. The variables go to
# every step (the stubs read them).
begin() {
  RUN=$WORK/runs/$1
  S=$RUN/state
  mkdir -p "$RUN/dmi" "$S"/{var-lib,var-log,run/systemd/system,run/dbus,etc-systemd,etc-udev,modules,efivars}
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
    --bind "$S/modules" /sys/module --bind "$S/efivars" /sys/firmware/efi/efivars \
    --ro-bind "$RUN/dmi" /sys/class/dmi/id \
    --ro-bind "$WORK/control" /tmp/t/control --ro-bind "$WORK/stubs" /tmp/t/stubs \
    --ro-bind "$REPO" /tmp/t/repo --bind "$RUN" /tmp/t/run \
    --clearenv --setenv PATH /tmp/t/stubs:/usr/sbin:/usr/bin:/sbin:/bin \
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

echo
echo "$PASSED of $TOTAL checks passed (logs in $WORK/runs)"
[[ $PASSED == "$TOTAL" ]]
