#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
# Mutation test of the sensors module: each entry breaks one safety check; the test must catch
# every one, with a failed check or a sanitizer's report.
# Usage: kernel/sensors/tests/mutate.py [folder]   (default: the module above this folder)
import os, re, subprocess, sys, tempfile
from concurrent.futures import ThreadPoolExecutor
here = os.path.dirname(os.path.abspath(__file__))
folder = sys.argv[1] if len(sys.argv) > 1 else os.path.join(here, '..')
FILES = ['legion_control_sensors.c', 'lcs_index.c', 'lcs_index.h', 'lcs_known.h']
source = {name: open(os.path.join(folder, name)).read() for name in FILES}
MAIN, INDEX, HEADER = FILES[:3]
# name, file, what is replaced, with what
muts = [
 # Which machine, and which firmware.
 ("82RG not refused", MAIN, "if (strstarts(product, lcs_refused[i]))", "if (0)"),
 ("any vendor", MAIN, ' || strcmp(vendor, "LENOVO")', ""),
 ("handler digest not compared", INDEX, "if (!lcs_bytes_are(index, &handler->def, 'M', m->handler_raw))", "if (0)"),
 ("refs not checked", INDEX, "if (!lcs_ref_is(index, &m->refs[i]))", "if (0)"),
 ("name resolution skipped", INDEX, "lcs_resolve(index, &name, scope, false) == path &&\n\t       lcs_object_is", "lcs_object_is"),
 ("ref digest skipped", INDEX, "== path &&\n\t       lcs_object_is(index, path, ref->kind, ref->raw)", "== path"),
 ("digest of 8 bytes", INDEX, "memcmp(digest, raw, LCS_RAW_LEN)", "0 * memcmp(digest, raw, 8)"),
 ("region after its Field allowed", INDEX, " || !lcs_is_before(&index->nodes[at].def, &field->def)", ""),
 ("region in a later table allowed", INDEX, "return one->table < other->table ||\n\t       (one->table == other->table && one->start < other->start);", "return one->table != other->table || one->start < other->start;"),
 ("region in an earlier table refused", INDEX, "return one->table < other->table ||\n\t       (one->table == other->table && one->start < other->start);", "return one->table == other->table && one->start < other->start;"),
 ("conditional handler allowed", INDEX, "handler->next || handler->def.conditional", "handler->next"),
 ("handler twice allowed", INDEX, "handler->next || handler->def.conditional", "handler->def.conditional"),
 ("conditional objects allowed", INDEX, "!index->nodes[node].next &&\n\t       !index->nodes[node].def.conditional", "!index->nodes[node].next"),
 ("objects twice allowed", INDEX, "!index->nodes[node].next &&\n\t       !index", "!index"),
 # The WMI mapping.
 ("object id not compared", INDEX, "owner != device || memcmp(record.objid, objid, sizeof(record.objid))", "owner != device"),
 ("device not compared", INDEX, "owner != device || memcmp(record.objid", "memcmp(record.objid"),
 ("flags compared with a mask", INDEX, "record.flags != LCS_WDG_METHOD_FLAGS", "!(record.flags & LCS_WDG_METHOD_FLAGS)"),
 ("instance count not compared", INDEX, " || !record.instances", ""),
 ("duplicated GUID allowed", INDEX, "if (lists.max > 1)\n\t\treturn LCS_DUP_GUID;", ""),
 ("GUID missing in one list allowed", INDEX, "if (!lists.min)", "if (!lists.max)"),
 ("_WDG method digest not compared", INDEX, " ||\n\t    !lcs_object_is(index, method, LCS_REF_METHOD, m->wdg_raw))", ")"),
 ("_WDG method on any device", INDEX, "index->nodes[method].parent != device || ", ""),
 ("only the first buffer checked", INDEX, "n = m->wdg_kind == LCS_WDG_METHOD ? m->nbuffers : 1;", "n = 1;"),
 ("only the first buffer looked at", INDEX, "for (i = 0; i < m->nbuffers; i++) {", "for (i = 0; i < 1; i++) {"),
 ("_WDG count skipped", INDEX, 'if (lcs_mentions_in_tables(index, "_WDG") != defined)', "if (0)"),
 ("buffer count skipped", INDEX, " ||\n\t\t    lcs_mentions_in_tables(index, seg) != 1 + uses)", ")"),
 ("_WDG methods not counted", INDEX, "methods != 1 || ", "!methods || "),
 ("method _WDG allowed for a static one", INDEX, "return !methods;", "return true;"),
 ("_WDG of part of a record allowed", INDEX, " && !((u32)size % sizeof(struct lcs_wdg_record))", ""),
 ("_WDG size ignored", INDEX, "size = max_t(u64, size, rd->end - rd->pos);", "size = rd->end - rd->pos;"),
 # The walk.
 ("every name searched upward", INDEX, "if (!lcs_searched(name) || scope == LCS_ROOT)", "if (scope == LCS_ROOT)"),
 ("name of two segments searched upward", INDEX, "!name->parents && name->count == 1;", "!name->parents;"),
 ("name with a prefix searched upward", INDEX, "!name->root && !name->parents && name->count == 1;", "!name->root && name->count == 1;"),
 ("an Alias taken as a container", INDEX, "\t\tif (index->nodes[at].alias)\n\t\t\treturn LCS_NONE;\n", ""),
 ("searched Scope not noticed", INDEX, "if (w->second && !*sure && lcs_searched(name))", "if (0)"),
 ("Scope of a predefined name not noticed", INDEX, "if (lcs_predefined(index, name, scope) >= 0)\n\t\treturn -EINVAL;", ""),
 ("searched Scope only doubtful", INDEX, "\t\tif (!lcs_is_read(w, node))\n\t\t\treturn -EINVAL;\n", ""),
 ("searched Scope not doubtful", INDEX, "\t\tindex->nodes[at].doubtful = true;\n", ""),
 ("doubtful objects allowed", INDEX, " &&\n\t       !lcs_is_doubtful(index, index->nodes[node].parent)", ""),
 ("doubt not passed on", INDEX, "\tfor (; node != LCS_ROOT; node = index->nodes[node].parent) {\n\t\tif (index->nodes[node].doubtful)", "\tfor (; node != LCS_ROOT; node = LCS_ROOT) {\n\t\tif (index->nodes[node].doubtful)"),
 ("Scope of what comes later is sure", INDEX, "return at->def.kind && !(w->second && at->again == node);", "return at->def.kind;"),
 ("Scope of a conditional object is sure", INDEX, "(lcs_is_read(w, *node) && !index->nodes[*node].def.conditional)", "lcs_is_read(w, *node)"),
 ("skipped bodies not conditional", INDEX, "w->frames[w->open].conditional || !sure, false);", "w->frames[w->open].conditional, false);"),
 ("body of a taken path is sure", INDEX, "w->index->nodes[node].def.table == w->table &&\n\t\t       w->index->nodes[node].def.start == start;", "true;"),
 ("path taken in another table not seen", INDEX, "w->index->nodes[node].def.table == w->table &&", ""),
 ("predefined path not taken", INDEX, "sure = !ret && !lcs_is_made(w->index, node) &&", "sure = !ret &&"),
 ("PSDT ignored", INDEX, 'lcs_no_table("PSDT") || ', ""),
 ("OSDT ignored", INDEX, ' || lcs_no_table("OSDT")', ""),
 ("a table that cannot be mapped ignored", INDEX, "if (ret != -ENOENT)\n\t\treturn ret;", ""),
 ("unknown argument count taken as 0", INDEX, "if (strict)\n\t\t\t\treturn -EINVAL;", ""),
 ("different argument counts allowed", INDEX, "node->counts_differ ? -EINVAL : node->def.argc", "node->def.argc"),
 ("walk 2 not compared with walk 1", INDEX, "return lcs_find_again(w->index, *node, &def);", "return 0;"),
 ("number of definitions not compared", INDEX, "return w->declared == declared ? 0 : -EINVAL;", "return 0;"),
 ("one walk only", INDEX, "\t\tif (w->second)\n\t\t\treturn w->declared", "\t\tif (1)\n\t\t\treturn w->declared"),
 ("table-level If not conditional", INDEX, "return lcs_open_frame(w, end, scope, true, code == LCS_OP_IF);", "return lcs_open_frame(w, end, scope, false, code == LCS_OP_IF);"),
 ("Else not conditional", INDEX, "w->frames[w->open].scope, true, false);", "w->frames[w->open].scope, false, false);"),
 ("container limit", INDEX, "if (w->open == LCS_MAX_CONTAINERS)\n\t\treturn -E2BIG;", ""),
 ("expression limit", INDEX, "if (depth + open > LCS_MAX_EXPRESSION)\n\t\t\treturn -E2BIG;", ""),
 ("expression limit off by one", INDEX, "depth + open > LCS_MAX_EXPRESSION", "depth + open >= LCS_MAX_EXPRESSION"),
 ("node limit", INDEX, "if (index->nnodes >= index->capacity)\n\t\treturn -E2BIG;", ""),
 ("table limit", INDEX, "if (index->ntables == LCS_MAX_TABLES) {", "if (0) {"),
 ("path limit", INDEX, "+ name->count <= LCS_MAX_PATH ? at : LCS_NONE", "+ name->count <= 2 * LCS_MAX_PATH ? at : LCS_NONE"),
 ("byte read past the end", INDEX, "\tif (lcs_at_end(rd))\n\t\treturn -EINVAL;\n\t*value = rd->bytes", "\t*value = rd->bytes"),
 ("skip past the end", INDEX, "if (count > rd->end - rd->pos)\n\t\treturn -EINVAL;", ""),
 ("package past the end", INDEX, "length > rd->end - start || ", ""),
 ("package before its length", INDEX, " || start + length < rd->pos", ""),
 ("table shorter than its header", INDEX, "return table->length < sizeof(*header) ? -EINVAL : 0;", "return 0;"),
 ("tables not put back", INDEX, "while (index->ntables)\n\t\tacpi_put_table(index->tables[--index->ntables].header);", ""),
 ("region address not told apart", INDEX, "(value < LCS_FIXED_FIRST || value > LCS_FIXED_LAST)", "0"),
 ("region window off by one", INDEX, "value > LCS_FIXED_LAST", "value >= LCS_FIXED_LAST"),
 # What is offered.
 ("Fan Test Data rule removed", INDEX, "if (!drop_fans || m->ch[i].type != LCS_FAN)", "if (1)"),
 ("Fan Test Data of any form unusable", INDEX, "return !lcs_object_is(index, lcs_below(index, device, handler), LCS_REF_METHOD,\n\t\t\t      ftd->handler_raw) ||\n\t       !lcs_object_is(index, lcs_below(index, device, ftd->data), LCS_REF_NAME,\n\t\t\t      ftd->data_raw);", "return false;"),
 ("Fan Test Data on any device unusable", INDEX, "if (!ftd || !lists.placed)", "if (!ftd)"),
 ("live cross-check removed", MAIN, "if (!lcs_is_live(m)) {", "if (0) {"),
 ("no instance is live", MAIN, "if (wmi_instance_count(guid) < 1)\n\t\treturn false;", ""),
 ("any device is live", MAIN, "return uid && !strcmp(uid, m->uid);", "return uid;"),
 ("channels of every manifest", MAIN, "if (lcs_codes[i] != LCS_OK)\n\t\t\tcontinue;", "if (lcs_codes[i] != LCS_OK)\n\t\t\tchannels = ~0;"),
 # The calls.
 ("fan constructor widened", MAIN, "(fan) != 0 && (fan) != 1,", "(fan) > 2,"),
 ("sensor constructor widened", MAIN, "(sensor) != 3 && (sensor) != 4,", "(sensor) > 4,"),
 ("GameZone constructor widened", MAIN, "(method) != 8 && (method) != 9 && (method) != 18,", "(method) < 8 || (method) > 18,"),
 ("Other constructor widened", MAIN, "(id) != 0x04030001 && (id) != 0x04030002,", "(id) >> 24 != 4,"),
 ("another method called", MAIN, "{ LCS_IFACE_GZ, 18, 4, false,", "{ LCS_IFACE_GZ, 44, 4, false,"),
 ("another ID asked", MAIN, "{ 0x02, 0x00, 0x03, 0x04 }", "{ 0x04, 0x00, 0x03, 0x04 }"),
 ("another input length", MAIN, "{ LCS_IFACE_FAN, 7, 1, false, { 1 } }", "{ LCS_IFACE_FAN, 7, 4, false, { 1 } }"),
 ("call at init", MAIN, "\tlcs_index_close(index);\n\treturn 0;", "\tlcs_index_close(index);\n\tlong v;\n\tif (lcs_fans[0].channel)\n\t\tlcs_read(&lcs_fans[0], &v);\n\treturn 0;"),
 ("call at probe", MAIN, "\treturn PTR_ERR_OR_ZERO(hwmon);", "\tlcs_read(&lcs_fans[0], &(long){ 0 });\n\treturn PTR_ERR_OR_ZERO(hwmon);"),
 ("a setter of the WMI core named", MAIN, "static struct platform_device *lcs_device;", "static struct platform_device *lcs_device;\nextern int wmi_set_block(void);"),
 ("a parameter added", MAIN, "module_init(lcs_init);", "module_init(lcs_init);\n#define module_param(a, b, c)\nmodule_param(force, bool, 0444);"),
 ("a writable file", MAIN, "return lcs_reading_of(type, channel) ? 0444 : 0;", "return lcs_reading_of(type, channel) ? 0644 : 0;"),
 # When they are made.
 ("no cache", MAIN, "#define LCS_CACHE_MS		5000", "#define LCS_CACHE_MS		0"),
 ("errors not cached", MAIN, "if (!reading->valid || time_after_eq", "if (!reading->valid || reading->error || time_after_eq"),
 ("no gap between calls", MAIN, "#define LCS_GAP_MS		250", "#define LCS_GAP_MS		0"),
 ("gap from the start of a call", MAIN, "\tlcs_last_call = jiffies;", "\tlcs_last_call = jiffies - 3;"),
 ("slow calls not noticed", MAIN, "*slow = time_after(jiffies, start + msecs_to_jiffies(LCS_SLOW_MS));", "*slow = false;"),
 ("no back-off", MAIN, "\t\tkeep = LCS_BACKOFF_MS;\n", ""),
 ("no stop after slow calls", MAIN, "\t\t\tWRITE_ONCE(lcs_stopped, true);", "\t\t\t;"),
 ("stop ignored", MAIN, "\t\tif (lcs_stopped)\n\t\t\treturn -EIO;\n", ""),
 ("calls while asleep", MAIN, "\tif (lcs_asleep)\n\t\treturn -EAGAIN;\n", ""),
 ("no settling after a resume", MAIN, "\tlcs_settling = true;\n", ""),
 ("old values after a resume", MAIN, "\tif (!reading->error)\n\t\treading->valid = false;", ""),
 ("old temperatures after a resume", MAIN, "\t\tlcs_forget(&lcs_temps[i]);\n", ""),
 ("sleep does not wait for a call", MAIN, "guard(mutex)(&lcs_lock);\n\tlcs_asleep = true;", "lcs_asleep = true;"),
 ("back-off forgotten by a resume", MAIN, "\tif (!reading->error)\n\t\treading->valid = false;", "\treading->valid = false;"),
 ("suspended GPU asked", MAIN, "if (lcs_calls[reading->channel->call].dgpu && lcs_dgpu_suspended())", "if (0)"),
 ("PCI device kept", MAIN, "\t\t\tpci_dev_put(pdev);\n", ""),
 # The values.
 ("lower RPM bound removed", MAIN, "scaled < LCS_MIN_RPM || ", ""),
 ("upper RPM bound removed", MAIN, " || scaled > LCS_MAX_RPM", ""),
 ("temperature bound removed", MAIN, "\tif (scaled > LCS_MAX_CELSIUS)\n\t\treturn -EIO;\n", ""),
 ("0 degrees shown", MAIN, "\tif (!scaled)\n\t\treturn -ENODATA;\n", ""),
 ("short buffer read", MAIN, "obj->buffer.length >= sizeof(u32)", "obj->buffer.length"),
 ("string read as a number", MAIN, "obj->type == ACPI_TYPE_BUFFER && ", ""),
 ("large integer cut", MAIN, " && obj->integer.value <= U32_MAX", ""),
]

