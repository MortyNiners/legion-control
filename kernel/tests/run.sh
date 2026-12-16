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
gcc -std=gnu11 -O1 -g -Wall -Wextra -Wno-unused-parameter -Wno-missing-field-initializers \
	-Wno-unused-variable -fsanitize=address,undefined -Ifakeinc \
	-DMODULE_SOURCE="\"$src\"" test.c -o "$out"
ASAN_OPTIONS=detect_leaks=0 "$out"
