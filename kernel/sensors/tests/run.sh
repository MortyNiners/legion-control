#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Userspace test of the sensors module: its real source against fake kernel APIs and made-up
# firmware (aml/), with ASan and UBSan. What the service finds in the same tables is in
# expected.txt, and the module must find the same.
# Usage: kernel/sensors/tests/run.sh [folder] [runs]
#   folder: the module's sources (default: the folder above this one)
#   runs:   mutated tables to try (default: 10000)
set -e
src=$(realpath "${1:-$(dirname "$0")/..}")
cd "$(dirname "$0")"
runs=${2:-10000}
out=$(mktemp -d "${TMPDIR:-/tmp}/legion-control-stest.XXXXXX")
# Removed however the test ends: a failing check exits here through set -e.
trap 'rm -rf "$out"' EXIT
checks=0
failures=0
check() { # <what> <command that must succeed>...
	what=$1
	shift
	checks=$((checks + 1))
	if ! "$@"; then
		failures=$((failures + 1))
		echo "FAIL run.sh: $what"
	fi
}

mkdir "$out/module" "$out/include"
cp "$src/legion_control_sensors.c" "$src/lcs_index.c" "$src/lcs_index.h" "$out/module/"
cp "$src/lcs_known.h" "$out/module/real_known.h"
# The module is built as it is, with the test's manifests where it looks for its own.
cat >"$out/module/lcs_known.h" <<'END'
#ifndef LCS_TEST_MANIFESTS
#define LCS_TEST_MANIFESTS
#define lcs_manifests real_manifests
#include "real_known.h"
#undef lcs_manifests
#include "known_test.h"
#define lcs_manifests lct_manifests
#endif
END
# Every kernel header it includes is the fake one.
sed -n 's/^#include <\(.*\)>$/\1/p' "$out"/module/*.[ch] | sort -u | while read -r header; do
	mkdir -p "$out/include/$(dirname "$header")"
	echo '#include "fake_acpi.h"' >"$out/include/$header"
done
# The folders apart from the flags: their names may have spaces.
compile() {
	# shellcheck disable=SC2086 # a list of flags
	gcc $flags -I. "-I$out/include" "-I$out/module" "$@"
}
flags="-std=gnu11 -Wall -Wextra -Wno-unused-parameter -Wno-missing-field-initializers"
flags="$flags -Werror=implicit-function-declaration"

# What the module must never name: any other way into the firmware or the hardware, a writable
# file, a parameter, an alias, a way to act by itself.
denied='wmidev_|wmi_(set|query)_block|wmi_has_guid|wmi_install|wmi_driver|acpi_(evaluate|execute|get_handle|walk|install|bus|os|ns|ex|load|unload|acquire|release|set|enter|enable|disable)[a-z_]*'
denied="$denied|ec_(read|write|transaction)|(^|[^a-z_])(in|out)s?[bwl](_p)? *\\(|ioport|io(read|write)|ioremap|memremap|(read|write)[bwlq] *\\(|phys_to_virt|__va|request_(region|mem_region|module|firmware)"
denied="$denied|pci_(read|write|enable|set)|pm_runtime_(get|put|resume|suspend *\\()|wrmsr|rdmsr|module_param|MODULE_(DEVICE_TABLE|ALIAS|PARM)|EXPORT_SYMBOL"
denied="$denied|_RW\\(|_WO\\(|\\.store|\\.write|(^|[^0-9A-Za-z])0([0-35-7][0-7][0-7]|4[0-35-7][0-7]|44[0-35-7])([^0-9A-Za-z]|$)|S_IW|filp_|kernel_(read|write)|usermodehelper|schedule_work|queue_work|workqueue|kthread|timer_setup|hrtimer|input_|i2c_|smbus"
nothing_denied() { # <file>
	! grep -nE "$denied" "$1"
}
for file in legion_control_sensors.c lcs_index.c lcs_index.h real_known.h; do
	# Without the comments, which may say what is not done.
	gcc -fpreprocessed -dD -E -P "$out/module/$file" >"$out/code" 2>/dev/null
	check "$file names what it must not" nothing_denied "$out/code"
done
check "MODULE_VERSION is not the PACKAGE_VERSION of dkms.conf" \
	[ "$(sed -n 's/^MODULE_VERSION("\(.*\)");/\1/p' "$out/module/legion_control_sensors.c")" = \
	"$(sed -n 's/^PACKAGE_VERSION="\(.*\)"/\1/p' ../dkms.conf)" ]
check "the firmware is called in one place" \
	[ "$(grep -c 'wmi_evaluate_method(' "$out/module/legion_control_sensors.c")" = 1 ]

# A call is only made with a constructor, and those do not build with another number.
builds() { # <call>
	printf '#include "legion_control_sensors.c"\nstatic const u8 call = %s;\n' "$1" |
		compile -w -fsyntax-only -x c - 2>"$out/errors"
}
refused() { # <call>: it must fail, and on the constructor's own check
	! builds "$1" && grep -q 'static assertion failed' "$out/errors"
}
for call in 'LCS_FAN7(0)' 'LCS_FAN7(1)' 'LCS_FAN8(3)' 'LCS_FAN8(4)' 'LCS_GZ(8)' 'LCS_GZ(9)' \
	'LCS_GZ(18)' 'LCS_OTHER(0x04030001)' 'LCS_OTHER(0x04030002)'; do
	if ! builds "$call"; then
		cat "$out/errors"
		echo "the module does not build"
		exit 2
	fi
	checks=$((checks + 1))
done
for call in 'LCS_FAN7(-1)' 'LCS_FAN7(2)' 'LCS_FAN8(0)' 'LCS_FAN8(2)' 'LCS_FAN8(5)' 'LCS_GZ(4)' \
	'LCS_GZ(7)' 'LCS_GZ(10)' 'LCS_GZ(17)' 'LCS_GZ(19)' 'LCS_GZ(44)' 'LCS_GZ(65)' \
	'LCS_OTHER(0x04030000)' 'LCS_OTHER(0x04030003)' 'LCS_OTHER(0x04030004)' \
	'LCS_OTHER(0x05040000)' 'LCS_OTHER(0x05050000)' 'LCS_OTHER(0x02080000)'; do
	check "$call builds" refused "$call"
done

compile -O1 -g -fsanitize=address,undefined -fno-sanitize-recover=undefined \
	-DMODULE_SOURCE="\"$out/module/legion_control_sensors.c\"" test.c -o "$out/test" || {
	echo "the module does not build"
	exit 2
}
echo "== built"
ASAN_OPTIONS=detect_leaks=0 "$out/test" "$checks" "$failures" "$runs"
