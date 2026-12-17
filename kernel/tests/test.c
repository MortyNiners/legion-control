// SPDX-License-Identifier: GPL-2.0-only
/*
 * Userspace test of legion_control_wmi.c: the real module source against fake
 * kernel APIs and a simulated 82RG firmware (facts measured on that
 * laptop).
 */
#include "fake_kernel.h"

int fake_warns;
unsigned long jiffies = 100000;
bool fake_dmi_ok = true;

#include MODULE_SOURCE

/* ---- simulated firmware ------------------------------------------------- */

struct call { char iface; u32 method; u32 arg; size_t in_len; };
static struct call calls[256];
static int ncalls;
static int forbidden;

static struct {
	bool has_gz, has_cpu, has_gpu, has_table;
	/* GameZone */
	u32 sel, eff, ac, od, od_support, mux, mux_next, igpu_support, igps, dgdo, oc;
	u32 winkey, touchpad;
	u32 igpu_ret;
	/* CPU */
	u32 cpp1, cpp2, cpp3, cpp4, cgtc;
	/* GPU */
	u32 dtg1, ctg1, ctg2, ggtc, gpab, tgpp;
	/* fan */
	u32 fnst, fan_mode, ncmd;
	u8 table[10];
	u8 dmfs;
	/* fault injection */
	u32 slow_method;	/* GameZone getter that takes 2.5 s */
	u32 ignore_set;		/* setter that does nothing */
	u32 bad_ret_method;	/* setter that returns 7 */
	u32 cpu5_len;		/* CPU 5 buffer size override */
	bool setters_no_object;
} fw;

static void fw_reset(void)
{
	memset(&fw, 0, sizeof(fw));
	fw.has_gz = fw.has_cpu = fw.has_gpu = fw.has_table = true;
	fw.sel = 3; fw.eff = 3; fw.ac = 1; fw.od = 1; fw.od_support = 1;
	fw.mux = 0; fw.mux_next = 0; fw.igpu_support = 3; fw.dgdo = 1; fw.oc = 5;
	fw.ctg2 = 0x50; fw.dmfs = 9;
	ncalls = 0; forbidden = 0;
}

static void log_call(char iface, u32 method, u32 arg, size_t in_len)
{
	if (ncalls < (int)ARRAY_SIZE(calls))
		calls[ncalls++] = (struct call){ iface, method, arg, in_len };
}

static union acpi_object *obj_int(u64 v)
{
	union acpi_object *o = calloc(1, sizeof(*o));

	o->integer.type = ACPI_TYPE_INTEGER;
	o->integer.value = v;
	return o;
}

static union acpi_object *obj_buf(const u8 *data, u32 len)
{
	union acpi_object *o = calloc(1, sizeof(*o) + len);

	o->buffer.type = ACPI_TYPE_BUFFER;
	o->buffer.length = len;
	o->buffer.pointer = (u8 *)(o + 1);
	memcpy(o->buffer.pointer, data, len);
	return o;
}

static union acpi_object *u32buf(u32 a, u32 b, u32 c, u32 d)
{
	u8 x[16];

	put_unaligned_le32(a, x); put_unaligned_le32(b, x + 4);
	put_unaligned_le32(c, x + 8); put_unaligned_le32(d, x + 12);
	return obj_buf(x, 16);
}

static union acpi_object *set_ret(u32 method, u64 v)
{
	if (fw.bad_ret_method == method)
		return obj_int(7);
	return fw.setters_no_object ? NULL : obj_int(v);
}

static union acpi_object *fw_gz(u32 m, u32 arg)
{
	if (m == fw.slow_method)
		jiffies += 2500;
	if (m == fw.ignore_set)
		return set_ret(m, 0);
	switch (m) {
	case 4: return obj_int(fw.oc);
	case 22: fw.winkey = arg == 1; return set_ret(m, 0);
	case 23: return obj_int(fw.winkey);
	case 25: fw.touchpad = arg == 1; return set_ret(m, 0);
	case 26: return obj_int(fw.touchpad);
	case 40: return obj_int(2);
	case 41: return obj_int(fw.mux);
	case 42: if (arg <= 1) fw.mux_next = arg; return set_ret(m, 0);
	case 45: return obj_int(fw.sel);
	case 47: return obj_int(fw.ac);
	case 49: return obj_int(fw.od_support);
	case 50: return obj_int(fw.od);
	case 51: fw.od = arg == 1; return set_ret(m, 0);
	case 55: return obj_int(fw.eff);
	case 63: return obj_int(fw.igpu_support);
	case 65: fw.igps = arg & 3; return set_ret(m, fw.igpu_ret);
	case 66: fw.dgdo = arg; return set_ret(m, 0);
	}
	forbidden++;
	fprintf(stderr, "FORBIDDEN GZ %u\n", m);
	return NULL;
}

static union acpi_object *fw_cpu(u32 m, u32 arg)
{
	u8 b[20];

