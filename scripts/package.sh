# Sourced by install.sh and uninstall.sh: whether Legion Control is installed as the Debian package
# legion-control (packaging/deb). Not a script of its own; needs bash.

# The package's state in dpkg ("installed", "config-files", …), empty when dpkg does not know it.
package_status() {
  dpkg-query -W -f='${db:Status-Status}' legion-control 2>/dev/null || true
}

# True while dpkg has the package's files on the system: anything but "not installed" and "removed,
# its configuration kept" (config-files).
package_installed() {
  local status
  status=$(package_status)
  [[ -n $status && $status != not-installed && $status != config-files ]]
}

# True once the package was removed but not purged (`apt remove`): dpkg still knows the units'
# enabled state and the service's settings, and `apt purge` would remove them later. Those are the
# same links and the same /var/lib/legion-controld that install.sh sets up.
package_not_purged() {
  [[ $(package_status) == config-files ]]
}