# Builds the module with one file changed and runs the test on it: the state ('built' and its
# exit code), the last line, and how many checks failed (None: the test did not get that far).
def run(name, text):
    with tempfile.TemporaryDirectory(prefix='legion-control-smut.') as tmp:
        for file in FILES:
            with open(os.path.join(tmp, file), 'w') as f:
                f.write(text if file == name else source[file])
        p = subprocess.run([os.path.join(here, 'run.sh'), tmp, '1000'], capture_output=True, text=True)
    lines = p.stdout.strip().splitlines()
    last = lines[-1] if lines else 'no output'
    m = re.fullmatch(r'\d+ checks, (\d+) failures', last)
    report = re.search(r'(AddressSanitizer: [\w-]+|runtime error: .{0,60}|Assertion .{0,60})', p.stderr)
    return '== built' in lines, p.returncode, last, int(m.group(1)) if m else None, report and report.group(1)

# A mutant is caught when the test is built and then fails checks or stops on a sanitizer's report
# or an assertion. It survives when the test passes, and it is broken when it does not build or
# ends in any other way; either one fails this script.
built, code, last, failures, _ = run(None, None)
print(f"{'unchanged module':40s} -> {last}", flush=True)
if not built or code != 0 or failures != 0:
    sys.exit("the test fails on the unchanged module; nothing to compare")
def one(mut):
    name, file, a, b = mut
    assert source[file].count(a) == 1, f"{name}: {source[file].count(a)} places"
    return name, run(file, source[file].replace(a, b))
survived, broken = [], []
with ThreadPoolExecutor(os.cpu_count() or 1) as pool:
    for name, (built, code, last, failures, report) in pool.map(one, muts):
        print(f"{name:40s} -> {last if failures is not None else report or last}", flush=True)
        if built and code == 0:
            survived.append(name)
        elif not built or not (failures or report):
            broken.append(name)
caught = len(muts) - len(survived) - len(broken)
print(f"{caught} of {len(muts)} mutants caught")
if survived:
    print("survived: " + ", ".join(survived))
if broken:
    print("broken (no failed check and no report): " + ", ".join(broken))
if survived or broken:
    sys.exit(1)