	if (fw.ignore_set == 1000 + m)
		return set_ret(m, 0);
	switch (m) {
	case 3: if (!fw.cpp1) fw.cpp1 = 54; return u32buf(fw.cpp1, 1, 30, 95);
	case 4: fw.cpp1 = arg; return set_ret(m, 0);
	case 5:
		if (!fw.cpp2) fw.cpp2 = 50;
		if (fw.cpu5_len) { u8 x[32] = { 50, 0, 0, 0, 1, 0, 0, 0, 15, 0, 0, 0, 90 }; return obj_buf(x, fw.cpu5_len); }
		return u32buf(fw.cpp2, 1, 15, 90);
	case 6: fw.cpp2 = arg; return set_ret(m, 0);
	case 8:
		if (!fw.cpp3) fw.cpp3 = 65;
		put_unaligned_le32(fw.cpp3, b); put_unaligned_le32(65, b + 4);
		put_unaligned_le32(1, b + 8); put_unaligned_le32(35, b + 12);
		put_unaligned_le32(95, b + 16);
		return obj_buf(b, 20);
	case 9: fw.cpp3 = arg; return set_ret(m, 0);
	case 10:
		if (!fw.cgtc) fw.cgtc = 90;
		b[0] = fw.cgtc; b[1] = 90; b[2] = 1; b[3] = 85; b[4] = 100;
		return obj_buf(b, 5);
	case 11: fw.cgtc = arg; return set_ret(m, 0);
	case 17: fw.cpp4 = arg; return set_ret(m, 0);
	}
	forbidden++;
	fprintf(stderr, "FORBIDDEN CPU %u\n", m);
	return NULL;
}

static union acpi_object *fw_gpu(u32 m, u32 arg)
{
	u8 b[5];

	switch (m) {
	case 3: if (!fw.dtg1) fw.dtg1 = 0x78; return u32buf(fw.dtg1 / 8, 5, 0, 15);
	case 4: fw.dtg1 = arg * 8; fw.gpab = arg; return set_ret(m, 0);
	case 5: if (!fw.ctg1) fw.ctg1 = fw.ctg2; return u32buf(fw.ctg1 / 8, 5, 0, fw.ctg2 / 8);
	case 6: fw.ctg1 = arg * 8; fw.tgpp = arg; return set_ret(m, 0);
	case 8:
		if (!fw.ggtc) fw.ggtc = 87;
		b[0] = fw.ggtc; b[1] = 87; b[2] = 1; b[3] = 76; b[4] = 87;
		return obj_buf(b, 5);
	case 9: fw.ggtc = arg; return set_ret(m, 0);
	}
	forbidden++;
	fprintf(stderr, "FORBIDDEN GPU %u\n", m);
	return NULL;
}

acpi_status wmi_evaluate_method(const char *guid, u8 instance, u32 method_id,
				const struct acpi_buffer *in, struct acpi_buffer *out)
{
	u32 arg;
	char iface;

	assert(instance == 0);
	assert(in && in->length == 4);
	assert(out && out->length == ACPI_ALLOCATE_BUFFER);
	arg = get_unaligned_le32(in->pointer);

	if (!strcmp(guid, LCW_GAMEZONE_GUID) && fw.has_gz)
		iface = 'G';
	else if (!strcmp(guid, LCW_CPU_METHOD_GUID) && fw.has_cpu)
		iface = 'C';
	else if (!strcmp(guid, LCW_GPU_METHOD_GUID) && fw.has_gpu)
		iface = 'P';
	else
		return AE_ERROR;

	log_call(iface, method_id, arg, in->length);
	out->pointer = iface == 'G' ? fw_gz(method_id, arg) :
		       iface == 'C' ? fw_cpu(method_id, arg) : fw_gpu(method_id, arg);
	out->length = 0;
	return AE_OK;
}

acpi_status wmi_query_block(const char *guid, u8 instance, struct acpi_buffer *out)
{
	u8 b[72] = { 0 };

	if (strcmp(guid, LCW_FAN_TABLE_GUID) || !fw.has_table || instance != 0)
		return AE_ERROR;
	log_call('T', 0, 0, 0);
	b[0x3c] = fw.dmfs;
	out->pointer = obj_buf(b, 72);
	return AE_OK;
}

bool wmi_has_guid(const char *guid)
{
	if (!strcmp(guid, LCW_GAMEZONE_GUID))
		return fw.has_gz;
	if (!strcmp(guid, LCW_CPU_METHOD_GUID))
		return fw.has_cpu;
	if (!strcmp(guid, LCW_GPU_METHOD_GUID))
		return fw.has_gpu;
	return false;
}

static u8 last_fan6[64];
static size_t last_fan6_len;

#ifdef LCW_FAKE_LINUX_7_1
int wmidev_invoke_method(struct wmi_device *wdev, u8 instance, u32 method_id,
			 const struct wmi_buffer *in, struct wmi_buffer *out, size_t min_size)
