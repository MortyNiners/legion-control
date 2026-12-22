# Sourced by the command legion-control-sensors (installed as
# /usr/share/legion-control/sensors-module.sh), and by install.sh and uninstall.sh: turns the
# read-only sensors module on and off, legion_control_sensors (kernel/sensors), which shows fan
# speeds and temperatures on models the full kernel module is not for. Not a script of its own;
# needs bash. The functions that change something need root.
#
# The module is an opt-in: nothing builds or loads it until `legion-control-sensors enable`. That
# is one file, SENSORS_OPT_IN, which has systemd load the module at each start; the app sees it
# too. DKMS builds the module again for each new kernel.

# The name DKMS knows it by (kernel/sensors/dkms.conf), and the module's own.
SENSORS_DKMS=legion-control-sensors
SENSORS_MODULE=legion_control_sensors
SENSORS_OPT_IN=/etc/modules-load.d/legion-control-sensors.conf
# The first line of that file. One without it is somebody else's, and is left alone.
SENSORS_MARK="# Made by \"legion-control-sensors enable\" (Legion Control); \"disable\" removes it."
# One line for each firmware the module knows, "<id> <code>"; OK is the one it is.
SENSORS_STATUS=/sys/devices/platform/legion_control_sensors/status
# The machine types of the full kernel module, which the sensors module refuses, as it does every
# longer name that starts with one of them. A test keeps this equal to
# crates/legion-control-core/src/support.rs.
SENSORS_REFUSED_TYPES="82RG"
# The certificates DKMS signs with, and the command that enrolls each: Ubuntu's, then DKMS's own
# (Debian). A test keeps them equal to the app's (pages/system/module.rs).
SENSORS_KEYS=(
  "/var/lib/shim-signed/mok/MOK.der|sudo update-secureboot-policy --enroll-key"
  "/var/lib/dkms/mok.pub|sudo mokutil --import /var/lib/dkms/mok.pub"
)
# The log of a failed build, which DKMS forgets with the module, is kept here.
SENSORS_LOG_DIR=/var/log/legion-control

SENSORS_EFIVARS=/sys/firmware/efi/efivars
SENSORS_SHIM=605dab50-e046-4300-abb6-3dd810dd8b23

# ---- what is there ---------------------------------------------------------------------------

# The user turned it on (the file is there, and ours).
sensors_opted_in() {
  [[ -f $SENSORS_OPT_IN && ! -L $SENSORS_OPT_IN ]] && grep -qsxF -- "$SENSORS_MARK" "$SENSORS_OPT_IN"
}

# Something else has the file's name.
sensors_foreign_file() {
  [[ -e $SENSORS_OPT_IN || -L $SENSORS_OPT_IN ]] && ! sensors_opted_in
}

sensors_loaded() {
  [[ -d /sys/module/$SENSORS_MODULE ]]
}

# It crashed while the kernel loaded it: it stays like this until a restart.
sensors_crashed() {
  [[ $(cat "/sys/module/$SENSORS_MODULE/initstate" 2>/dev/null) == coming ]]
}

# LenovoLegionLinux's module is loaded.
sensors_lll_loaded() {
  [[ -d /sys/module/legion_laptop ]]
}

