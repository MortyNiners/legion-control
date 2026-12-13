#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
# Mutation test: each entry breaks one safety check; the test must catch every one.
# Usage: kernel/tests/mutate.py [module.c]   (default: the module next to this directory)
import os, subprocess, sys, tempfile
here = os.path.dirname(os.path.abspath(__file__))
mut = os.path.join(tempfile.gettempdir(), 'legion-control-mut.c')
src = open(sys.argv[1] if len(sys.argv) > 1 else os.path.join(here, '..', 'legion_control_wmi.c')).read()
muts = [
 ("drop custom check in fan_curve", "\tret = lcw_custom_active();\n\tif (ret)\n\t\treturn ret;\n\n\tret = lcw_fullspeed_write(priv, false);", "\tret = lcw_fullspeed_write(priv, false);"),
 ("drop non-decreasing", "(i && level < val[i])", "0"),
 ("drop mode min", "val[0] < LCW_CURVE_MODE_MIN || ", ""),
 ("drop step check", " || (value - r.min) % r.step", ""),
 ("drop AC check", "\tif (v != LCW_AC_FULL)\n\t\treturn v == LCW_AC_LIMITED ? -EAGAIN : -EIO;", ""),
 ("drop CPU 17", "\tret = lcw_fw_set(LCW_CPU_CROSS_LOAD_SET, LCW_CROSS_LOAD_INIT_W);\n\tif (ret)\n\t\treturn ret;", ""),
 ("drop GZ65 before hybrid", "if (!dgpu_only && (priv->features & BIT(LCW_NEED_IGPU))) {", "if (0) {"),
 ("drop igpu EBUSY", "\tif (dgpu_only)\n\t\treturn dgpu_only == 1 ? -EBUSY : -EIO;", ""),
 ("drop point count", "\tput_unaligned_le32(LCW_CURVE_POINTS, &table[2]);", ""),
 ("drop slow check", "\tif (lcw_too_slow(start)) {\n\t\tkfree(out.pointer);\n\t\treturn -EIO;\n\t}", ""),
 ("drop zero_reads_max", "return r.cur == want || (lcw_limits[l].zero_reads_max && !want && r.cur == r.max);", "return r.cur == want;"),
 ("drop invalidate", "\tlcw_invalidate(priv, LCW_FULLSPEED);\n\treturn ret;", "\treturn ret;"),
 ("custom = selected only", "selected != LCW_MODE_CUSTOM || effective != LCW_MODE_PERFORMANCE", "selected != LCW_MODE_CUSTOM"),
 ("drop fullspeed off before curve", "\tret = lcw_fullspeed_write(priv, false);\n\tif (ret)\n\t\treturn ret;\n\n\t/* The table", "\t/* The table"),
 ("drop limit readback", "\tif (!ret)\n\t\tret = lcw_read_back(lcw_limit_matches, priv, l, value);", ""),
 ("setter accepts any int", "obj->integer.value > lcw_fw_calls[id].max_ret", "0"),
 ("curve min off by one", "return min_t(unsigned int, i + 1, priv->dmfs);", "return min_t(unsigned int, i, priv->dmfs);"),
 ("curve level >10 allowed", "level > LCW_CURVE_MAX_LEVEL ||", ""),
 ("od readback dropped", "\tret = lcw_read_back(lcw_gz_matches, NULL, LCW_GZ_OD_GET, want);\n\tif (ret)\n\t\treturn ret;\n\n\treturn count;\n}\n\nstatic bool lcw_fullspeed", "\treturn count;\n}\n\nstatic bool lcw_fullspeed"),
 ("prepare skips sanity", "\t\tif (!ret)\n\t\t\tret = lcw_limit_sane(&r);\n\t\tif (!ret)\n\t\t\tret = lcw_limit_write", "\t\tif (!ret)\n\t\t\tret = lcw_limit_write"),
 ("dmfs range", "dmfs >= LCW_DMFS_MIN && ", ""),
 ("layout len check", "obj->buffer.length == len", "obj->buffer.length >= len"),
]
for name, a, b in muts:
    assert src.count(a) >= 1, name
    open(mut, 'w').write(src.replace(a, b, 1))
    r = subprocess.run([os.path.join(here, 'run.sh'), mut], capture_output=True, text=True).stdout.strip().splitlines()
    print(f"{name:34s} -> {r[-1] if r else 'no output'}")