#else
int wmidev_invoke_method(struct wmi_device *wdev, u8 instance, u32 method_id,
			 const struct wmi_buffer *in, struct wmi_buffer *out)
#endif
{
	const u8 *d = in->data;
	u32 v = 0, arg = 0;
	bool has_ret = true;
	size_t i;

	assert(instance == 0);
#ifdef LCW_FAKE_LINUX_7_1
	/* No minimum: the module checks the result's size itself, as on 7.0. */
	assert(min_size == 0);
#endif
	for (i = 0; i < in->length && i < 4; i++)
		arg |= (u32)d[i] << (8 * i);
	log_call('F', method_id, arg, in->length);

	switch (method_id) {
	case 1: v = fw.fnst; break;
	case 2:
		if (fw.ignore_set != 1002)
			fw.fnst = arg == 1;
		has_ret = !fw.setters_no_object;
		break;
	case 6:
		assert(in->length >= 26);
		memcpy(last_fan6, d, in->length);
		last_fan6_len = in->length;
		for (i = 0; i < 10; i++)
			fw.table[i] = d[6 + 2 * i];
		if (d[0] >= 1 && d[0] <= 3)
			fw.fan_mode = d[0];
		fw.ncmd++;
		has_ret = !fw.setters_no_object;
		if (fw.bad_ret_method == 1006) { has_ret = true; v = 7; }
		break;
	case 7: assert(arg <= 1); v = 1900 + arg * 100; break;
	case 8: assert(arg == 3 || arg == 4); v = arg == 3 ? 62 : 0; break;
	default:
		forbidden++;
		fprintf(stderr, "FORBIDDEN FAN %u\n", method_id);
		has_ret = false;
	}

	if (!has_ret) {
		out->length = 0;
		out->data = NULL;
		return 0;
	}
	out->length = 4;
	out->data = malloc(4);
	put_unaligned_le32(v, out->data);
	return 0;
}

static struct device fake_hwmon_dev;

struct device *devm_hwmon_device_register_with_info(struct device *dev, const char *name, void *drvdata,
						    const struct hwmon_chip_info *info,
						    const struct attribute_group **groups)
{
	fake_hwmon_dev.driver_data = drvdata;
	return &fake_hwmon_dev;
}

/* ---- test helpers ------------------------------------------------------- */

static int failures, checks;

#define CHECK(cond) do {							\
	checks++;								\
	if (!(cond)) {								\
		failures++;							\
		fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond);	\
	}									\
} while (0)

static struct wmi_device wdev;
static char out[PAGE_SIZE];

static struct lcw_priv *probe(void)
{
	memset(&wdev, 0, sizeof(wdev));
	CHECK(lcw_probe(&wdev, NULL) == 0);
	return dev_get_drvdata(&wdev.dev);
}

static bool visible(struct lcw_attr *a)
{
	return lcw_fw_visible(&wdev.dev.kobj, &a->dev_attr.attr, 0) != 0;
}

static ssize_t show(struct lcw_attr *a)
{
	ssize_t r;

	memset(out, 0, sizeof(out));
	CHECK(!lcw_fw_mutex.locked);
	r = a->dev_attr.show(&wdev.dev, &a->dev_attr, out);
	CHECK(!lcw_fw_mutex.locked);
	return r;
}

static ssize_t store(struct lcw_attr *a, const char *s)
{
	ssize_t r;

	CHECK(!lcw_fw_mutex.locked);
	r = a->dev_attr.store(&wdev.dev, &a->dev_attr, s, strlen(s));
	CHECK(!lcw_fw_mutex.locked);
	return r;
}

static bool called(char iface, u32 method)
{
	int i;

	for (i = 0; i < ncalls; i++)
		if (calls[i].iface == iface && calls[i].method == method)
			return true;
	return false;
}

/* Compares the call log with "G47 C5 P8 C17=45 ..." (=arg only checked when given). */
static bool seq(const char *expect)
{
	char buf[512], *p = buf, *tok;
	int i = 0;

	snprintf(buf, sizeof(buf), "%s", expect);
	while ((tok = strsep(&p, " "))) {
		char iface = tok[0];
		u32 m = strtoul(tok + 1, &tok, 10);

		if (i >= ncalls || calls[i].iface != iface || calls[i].method != m)
			goto bad;
		if (*tok == '=' && calls[i].arg != strtoul(tok + 1, NULL, 10))
			goto bad;
		i++;
	}
	if (i == ncalls)
		return true;
bad:
	fprintf(stderr, "  expected: %s\n  got:     ", expect);
	for (i = 0; i < ncalls; i++)
		fprintf(stderr, " %c%u=%u", calls[i].iface, calls[i].method, calls[i].arg);
	fprintf(stderr, "\n");
	return false;
}

static void custom_on(void) { fw.sel = 0xff; fw.eff = 3; }

/* ---- tests -------------------------------------------------------------- */