# The version of the module's source in /usr/src, the highest should there be several; fails if
# there is none.
sensors_version() {
  local dir versions=()
  for dir in "/usr/src/$SENSORS_DKMS"-*; do
    if [[ -f $dir/dkms.conf ]]; then versions+=("${dir#"/usr/src/$SENSORS_DKMS-"}"); fi
  done
  ((${#versions[@]})) || return 1
  printf '%s\n' "${versions[@]}" | sort -V | tail -n 1
}

sensors_lenovo() {
  [[ $(cat /sys/class/dmi/id/sys_vendor 2>/dev/null) == LENOVO ]]
}

# The laptop has the full kernel module, so this one refuses to load on it.
sensors_refused_type() {
  local product type
  product=$(cat /sys/class/dmi/id/product_name 2>/dev/null) || return 1
  for type in $SENSORS_REFUSED_TYPES; do
    if [[ $product == "$type"* ]]; then return 0; fi
  done
  return 1
}

# sensors_new_kernel KERNEL: Linux 7.0 or newer, which the module is for (BUILD_EXCLUSIVE_KERNEL
# in its dkms.conf).
sensors_new_kernel() {
  local major=${1%%.*}
  [[ $major =~ ^[0-9]+$ ]] && ((10#$major >= 7))
}

# sensors_built VERSION KERNEL: DKMS has installed the module for that kernel.
sensors_built() {
  [[ $(dkms status -m "$SENSORS_DKMS" -v "$1" -k "$2" 2>/dev/null) == *": installed"* ]]
}

# A file's bytes as text, " 30 82 05 …".
sensors_bytes() {
  od -An -v -tx1 "$1" 2>/dev/null | tr -d '\n'
}

# What Secure Boot makes of the key the module is signed with, as the app works it out
# (pages/system/module.rs), but an enrolled key is fine here also while another one waits. Prints
# one of:
#   fine            it is off, or the key is enrolled
#   waits           the key is not enrolled, and one waits to be at the next start
#   command <...>   the key is not in shim's list; the command enrolls it
#   unknown         no key of DKMS is where it keeps them
sensors_key() {
  local var=$SENSORS_EFIVARS/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c
  # The variable's byte after its 4 bytes of attributes is 1 while Secure Boot is on.
  if [[ $(od -An -tu1 -j4 -N1 "$var" 2>/dev/null | tr -d ' \n') != 1 ]]; then
    echo fine
    return 0
  fi
  local entry certificate list answer=unknown LC_ALL=C
  for entry in "${SENSORS_KEYS[@]}"; do
    if [[ ! -r ${entry%%|*} ]]; then continue; fi
    certificate=$(sensors_bytes "${entry%%|*}")
    # shim's list of enrolled keys holds each certificate as it is; a long list goes on in
    # MokListRT1 and so on.
    for list in "$SENSORS_EFIVARS"/MokListRT*-"$SENSORS_SHIM"; do
      if [[ -n $certificate && $(sensors_bytes "$list") == *"$certificate"* ]]; then
        echo fine
        return 0
      fi
    done
    answer="command ${entry#*|}"
    break
  done
  if [[ -e $SENSORS_EFIVARS/MokNew-$SENSORS_SHIM ]]; then answer=waits; fi
  echo "$answer"
}

# sensors_explain_key KEY: what to do about a key that sensors_key printed as "waits" or "command".
sensors_explain_key() {
  echo "Secure Boot is on. As a rule the module then loads only once the key that DKMS signs it with"
  echo "is enrolled in the firmware (MOK, Machine Owner Key)."
  if [[ $1 == waits ]]; then
    echo "A key waits to be enrolled. Restart the laptop: a blue screen, MOK management, appears"
    echo "before Linux starts. Choose \"Enroll MOK\", \"Continue\", \"Yes\", type the password you"
    echo "chose for it, then \"Reboot\"."
  else
    echo "That key is not in the list of enrolled keys. Unless your kernel accepts it in another way"
    echo "(a signing key of your own, for example), run:"
    echo "  ${1#command }"
    echo "and choose a password (8 to 16 characters; only needed once). Then restart: a blue"
    echo "screen, MOK management, appears. Choose \"Enroll MOK\", \"Continue\", \"Yes\", type that"
    echo "password, then \"Reboot\"."
  fi
}

# sensors_explain_headers KERNEL: how to get the headers of a kernel, which DKMS needs. Arch
# Linux's kernels name their package in a file of their own.
sensors_explain_headers() {
  local package
  if command -v pacman >/dev/null 2>&1; then
    if package=$(cat "/lib/modules/$1/pkgbase" 2>/dev/null); then
      echo "It needs that kernel's headers. Install them: sudo pacman -S $package-headers"
    else
      echo "It needs that kernel's headers. If the kernel was updated since the last start, restart"
      echo "the laptop first."
    fi
  else
    echo "It needs that kernel's headers. Install them: sudo apt install linux-headers-$1"
  fi
}

# The module's own words about the laptop's firmware, one line for each firmware it knows.
sensors_show_status() {
  if [[ -r $SENSORS_STATUS ]]; then
    sed 's/^/  /' "$SENSORS_STATUS"
  fi
}

# ---- building --------------------------------------------------------------------------------

# sensors_add VERSION: DKMS knows the module. Sets SENSORS_ADDED to 1 if it did not before.
sensors_add() {
  SENSORS_ADDED=0
  if [[ -z $(dkms status -m "$SENSORS_DKMS" -v "$1" 2>/dev/null) ]]; then
    dkms add -m "$SENSORS_DKMS" -v "$1" || return 1
    SENSORS_ADDED=1
  fi
}

# sensors_build VERSION KERNEL: builds and installs the module for that kernel, unless it is. Ends
# with DKMS's own status: 77 is a kernel the module is not for.
sensors_build() {
  case $(dkms status -m "$SENSORS_DKMS" -v "$1" -k "$2" 2>/dev/null) in
    *": installed"*) return 0 ;;
    *": built"*) ;;
    *) dkms build -m "$SENSORS_DKMS" -v "$1" -k "$2" || return ;;
  esac
  dkms install -m "$SENSORS_DKMS" -v "$1" -k "$2"
}

# sensors_build_others VERSION KERNEL: the same for every other kernel with headers: one of them
# may be the next to start, and DKMS itself looks only at kernels that are installed later.
sensors_build_others() {
  local build kernel status
  for build in /lib/modules/*/build; do
    kernel=${build%/build}
    kernel=${kernel#/lib/modules/}
    if [[ ! -e $build/include || $kernel == "$2" ]] || ! sensors_new_kernel "$kernel"; then
      continue
    fi
    status=0
    sensors_build "$1" "$kernel" || status=$?
    if ((status != 0 && status != 77)); then
      echo "DKMS could not build the module for Linux $kernel: it will not load there."
    fi
  done
}

# DKMS forgets every version of the module, with its builds.
sensors_forget_builds() {
  local dir
  command -v dkms >/dev/null 2>&1 || return 0
  for dir in "/var/lib/dkms/$SENSORS_DKMS"/*; do
    # The links beside the versions are DKMS's own, to the builds it installed.
    if [[ -d $dir && ! -L $dir ]]; then
      dkms remove -m "$SENSORS_DKMS" -v "${dir##*/}" --all || true
    fi
  done
}

# By name where the kernel's index of modules does not list it any more (on Arch Linux DKMS takes
# it out before a package's own script runs).
sensors_unload() {
  modprobe -r "$SENSORS_MODULE" 2>/dev/null || rmmod "$SENSORS_MODULE" 2>/dev/null || true
  ! sensors_loaded
}

# Has the module loaded at each start.
sensors_opt_in() {
  (
    umask 022
    mkdir -p "${SENSORS_OPT_IN%/*}"
    printf '%s\n' "$SENSORS_MARK" "$SENSORS_MODULE" >"$SENSORS_OPT_IN.new"
    mv -f "$SENSORS_OPT_IN.new" "$SENSORS_OPT_IN"
  )
}

# Loads the module, without the file that has it loaded at each start: the caller writes that once
# this is back with 0 or 1, so that a module which crashes or hangs the kernel is not loaded again
# at the next start. 0: loaded. 1: the kernel refused it. 2: it crashed. modprobe's words are in
# SENSORS_ERROR.
sensors_load() {
  local status=0
  if [[ -e $SENSORS_OPT_IN ]]; then
    rm -f -- "$SENSORS_OPT_IN"
    # On the disk too, before anything can hang.
    sync "${SENSORS_OPT_IN%/*}" 2>/dev/null || true
  fi
  SENSORS_ERROR=$(modprobe "$SENSORS_MODULE" 2>&1) || status=$?
  # The kernel kills the process in which a module crashes.
  if ((status >= 128)) || sensors_crashed; then return 2; fi
  ((status == 0))
}

sensors_explain_crash() {
  echo "The sensors module crashed while the kernel loaded it. It is turned off: the next start is"
  echo "without it. Restart the laptop now. Then please report this, with the kernel's log of the"
  echo "start before:"
  echo "  journalctl -k -b -1"
}

# It crashed at the laptop's start, which "enable" does not see (after a key was enrolled, say).
sensors_explain_repeated_crash() {
  if sensors_opted_in; then
    echo "The next start loads it again. Turn it off before you restart:"
    echo "  sudo legion-control-sensors disable"
  fi
}

# ---- the command's actions -------------------------------------------------------------------

# Builds the module, has it loaded at each start and loads it. 0: loaded. 1: refused or failed. 2:
# Secure Boot needs a restart first.
sensors_enable() {
  local kernel version key before log status=0
  kernel=$(uname -r)
  if ! sensors_lenovo; then
    echo "This is not a Lenovo laptop: the sensors module is not for it." >&2
    return 1
  fi
  if sensors_refused_type; then
    echo "Not needed on this model: Legion Control's full kernel module has its sensors." >&2
    return 1
  fi
  if ! sensors_new_kernel "$kernel"; then
    echo "The sensors module needs Linux 7.0 or newer; this is Linux $kernel." >&2
    return 1
  fi
  if sensors_lll_loaded; then
    echo "LenovoLegionLinux's module (legion_laptop) is loaded: the two are not used together." >&2
    echo "Remove LenovoLegionLinux and restart, then run this again." >&2
    return 1
  fi
  if sensors_foreign_file; then
    echo "$SENSORS_OPT_IN is not Legion Control's: left as it is." >&2
    return 1
  fi
  if sensors_crashed; then
    echo "The sensors module crashed while the kernel loaded it: restart the laptop first." >&2
    sensors_explain_repeated_crash >&2
    return 1
  fi
  if ! version=$(sensors_version) || ! command -v dkms >/dev/null 2>&1; then
    echo "The module's source (/usr/src/$SENSORS_DKMS-<version>) or DKMS is not installed." >&2
    if command -v pacman >/dev/null 2>&1; then
      echo "Install the package legion-control-sensors-dkms first." >&2
    fi
    return 1
  fi

  before=0
  if sensors_built "$version" "$kernel"; then before=1; fi
  if ((!before)) && [[ ! -e /lib/modules/$kernel/build/include ]]; then
    echo "The sensors module cannot be built for the running kernel, Linux $kernel."
    sensors_explain_headers "$kernel"
    echo "Then run this again."
    return 1
  fi >&2
  if ! sensors_add "$version"; then return 1; fi
  if ! sensors_build "$version" "$kernel"; then
    echo
    echo "DKMS could not build the sensors module for Linux $kernel."
    log=$SENSORS_LOG_DIR/dkms-sensors-$kernel.log
    mkdir -p "$SENSORS_LOG_DIR"
    if cp "/var/lib/dkms/$SENSORS_DKMS/$version/build/make.log" "$log" 2>/dev/null; then
      echo "Please report it with its log: $log"
    fi
    if ! sensors_opted_in; then
      echo "It was not turned on."
      # Else DKMS would try, and fail, again for each new kernel.
      if ((SENSORS_ADDED)); then
        dkms remove -m "$SENSORS_DKMS" -v "$version" --all >/dev/null || true
      fi
    fi
    return 1
  fi >&2
  sensors_build_others "$version" "$kernel"

  if ((before)) && sensors_loaded; then
    sensors_opt_in
    echo "The sensors module is already on and loaded."
  else
    key=$(sensors_key)
    case $key in
      waits | command\ *)
        # The next start loads it.
        sensors_opt_in
        echo
        echo "The sensors module is built and turned on, but not loaded yet."
        sensors_explain_key "$key"
        echo "After that the module loads by itself: there is no need to run this again."
        if [[ $key != waits ]]; then
          echo "If your kernel accepts the key as it is, load the module now:"
          echo "  sudo modprobe $SENSORS_MODULE"
        fi
        return 2
        ;;
    esac
    # A build that replaces the one in use.
    if sensors_loaded && ! sensors_unload; then
      sensors_opt_in
      echo "The sensors module is in use: its new build loads at the next start."
      return 0
    fi
    sensors_load || status=$?
    if ((status == 2)); then
      sensors_explain_crash
      return 1
    fi >&2
    sensors_opt_in
    if ((status)); then
      echo "The sensors module is built and turned on, but the kernel did not load it:"
      echo "  $SENSORS_ERROR"
      case $key:$SENSORS_ERROR in
        unknown:*"Key was rejected by service"* | unknown:*"Required key not available"*)
          echo "Secure Boot is on and no key of DKMS was found, so the module is not signed. On"
          echo "Ubuntu DKMS makes that key with shim-signed. Install it, then build again:"
          echo "  sudo apt install shim-signed"
          echo "  sudo legion-control-sensors disable --purge"
          echo "  sudo legion-control-sensors enable"
          ;;
      esac
      echo "To turn it off: sudo legion-control-sensors disable"
      return 1
    fi >&2
    echo
    echo "The sensors module is on. It loads by itself at each start."
  fi
  echo "What it finds in this laptop's firmware, one line for each firmware it knows:"
  sensors_show_status
  if ! grep -qs ' OK$' "$SENSORS_STATUS"; then
    echo "No line says OK: on this firmware it shows nothing."
  fi
  echo "To turn it off: sudo legion-control-sensors disable"
}

