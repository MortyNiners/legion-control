#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Builds both kernel modules against real kernel headers, with every warning an error, and
# checks what came out of the sensors module: no alias, no parameter, and no other function of
# the kernel's firmware interfaces than the ones it is meant to use. Nothing is loaded.
# Usage: kernel/sensors/tests/build.sh [kernel release]...   (default: the running one)
# Needs the headers (/lib/modules/<release>/build), a compiler, make and kmod.
set -e
cd "$(dirname "$0")/../.."
[ $# -gt 0 ] || set -- "$(uname -r)"
# kbuild cannot work in a folder with a space in its name, so TMPDIR must have none.
out=$(mktemp -d "${TMPDIR:-/tmp}/legion-control-kbuild.XXXXXX")
trap 'rm -rf "$out"' EXIT
fail() {
	echo "FAIL $*" >&2
	exit 1
}

for release in "$@"; do
	echo "== Linux $release"
	rm -rf "$out/full" "$out/sensors"
	mkdir "$out/full" "$out/sensors"
	cp Makefile dkms.conf legion_control_wmi.c "$out/full/"
	cp sensors/Makefile sensors/dkms.conf sensors/*.[ch] "$out/sensors/"
	for module in full sensors; do
		make -C "$out/$module" KVER="$release" W=1 KCFLAGS=-Werror >"$out/log" 2>&1 || {
			cat "$out/log"
			fail "$module does not build"
		}
		# modpost and make only print theirs. Two are about the tools of this machine, not the
		# modules: pahole, which is not needed here, and a compiler of another package revision
		# than the kernel's, which an update of either brings. A compiler's own warning about the
		# code has stopped the build already.
		if grep -i 'warning' "$out/log" |
			grep -vE 'pahole version differs|the compiler differs from the one used to build the kernel'; then
			fail "$module builds with warnings"
		fi
	done

	for module in full/legion_control_wmi sensors/legion_control_sensors; do
		case $(modinfo -F vermagic "$out/$module.ko") in
		"$release "*) ;;
		*) fail "$module is not for Linux $release" ;;
		esac
	done

	ko=$out/sensors/legion_control_sensors.ko
	[ -z "$(modinfo -F alias "$ko")" ] || fail "the sensors module has an alias"
	[ -z "$(modinfo -F parm "$ko")" ] || fail "the sensors module has a parameter"
	[ "PACKAGE_VERSION=\"$(modinfo -F version "$ko")\"" = \
		"$(grep '^PACKAGE_VERSION=' sensors/dkms.conf)" ] ||
		fail "MODULE_VERSION and dkms.conf do not say the same"
	nm -u "$ko" | awk '{ print $2 }' >"$out/symbols"
	used=$(grep -E '^_*(wmi|wmidev|acpi|ec|io|mem|out|in|pci|param|request|pm|rdmsr|wrmsr|call)' "$out/symbols" |
		grep -vxE 'mem(cpy|cmp|set|move)' | sort | tr '\n' ' ')
	[ "$used" = "acpi_get_table acpi_put_table pci_dev_put pci_get_base_class wmi_evaluate_method wmi_get_acpi_device_uid wmi_instance_count " ] ||
		fail "the sensors module uses: $used"
	echo "both modules build; no alias, no parameter, no other firmware function"
done