static void test_probe_visibility(void)
{
	struct attribute **a;
	struct lcw_priv *priv;

	fw_reset();
	priv = probe();
	CHECK(priv->dmfs == 9);
	for (a = lcw_fw_attrs; *a; a++)
		CHECK(lcw_fw_visible(&wdev.dev.kobj, *a, 0) == (*a)->mode);
	/* probe makes only constant getters and the table read */
	CHECK(seq("G49 G40 G63 T0"));
	CHECK(!forbidden);

	/* modes */
	CHECK(lcw_attr_custom_prepare.dev_attr.attr.mode == 0200);
	CHECK(lcw_attr_dgpu_notify.dev_attr.attr.mode == 0200);
	CHECK(lcw_attr_fan_curve_min.dev_attr.attr.mode == 0444);
	CHECK(lcw_attr_gpu_ctgp_range.dev_attr.attr.mode == 0444);
	CHECK(lcw_attr_gpu_ctgp.dev_attr.attr.mode == 0644);
	CHECK(!strcmp(lcw_attr_gpu_temp_limit_range.dev_attr.attr.name, "gpu_temp_limit_range"));
	CHECK(!strcmp(lcw_attr_fan_fullspeed.dev_attr.attr.name, "fan_fullspeed"));

	/* no overdrive, no MUX/iGPU, bad DMFS, no CPU interface */
	fw_reset();
	fw.od_support = 0; fw.igpu_support = 1; fw.dmfs = 7; fw.has_cpu = false;
	probe();
	CHECK(!visible(&lcw_attr_panel_overdrive));
	CHECK(!visible(&lcw_attr_igpu_mode));
	CHECK(!visible(&lcw_attr_dgpu_notify));
	CHECK(visible(&lcw_attr_gpu_mux));
	CHECK(!visible(&lcw_attr_fan_curve));
	CHECK(!visible(&lcw_attr_fan_curve_min));
	CHECK(!visible(&lcw_attr_ppt_pl1_spl));
	CHECK(!visible(&lcw_attr_cpu_temp_range));
	CHECK(visible(&lcw_attr_gpu_ppab));
	CHECK(!visible(&lcw_attr_custom_prepare));
	CHECK(visible(&lcw_attr_fan_fullspeed));

	/* no GameZone */
	fw_reset();
	fw.has_gz = false; fw.dmfs = 11;
	probe();
	CHECK(seq("T0"));
	CHECK(!visible(&lcw_attr_thermal_mode_selected));
	CHECK(!visible(&lcw_attr_win_key_lock));
	CHECK(!visible(&lcw_attr_gpu_mux));
	CHECK(!visible(&lcw_attr_custom_prepare));
	CHECK(!visible(&lcw_attr_fan_curve));
	CHECK(visible(&lcw_attr_fan_fullspeed));

	/* not allowlisted: no firmware call at all */
	fw_reset();
	fake_dmi_ok = false;
	CHECK(lcw_probe(&wdev, NULL) == -ENODEV);
	CHECK(ncalls == 0);
	fake_dmi_ok = true;
}

static void test_status_reads(void)
{
	fw_reset();
	probe();

	fw.sel = 3; fw.eff = 3;
	CHECK(show(&lcw_attr_thermal_mode_selected) == 2 && !strcmp(out, "3\n"));
	fw.sel = 0xff; fw.eff = 2;
	CHECK(show(&lcw_attr_thermal_mode_selected) > 0 && !strcmp(out, "255\n"));
	CHECK(show(&lcw_attr_thermal_mode_effective) > 0 && !strcmp(out, "2\n"));
	fw.sel = 0;
	CHECK(show(&lcw_attr_thermal_mode_selected) == -EIO);
	fw.eff = 0xff;
	CHECK(show(&lcw_attr_thermal_mode_effective) == -EIO);

	fw.ac = 1;
	CHECK(show(&lcw_attr_ac_full_power) > 0 && !strcmp(out, "1\n"));
	fw.ac = 2;
	CHECK(show(&lcw_attr_ac_full_power) > 0 && !strcmp(out, "0\n"));
	fw.ac = 0;
	CHECK(show(&lcw_attr_ac_full_power) == -EIO);

	CHECK(show(&lcw_attr_gpu_oc_supported) > 0 && !strcmp(out, "1\n"));
	fw.oc = 0;
	CHECK(show(&lcw_attr_gpu_oc_supported) > 0 && !strcmp(out, "0\n"));

	/* a slow getter (EC mutex timeout) is an error, not 0 */
	fw.sel = 3;
	fw.slow_method = 45;
	CHECK(show(&lcw_attr_thermal_mode_selected) == -EIO);
	fw.slow_method = 0;

	/* hwmon untouched */
	{
		long v;

		CHECK(lcw_hwmon_read(&fake_hwmon_dev, hwmon_fan, hwmon_fan_input, 1, &v) == 0 && v == 2000);
		CHECK(lcw_hwmon_read(&fake_hwmon_dev, hwmon_temp, hwmon_temp_input, 0, &v) == 0 && v == 62000);
		CHECK(lcw_hwmon_read(&fake_hwmon_dev, hwmon_temp, hwmon_temp_input, 1, &v) == -ENODATA);
	}
	CHECK(!forbidden);
}