# sensors_disable PURGE QUIET (0 or 1 each): not loaded any more, now or at the next start. With
# PURGE, DKMS forgets it too, and the logs of failed builds go. Does nothing, and says nothing with
# QUIET, where there is nothing.
sensors_disable() {
  local purge=$1 quiet=$2 status=0 was=0
  if sensors_opted_in; then
    was=1
    rm -f -- "$SENSORS_OPT_IN"
  elif sensors_foreign_file; then
    echo "$SENSORS_OPT_IN is not Legion Control's: left as it is." >&2
    status=1
  fi
  if sensors_loaded; then
    was=1
    if ! sensors_unload; then
      echo "The sensors module is in use: it is gone after the next start." >&2
      status=1
    fi
  fi
  if ((purge)); then
    if ((quiet)); then
      sensors_forget_builds >/dev/null
    else
      sensors_forget_builds
    fi
    if [[ -d $SENSORS_LOG_DIR ]]; then
      rm -f -- "$SENSORS_LOG_DIR"/dkms-sensors-*.log
      rmdir --ignore-fail-on-non-empty -- "$SENSORS_LOG_DIR"
    fi
  fi
  if ((!quiet)); then
    if ((was)); then
      echo "The sensors module is turned off."
    else
      echo "The sensors module is not turned on."
    fi
    if ((!purge)) && [[ -d /var/lib/dkms/$SENSORS_DKMS ]]; then
      echo "DKMS keeps its build, and builds it for new kernels; to end that too:"
      echo "  sudo legion-control-sensors disable --purge"
    fi
  fi
  return "$status"
}

