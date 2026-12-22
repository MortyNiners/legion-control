# Sourced by install.sh and uninstall.sh: whether Legion Control is installed as a package, the
# Debian package legion-control (packaging/deb) or the Arch Linux one (packaging/arch). Not a
# script of its own; needs bash.

# The package's state in dpkg ("installed", "config-files", …), empty when dpkg does not know it.
package_status() {
  dpkg-query -W -f='${db:Status-Status}' legion-control 2>/dev/null || true
}

# True while pacman has the Arch Linux package installed (pacman keeps no state after a removal).
pacman_package() {
  command -v pacman >/dev/null 2>&1 && pacman -Qq legion-control >/dev/null 2>&1
}

# True while a package has its files on the system: for dpkg anything but "not installed" and
# "removed, its configuration kept" (config-files).
package_installed() {
  local status
  pacman_package && return 0
  status=$(package_status)
  [[ -n $status && $status != not-installed && $status != config-files ]]
}

# The command that removes the installed package. On Arch Linux with the kernel modules' packages,
# where they are installed: they need it, so pacman does not remove it alone.
package_remove_command() {
  local names=(legion-control) name
  if pacman_package; then
    for name in legion-control-dkms legion-control-sensors-dkms; do
      if pacman -Qq "$name" >/dev/null 2>&1; then names+=("$name"); fi
    done
    echo "sudo pacman -R ${names[*]}"
  else
    echo "sudo apt remove legion-control"
  fi
}

# True once the Debian package was removed but not purged (`apt remove`): dpkg still knows the
# units' enabled state and the service's settings, and `apt purge` would remove them later. Those
# are the same links and the same /var/lib/legion-controld that install.sh sets up.
package_not_purged() {
  [[ $(package_status) == config-files ]]
}