static void test_locks_overdrive(void)
{
	fw_reset();
	probe();

	ncalls = 0;
	CHECK(store(&lcw_attr_win_key_lock, "1\n") == 2);
	CHECK(seq("G22=1 G23"));
	CHECK(show(&lcw_attr_win_key_lock) > 0 && !strcmp(out, "1\n"));
	ncalls = 0;
	CHECK(store(&lcw_attr_touchpad_lock, "1") == 1);
	CHECK(seq("G25=1 G26"));
	CHECK(store(&lcw_attr_touchpad_lock, "x") == -EINVAL);

	ncalls = 0;
	CHECK(store(&lcw_attr_panel_overdrive, "0\n") == 2);
	CHECK(seq("G51=0 G50"));
	CHECK(fw.od == 0);
	CHECK(show(&lcw_attr_panel_overdrive) > 0 && !strcmp(out, "0\n"));
	ncalls = 0;
	CHECK(store(&lcw_attr_panel_overdrive, "1\n") == 2);
	CHECK(fw.od == 1);
	CHECK(store(&lcw_attr_panel_overdrive, "2") == -EINVAL);

	/* firmware ignores the write: 5 read-backs, then EIO */
	fw.ignore_set = 51;
	ncalls = 0;
	CHECK(store(&lcw_attr_panel_overdrive, "0") == -EIO);
	CHECK(seq("G51=0 G50 G50 G50 G50 G50"));
	fw.ignore_set = 0;

	/* a setter returning a non-zero integer is an error */
	fw.bad_ret_method = 51;
	CHECK(store(&lcw_attr_panel_overdrive, "1") == -EIO);
	fw.bad_ret_method = 0;

	/* no object from a setter is fine */
	fw.setters_no_object = true;
	CHECK(store(&lcw_attr_panel_overdrive, "1") == 1);
	fw.setters_no_object = false;
	CHECK(!forbidden);
}

static void test_fullspeed(void)
{
	struct lcw_priv *priv;
	u32 v;

	fw_reset();
	priv = probe();

	/* prime the hwmon cache with 0 */
	CHECK(lcw_read(priv, LCW_FULLSPEED, &v) == 0 && v == 0);
	ncalls = 0;
	CHECK(store(&lcw_attr_fan_fullspeed, "1\n") == 2);
	CHECK(seq("F2=1 F1"));
	CHECK(calls[0].in_len == 4);
	CHECK(fw.fnst == 1);
	/* the cache was invalidated: hwmon sees the new state at once */
	CHECK(fan_fullspeed_show(&fake_hwmon_dev, &dev_attr_fan_fullspeed, out) > 0 && !strcmp(out, "1\n"));
	CHECK(show(&lcw_attr_fan_fullspeed) > 0 && !strcmp(out, "1\n"));
	CHECK(store(&lcw_attr_fan_fullspeed, "0") == 1 && fw.fnst == 0);
	CHECK(store(&lcw_attr_fan_fullspeed, "maybe") == -EINVAL);

	fw.ignore_set = 1002;
	CHECK(store(&lcw_attr_fan_fullspeed, "1") == -EIO);
	fw.ignore_set = 0;
	fw.setters_no_object = true;
	CHECK(store(&lcw_attr_fan_fullspeed, "1") == 1 && fw.fnst == 1);
	CHECK(!forbidden);
}