# After an update of the module's source (the package's postinst, install.sh): builds the new
# version for every kernel with headers and loads it, where the user turned it on. Asks nothing.
sensors_upgrade() {
  local kernel version before status=0
  sensors_opted_in || return 0
  # A model that got the full kernel module since.
  if sensors_refused_type; then
    echo "The sensors module is not needed on this model any more: Legion Control's full kernel"
    echo "module has its sensors."
    sensors_disable 1 1
    return
  fi
  if ! version=$(sensors_version) || ! command -v dkms >/dev/null 2>&1; then
    echo "The sensors module is turned on, but its source or DKMS is not installed." >&2
    return 1
  fi
  # No question about a Secure Boot key in the middle of an update.
  export DEBIAN_FRONTEND=noninteractive
  kernel=$(uname -r)
  before=0
  if sensors_built "$version" "$kernel"; then before=1; fi
  sensors_add "$version" </dev/null || return 1
  if sensors_new_kernel "$kernel"; then
    if ((!before)) && [[ ! -e /lib/modules/$kernel/build/include ]]; then
      echo "The sensors module is not built for the running kernel, Linux $kernel."
      sensors_explain_headers "$kernel"
      status=1
    elif ! sensors_build "$version" "$kernel" </dev/null; then
      echo "DKMS could not build the sensors module for the running kernel, Linux $kernel."
      echo "To try again: sudo legion-control-sensors enable"
      status=1
    fi
  else
    echo "The sensors module needs Linux 7.0 or newer; this is Linux $kernel."
    status=1
  fi
  sensors_build_others "$version" "$kernel" </dev/null
  # Crashed at the laptop's start: nothing can be loaded before the next one.
  if sensors_crashed; then
    echo "The sensors module crashed while the kernel loaded it: restart the laptop."
    sensors_explain_repeated_crash
    return 1
  fi
  if ((status)); then return "$status"; fi

  if ((before)) && sensors_loaded; then return 0; fi
  if sensors_lll_loaded; then
    echo "The sensors module is built, but not loaded while LenovoLegionLinux's is."
    return 0
  fi
  if sensors_loaded && ! sensors_unload; then
    echo "The sensors module is in use: its new version loads at the next start."
    return 0
  fi
  sensors_load || status=$?
  if ((status == 2)); then
    sensors_explain_crash
    return 1
  fi
  sensors_opt_in
  if ((status)); then
    echo "The sensors module is built, but not loaded:"
    echo "  $SENSORS_ERROR"
    echo "To see why: legion-control-sensors status"
    return 1
  fi
  echo "The sensors module is built and loaded."
}

# What there is, for anybody.
sensors_report() {
  local kernel version key
  kernel=$(uname -r)
  if sensors_opted_in; then
    echo "Turned on: yes ($SENSORS_OPT_IN)"
  elif sensors_foreign_file; then
    echo "Turned on: no ($SENSORS_OPT_IN is not Legion Control's)"
  else
    echo "Turned on: no"
  fi
  if ! version=$(sensors_version); then
    echo "Built for Linux $kernel: no (its source is not installed)"
  elif sensors_built "$version" "$kernel"; then
    echo "Built for Linux $kernel: yes (version $version)"
  else
    echo "Built for Linux $kernel: no"
  fi
  if sensors_crashed; then
    echo "Loaded: no (it crashed while the kernel loaded it; restart the laptop)"
    sensors_explain_repeated_crash
    return 0
  fi
  if sensors_loaded; then
    echo "Loaded: yes"
    echo "What it finds in this laptop's firmware, one line for each firmware it knows:"
    sensors_show_status
    return 0
  fi
  echo "Loaded: no"
  if sensors_opted_in; then
    key=$(sensors_key)
    case $key in
      waits | command\ *) sensors_explain_key "$key" ;;
    esac
  fi
}
