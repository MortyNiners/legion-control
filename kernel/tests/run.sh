#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Userspace test of the kernel module: compiles legion_control_wmi.c against fake kernel APIs
# and a simulated 82RG firmware (facts measured on that laptop), with ASan
# and UBSan.
# Usage: kernel/tests/run.sh [module.c]   (default: the module next to this directory)
set -e
cd "$(dirname "$0")"
src=$(realpath "${1:-../legion_control_wmi.c}")
out=${TMPDIR:-/tmp}/legion-control-ktest.$$
# Removed however the test ends: a failing check exits here through set -e.
trap 'rm -f "$out"' EXIT
# Once as Linux 7.0 and once as 7.1, whose wmidev_invoke_method() takes a minimum result size.
for linux in 7.0 7.1; do
	case $linux in
	7.1) version=-DLCW_FAKE_LINUX_7_1 ;;
	*) version= ;;
	esac
	echo "== as Linux $linux"
	# shellcheck disable=SC2086 # empty or one flag
	gcc -std=gnu11 -O1 -g -Wall -Wextra -Wno-unused-parameter -Wno-missing-field-initializers \
		-Wno-unused-variable -fsanitize=address,undefined -Ifakeinc $version \
		-DMODULE_SOURCE="\"$src\"" test.c -o "$out"
	ASAN_OPTIONS=detect_leaks=0 "$out"
done