static void test_fan_curve(void)
{
	static const u8 expect[64] = {
		2, 1, 10, 0, 0, 0,
		1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0, 7, 0, 8, 0, 9, 0, 10, 0,
	};

	fw_reset();
	probe();

	CHECK(show(&lcw_attr_fan_curve_min) > 0 && !strcmp(out, "1 2 3 4 5 6 7 8 9 9\n"));
	CHECK(show(&lcw_attr_fan_curve) == -ENODATA);

	/* validation happens before any firmware call */
	ncalls = 0;
	CHECK(store(&lcw_attr_fan_curve, "0 1 2 3 4 5 6 7 8 9 9") == -EINVAL);	/* mode 0 */
	CHECK(store(&lcw_attr_fan_curve, "4 1 2 3 4 5 6 7 8 9 9") == -EINVAL);	/* mode 4 */
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 5 6 7 8 8 9") == -EINVAL);	/* L9 < 9 */
	CHECK(store(&lcw_attr_fan_curve, "2 0 2 3 4 5 6 7 8 9 9") == -EINVAL);	/* L1 < 1 */
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 6 5 7 8 9 9") == -EINVAL);	/* decreasing */
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 5 9 7 8 9 9") == -EINVAL);	/* decreasing, >= min */
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 5 6 7 8 9 11") == -EINVAL);	/* > 10 */
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 5 6 7 8 9") == -EINVAL);	/* 10 numbers */
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 5 6 7 8 9 9 9") == -EINVAL);	/* 12 numbers */
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 5 6 7 8 9 x") == -EINVAL);
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 5 6 7 8 9 -9") == -EINVAL);
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 5 6 7 8 9 4294967306") == -EINVAL);
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 5 6 7 8 9\n9") == -EINVAL);
	CHECK(store(&lcw_attr_fan_curve, "") == -EINVAL);
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 5 6 7 8 9 0x9") == -EINVAL);
	CHECK(ncalls == 0);

	/* not in custom (stock performance, and custom armed on battery) */
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 5 6 7 8 9 9\n") == -EBUSY);
	fw.sel = 0xff; fw.eff = 2;
	ncalls = 0;
	CHECK(store(&lcw_attr_fan_curve, "2 1 2 3 4 5 6 7 8 9 9\n") == -EBUSY);
	CHECK(seq("G45 G55"));
	CHECK(fw.ncmd == 0);

	custom_on();
	fw.fnst = 1;
	ncalls = 0;
	CHECK(store(&lcw_attr_fan_curve, " 2  1 2 3 4 5 6 7 8 9\t10 \n") > 0);
	CHECK(seq("G45 G55 F2=0 F1 F6"));
	CHECK(fw.fnst == 0);
	CHECK(last_fan6_len == 64);
	CHECK(!memcmp(last_fan6, expect, 64));
	CHECK(fw.fan_mode == 2 && fw.ncmd == 1);
	CHECK(show(&lcw_attr_fan_curve) > 0 && !strcmp(out, "2 1 2 3 4 5 6 7 8 9 10\n"));

	/* full speed cannot be cleared: no table write, old curve kept */
	fw.ignore_set = 1002;
	fw.fnst = 1;
	ncalls = 0;
	CHECK(store(&lcw_attr_fan_curve, "3 5 5 5 5 5 6 7 8 9 9") == -EIO);
	CHECK(!called('F', 6));
	CHECK(show(&lcw_attr_fan_curve) > 0 && !strcmp(out, "2 1 2 3 4 5 6 7 8 9 10\n"));
	fw.ignore_set = 0;

	/* another valid curve */
	CHECK(store(&lcw_attr_fan_curve, "3 5 5 5 5 5 6 7 8 9 9") > 0);
	CHECK(fw.ncmd == 2 && fw.fan_mode == 3 && fw.table[0] == 5);
	CHECK(show(&lcw_attr_fan_curve) > 0 && !strcmp(out, "3 5 5 5 5 5 6 7 8 9 9\n"));

	/* table write fails: curve unknown */
	fw.bad_ret_method = 1006;
	CHECK(store(&lcw_attr_fan_curve, "1 9 9 9 9 9 9 9 9 9 10") == -EIO);
	CHECK(show(&lcw_attr_fan_curve) == -ENODATA);
	fw.bad_ret_method = 0;

	/* custom check failing on a getter error */
	fw.slow_method = 55;
	CHECK(store(&lcw_attr_fan_curve, "1 9 9 9 9 9 9 9 9 9 10") == -EIO);
	fw.slow_method = 0;
	CHECK(!forbidden);
}

