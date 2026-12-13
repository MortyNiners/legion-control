# Sourced by install.sh and uninstall.sh, and by the Debian package's legion-control-keyboard-access
# (installed as /usr/share/legion-control/keyboard-access.sh): gives and ends the keyboard access of
# macros, the udev rule data/70-legion-control.rules. Not a script of its own; needs bash.
#
# Removing the rule is not enough. udev keeps the "uaccess" tag in the current tags of every
# keyboard and of /dev/uinput until it processes them again, and keeps the static node of
# /dev/uinput (/run/udev/static_node-tags/uaccess/uinput) until the next restart. logind gives
# both to whoever becomes the active user of the seat, at every change of session. So the devices
# are processed again without the rule, and the static node goes unless another rule still asks
# for it (Steam's does, for example). The access already given stays until the next restart.

UINPUT_STATIC_NODE=/run/udev/static_node-tags/uaccess/uinput

# Runs a command as root: as it is where this already runs as root (the package's command), else
# through sudo (install.sh and uninstall.sh run as the user and call sudo themselves).
as_root() {
  if [[ $EUID -eq 0 ]]; then
    "$@"
  else
    sudo "$@"
  fi
}

# A udev rule other than ours that tags /dev/uinput with uaccess as a static node.
uinput_shared_by_another_rule() {
  local dir
  for dir in /etc/udev/rules.d /run/udev/rules.d /usr/local/lib/udev/rules.d /usr/lib/udev/rules.d \
             /lib/udev/rules.d; do
    grep -qsE 'uaccess.*static_node=uinput|static_node=uinput.*uaccess' "$dir"/*.rules && return 0
  done
  return 1
}

# Once the rule is in place: udev loads it and processes /dev/uinput and the keyboards again, so
# logind gives them to the user of the active session at the next login.
start_keyboard_access() {
  as_root udevadm control --reload
  as_root udevadm trigger --subsystem-match=misc --sysname-match=uinput 2>/dev/null || true
  as_root udevadm trigger --subsystem-match=input --property-match=ID_INPUT_KEYBOARD=1 2>/dev/null \
    || true
}

end_keyboard_access() {
  if ! as_root udevadm control --reload; then
    echo "    udev could not load its rules again: restart to end the access."
    return 0
  fi
  as_root udevadm trigger --action=change --subsystem-match=misc --sysname-match=uinput 2>/dev/null \
    || true
  as_root udevadm trigger --action=change --subsystem-match=input \
    --property-match=ID_INPUT_KEYBOARD=1 2>/dev/null || true
  as_root udevadm settle --timeout=10 2>/dev/null || true
  if uinput_shared_by_another_rule; then
    echo "    Another udev rule also gives the logged-in user /dev/uinput (Steam's, for example);"
    echo "    that access stays."
  elif [[ $(readlink "$UINPUT_STATIC_NODE" 2>/dev/null) == /dev/uinput ]]; then
    as_root rm -f -- "$UINPUT_STATIC_NODE"
  fi
  echo "    The access already given stays until the next restart: restart to end it."
}