static void test_limits(void)
{
	struct lcw_priv *priv;

	fw_reset();
	priv = probe();
	(void)priv;

	CHECK(show(&lcw_attr_ppt_pl1_spl_range) > 0 && !strcmp(out, "15 90 1\n"));
	CHECK(show(&lcw_attr_ppt_pl2_sppt_range) > 0 && !strcmp(out, "30 95 1\n"));
	CHECK(show(&lcw_attr_ppt_pl3_fppt_range) > 0 && !strcmp(out, "35 95 1\n"));
	CHECK(show(&lcw_attr_cpu_temp_range) > 0 && !strcmp(out, "85 100 1\n"));
	CHECK(show(&lcw_attr_gpu_ctgp_range) > 0 && !strcmp(out, "0 10 5\n"));
	CHECK(show(&lcw_attr_gpu_ppab_range) > 0 && !strcmp(out, "0 15 5\n"));
	CHECK(show(&lcw_attr_gpu_temp_limit_range) > 0 && !strcmp(out, "76 87 1\n"));
	CHECK(show(&lcw_attr_ppt_pl3_fppt) > 0 && !strcmp(out, "65\n"));
	CHECK(show(&lcw_attr_cpu_temp) > 0 && !strcmp(out, "90\n"));

	/* range and step, before the mode check */
	ncalls = 0;
	CHECK(store(&lcw_attr_ppt_pl1_spl, "14") == -EINVAL);
	CHECK(store(&lcw_attr_ppt_pl1_spl, "91") == -EINVAL);
	CHECK(store(&lcw_attr_gpu_ctgp, "3") == -EINVAL);
	CHECK(store(&lcw_attr_gpu_ctgp, "15") == -EINVAL);
	CHECK(store(&lcw_attr_gpu_temp_limit, "75") == -EINVAL);
	CHECK(store(&lcw_attr_cpu_temp, "abc") == -EINVAL);
	CHECK(store(&lcw_attr_cpu_temp, "99999999999") == -EINVAL);
	CHECK(!called('C', 6) && !called('P', 6) && !called('P', 9) && !called('C', 11));

	/* not custom */
	CHECK(store(&lcw_attr_ppt_pl1_spl, "80") == -EBUSY);
	CHECK(!called('C', 6));

	custom_on();
	ncalls = 0;
	CHECK(store(&lcw_attr_ppt_pl1_spl, "80\n") == 3);
	CHECK(seq("C5 G45 G55 C6=80 C5"));
	CHECK(fw.cpp2 == 80);
	CHECK(show(&lcw_attr_ppt_pl1_spl) > 0 && !strcmp(out, "80\n"));
	CHECK(store(&lcw_attr_ppt_pl3_fppt, "95") == 2 && fw.cpp3 == 95);
	CHECK(store(&lcw_attr_cpu_temp, "95") == 2 && fw.cgtc == 95);
	CHECK(store(&lcw_attr_gpu_temp_limit, "80") == 2 && fw.ggtc == 80);
	CHECK(store(&lcw_attr_gpu_ctgp, "5") == 1 && fw.tgpp == 5);

	/* 0 W: the getter reports the maximum for an empty slot */
	ncalls = 0;
	CHECK(store(&lcw_attr_gpu_ppab, "0") == 1);
	CHECK(fw.gpab == 0);
	CHECK(seq("P3 G45 G55 P4=0 P3"));
	CHECK(show(&lcw_attr_gpu_ppab) > 0 && !strcmp(out, "0\n"));
	CHECK(store(&lcw_attr_gpu_ctgp, "0") == 1 && fw.tgpp == 0);
	CHECK(show(&lcw_attr_gpu_ctgp) > 0 && !strcmp(out, "0\n"));
	CHECK(store(&lcw_attr_gpu_ppab, "10") == 2 && fw.gpab == 10);
	CHECK(show(&lcw_attr_gpu_ppab) > 0 && !strcmp(out, "10\n"));

	/* setter ignored: EIO after 5 read-backs */
	fw.ignore_set = 1006;
	ncalls = 0;
	CHECK(store(&lcw_attr_ppt_pl1_spl, "60") == -EIO);
	CHECK(seq("C5 G45 G55 C6=60 C5 C5 C5 C5 C5"));
	fw.ignore_set = 0;

	/* broken getter layout */
	fw.cpu5_len = 12;
	CHECK(show(&lcw_attr_ppt_pl1_spl) == -EIO);
	CHECK(show(&lcw_attr_ppt_pl1_spl_range) == -EIO);
	CHECK(store(&lcw_attr_ppt_pl1_spl, "50") == -EIO);
	fw.cpu5_len = 20;
	CHECK(show(&lcw_attr_ppt_pl1_spl_range) == -EIO);
	fw.cpu5_len = 16;
	CHECK(show(&lcw_attr_ppt_pl1_spl_range) > 0 && !strcmp(out, "15 90 1\n"));
	fw.cpu5_len = 0;
	CHECK(!forbidden);
}

static void test_custom_prepare(void)
{
	struct lcw_priv *priv;

	fw_reset();
	priv = probe();
	(void)priv;

	CHECK(store(&lcw_attr_custom_prepare, "0") == -EINVAL);
	CHECK(store(&lcw_attr_custom_prepare, "2") == -EINVAL);
	CHECK(store(&lcw_attr_custom_prepare, "yes") == -EINVAL);

	fw.ac = 2;
	ncalls = 0;
	CHECK(store(&lcw_attr_custom_prepare, "1\n") == -EAGAIN);
	CHECK(seq("G47"));
	fw.ac = 0;
	CHECK(store(&lcw_attr_custom_prepare, "1\n") == -EIO);

	/* fresh boot: every slot empty */
	fw.ac = 1;
	ncalls = 0;
	CHECK(store(&lcw_attr_custom_prepare, "1\n") == 2);
	CHECK(seq("G47 C5 P8 C17=45 P5 P6=10 P5 P3 P4=15 P3"));
	CHECK(fw.cpp2 == 50 && fw.ggtc == 87 && fw.cpp4 == 45);
	CHECK(fw.tgpp == 10 && fw.gpab == 15);
	/* the mode itself is untouched */
	CHECK(fw.sel == 3 && fw.eff == 3);

	/* a previously written 0 W boost is preserved by prepare */
	custom_on();
	CHECK(store(&lcw_attr_gpu_ppab, "0") == 1);
	ncalls = 0;
	CHECK(store(&lcw_attr_custom_prepare, "1") == 1);
	CHECK(seq("G47 C5 P8 C17=45 P5 P6=10 P5 P3 P4=0 P3"));
	CHECK(fw.gpab == 0);

	/* a reported value outside its own range is a firmware error */
	fw.ctg1 = 15 * 8;
	ncalls = 0;
	CHECK(store(&lcw_attr_custom_prepare, "1") == -EIO);
	CHECK(!called('P', 6) && !called('P', 4));

	CHECK(!called('C', 16));
	CHECK(!forbidden);
}

static void test_gpu_modes(void)
{
	struct lcw_priv *priv;

	fw_reset();
	priv = probe();

	CHECK(show(&lcw_attr_gpu_mux) > 0 && !strcmp(out, "0\n"));
	ncalls = 0;
	CHECK(store(&lcw_attr_gpu_mux, "1\n") == 2);
	CHECK(seq("G42=1"));
	CHECK(fw.mux_next == 1);
	/* still the running boot's value */
	CHECK(show(&lcw_attr_gpu_mux) > 0 && !strcmp(out, "0\n"));

	CHECK(show(&lcw_attr_igpu_mode) == -ENODATA);
	ncalls = 0;
	CHECK(store(&lcw_attr_gpu_mux, "0") == 1);
	CHECK(seq("G65=0 G42=0"));
	CHECK(show(&lcw_attr_igpu_mode) > 0 && !strcmp(out, "0\n"));
	CHECK(store(&lcw_attr_gpu_mux, "2") == -EINVAL);

	ncalls = 0;
	CHECK(store(&lcw_attr_igpu_mode, "1") == 1);
	CHECK(seq("G41 G65=1"));
	CHECK(fw.igps == 1);
	CHECK(show(&lcw_attr_igpu_mode) > 0 && !strcmp(out, "1\n"));
	fw.igpu_ret = 1;	/* ejected now */
	CHECK(store(&lcw_attr_igpu_mode, "2") == 1 && fw.igps == 2);
	CHECK(store(&lcw_attr_igpu_mode, "3") == -EINVAL);
	/* dGPU only while an iGPU mode may have detached the dGPU: refused */
	ncalls = 0;
	CHECK(store(&lcw_attr_gpu_mux, "1") == -EBUSY);
	CHECK(ncalls == 0);

	/* dGPU-only boot: iGPU modes refused */
	fw.mux = 1;
	ncalls = 0;
	CHECK(store(&lcw_attr_igpu_mode, "0") == -EBUSY);
	CHECK(seq("G41"));
	CHECK(show(&lcw_attr_gpu_mux) > 0 && !strcmp(out, "1\n"));

	ncalls = 0;
	CHECK(store(&lcw_attr_dgpu_notify, "0\n") == 2);
	CHECK(seq("G66=0"));
	CHECK(store(&lcw_attr_dgpu_notify, "2") == -EINVAL);

	/* a GZ 65 failure leaves the mode unknown and skips the MUX write */
	fw.bad_ret_method = 65;
	ncalls = 0;
	CHECK(store(&lcw_attr_gpu_mux, "0") == -EIO);
	CHECK(seq("G65=0"));
	CHECK(show(&lcw_attr_igpu_mode) == -ENODATA);
	fw.bad_ret_method = 0;

	/* without iGPU modes, hybrid is just GZ 42(0) */
	fw_reset();
	fw.igpu_support = 2;
	probe();
	ncalls = 0;
	CHECK(store(&lcw_attr_gpu_mux, "0") == 1);
	CHECK(seq("G42=0"));
	CHECK(!called('G', 64));
	CHECK(!forbidden);
	(void)priv;
}

static void test_parse_list(void)
{
	u32 v[3];

	CHECK(lcw_parse_list("1 2 3", 5, v, 3) == 0 && v[0] == 1 && v[2] == 3);
	CHECK(lcw_parse_list("1 2 3\n", 6, v, 3) == 0);
	CHECK(lcw_parse_list("1 2", 3, v, 3) == -EINVAL);
	CHECK(lcw_parse_list("1 2 3 4", 7, v, 3) == -EINVAL);
	CHECK(lcw_parse_list("1,2,3", 5, v, 3) == -EINVAL);
	{
		char big[200];

		memset(big, ' ', sizeof(big));
		big[0] = '1'; big[100] = '2'; big[198] = '3'; big[199] = 0;
		CHECK(lcw_parse_list(big, 199, v, 3) == -EINVAL);
	}
}

int main(void)
{
	test_probe_visibility();
	test_status_reads();
	test_locks_overdrive();
	test_fullspeed();
	test_fan_curve();
	test_limits();
	test_custom_prepare();
	test_gpu_modes();
	test_parse_list();

	CHECK(fake_warns == 0);
	printf("%d checks, %d failures\n", checks, failures);
	return failures ? 1 : 0;
}
