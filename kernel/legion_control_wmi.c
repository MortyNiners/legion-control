// SPDX-License-Identifier: GPL-2.0-only
/*
 * Legion Control WMI driver: fan and EC temperature sensors, and firmware
 * settings of Lenovo Legion laptops that the mainline drivers do not cover.
 *
 * Unofficial and not affiliated with Lenovo. Written from interoperability
 * facts (GUIDs, method IDs, encodings) only; no Lenovo code or text is included.
 *
 * Sensors: three getters of the fan WMI interface, cached and exposed
 * through a hwmon device named "legion_control" (see lcw_queries).
 *
 * Settings: attributes on the fan WMI device itself, at the fixed path
 * /sys/bus/wmi/devices/<fan GUID>/ (see lcw_fw_attrs). Every firmware call
 * they can make is listed in a constant table with compile-time method IDs
 * (lcw_fw_calls, plus the two fan setters of lcw_fan_set()). User input is
 * parsed and range-checked here and never passed through; every setter that
 * has a getter is read back; one module mutex serialises each set and its
 * read-back. The whole set was checked against the 82RG firmware (see
 * lcw_allowlist).
 */

#include <linux/acpi.h>
#include <linux/bitops.h>
#include <linux/build_bug.h>
#include <linux/cleanup.h>
#include <linux/delay.h>
#include <linux/device.h>
#include <linux/dmi.h>
#include <linux/err.h>
#include <linux/hwmon.h>
#include <linux/jiffies.h>
#include <linux/kstrtox.h>
#include <linux/minmax.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/sysfs.h>
#include <linux/types.h>
#include <linux/unaligned.h>
#include <linux/units.h>
#include <linux/version.h>
#include <linux/wmi.h>

#define LCW_FAN_METHOD_GUID	"92549549-4BDE-4F06-AC04-CE8BF898DBAA"
/*
 * GameZone method interface. Another driver (lenovo-wmi-gamezone) is bound
 * to it, so it is called by GUID instead of through a wmi_device.
 */
#define LCW_GAMEZONE_GUID	"887B54E3-DDDC-4B2C-8B88-68A26A8835D0"
/* CPU and GPU limit method interfaces: unbound, called by GUID. */
#define LCW_CPU_METHOD_GUID	"14AFD777-106F-4C9B-B334-D388DC7809BE"
#define LCW_GPU_METHOD_GUID	"DA7547F1-824D-405F-BE79-D9903E29CED7"
/* Fan table data block (read once at probe, for the curve minimums). */
#define LCW_FAN_TABLE_GUID	"87FB2A6D-D802-48E7-9208-4576C5F5C8D8"
#define LCW_HWMON_NAME		"legion_control"

/*
 * Every call goes through the EC, and the full-speed getter also takes the
 * firmware's EC mutex, which a thermal-mode switch holds for over a second.
 * Each reading is therefore served from a cache for at least this long.
 */
#define LCW_CACHE_MS		1000

/*
 * Firmware handlers that wait for the EC mutex (up to ~41 s) skip their work
 * when the wait times out, and a getter then returns an implicit integer 0.
 * Any call slower than this is therefore an error, not a value.
 */
#define LCW_SLOW_MS		2000

/* Read-back after a setter: up to this many getter calls, this far apart. */
#define LCW_READBACK_TRIES	5
#define LCW_READBACK_GAP_MS	100

/* Method IDs of the fan WMI interface used by this driver (instance 0). */
#define LCW_METHOD_FULLSPEED_GET	1
#define LCW_METHOD_FULLSPEED_SET	2
#define LCW_METHOD_FAN_TABLE_SET	6
#define LCW_METHOD_FAN_RPM		7
#define LCW_METHOD_SENSOR_TEMP		8

enum lcw_reading {
	LCW_FAN1,
	LCW_FAN2,
	LCW_TEMP_CPU,
	LCW_TEMP_GPU,
	LCW_FULLSPEED,
	LCW_NUM_READINGS,
};

/**
 * struct lcw_query - one firmware getter call
 * @method: WMI method ID
 * @arg:    argument byte (fan or sensor ID; 0 for the full-speed flag)
 * @in_len: input buffer length in bytes, zero-padded after @arg
 */
struct lcw_query {
	u32 method;
	u8 arg;
	u8 in_len;
};

/*
 * The fan WMI interface mixes getters and setters, and its firmware handler
 * does not validate arguments:
 *
 *  - method 2 (set full speed) writes the EC; method 6 (set fan table)
 *    writes the curve to the EC and then sends an EC command, even for an
 *    invalid mode, and a bad curve can overheat the machine. Both are issued
 *    only through lcw_fan_set(), with buffers built from validated values
 *    (lcw_fullspeed_write(), fan_curve_store());
 *  - methods 3, 4, 5 and 9 are not implemented (no return object);
 *  - method 7 handles only fan IDs 0/1 and method 8 only sensor IDs 3/4.
 *    Any other ID makes the AML release the EC mutex without acquiring it.
 *
 * lcw_queries[] is the complete list of getter calls on this interface and
 * must contain only these getters, built with the constructors below, which
 * reject any other ID at compile time.
 */
#define LCW_QUERY_FULLSPEED_GET	{ LCW_METHOD_FULLSPEED_GET, 0, 4 }
#define LCW_QUERY_FAN_RPM(fan)						\
	{ LCW_METHOD_FAN_RPM,						\
	  (fan) + BUILD_BUG_ON_ZERO((fan) != 0 && (fan) != 1,		\
				    "fan method: only fan IDs 0 and 1"), 1 }
#define LCW_QUERY_SENSOR_TEMP(sensor)					\
	{ LCW_METHOD_SENSOR_TEMP,					\
	  (sensor) + BUILD_BUG_ON_ZERO((sensor) != 3 && (sensor) != 4,	\
				       "sensor method: only sensor IDs 3 and 4"), 1 }

static const struct lcw_query lcw_queries[LCW_NUM_READINGS] = {
	[LCW_FAN1]	= LCW_QUERY_FAN_RPM(0),
	[LCW_FAN2]	= LCW_QUERY_FAN_RPM(1),
	[LCW_TEMP_CPU]	= LCW_QUERY_SENSOR_TEMP(3),
	[LCW_TEMP_GPU]	= LCW_QUERY_SENSOR_TEMP(4),
	[LCW_FULLSPEED]	= LCW_QUERY_FULLSPEED_GET,
};

static const enum lcw_reading lcw_fan_readings[] = { LCW_FAN1, LCW_FAN2 };
static const char * const lcw_fan_labels[] = { "Fan 1", "Fan 2" };

static const enum lcw_reading lcw_temp_readings[] = { LCW_TEMP_CPU, LCW_TEMP_GPU };
static const char * const lcw_temp_labels[] = { "EC CPU", "EC GPU" };

/*
 * GameZone, CPU and GPU method interfaces (instance 0, u32 little-endian
 * argument). Their firmware handlers validate nothing:
 *
 *  - the CPU and GPU setters pass the value straight to the SMU or to the
 *    GPU driver's platform interface, in any thermal mode;
 *  - the CPU and GPU getters write a default into an empty (0) firmware slot
 *    before reporting it. This makes no SMU call and is harmless;
 *  - a handler without a matching branch, or whose EC mutex wait timed out,
 *    returns an implicit integer 0 (LCW_SLOW_MS).
 *
 * lcw_fw_calls[] is the complete list of calls on these interfaces. The
 * constructors accept only the method IDs below, at compile time; getters
 * are always called with a zero argument. Deliberately never called:
 * CPU 1, 2, 14 and 16 (CPU 16 hits an AML error on the 82RG after a partial
 * write, CPU 1 returns holding the EC mutex), GameZone 44 (the thermal mode
 * belongs to platform_profile of lenovo-wmi-gamezone), 54, 57, 64 (returns
 * holding the EC mutex) and 68.
 */
enum lcw_iface { LCW_IF_GZ, LCW_IF_CPU, LCW_IF_GPU };

static const char * const lcw_iface_guid[] = {
	[LCW_IF_GZ]	= LCW_GAMEZONE_GUID,
	[LCW_IF_CPU]	= LCW_CPU_METHOD_GUID,
	[LCW_IF_GPU]	= LCW_GPU_METHOD_GUID,
};

enum lcw_fw_kind {
	LCW_GET_INT,	/* returns an integer */
	LCW_GET_BUF,	/* returns a buffer, layout in lcw_layouts[] */
	LCW_SET,	/* returns no object, or an integer <= max_ret */
};

struct lcw_fw_call {
	u8 iface;
	u8 method;
	u8 kind;
	u8 max_ret;
};

#define LCW_GZ_GETTER_OK(id)	((id) == 4 || (id) == 23 || (id) == 26 || (id) == 40 || \
				 (id) == 41 || (id) == 45 || (id) == 47 || (id) == 49 || \
				 (id) == 50 || (id) == 55 || (id) == 63)
#define LCW_GZ_SETTER_OK(id)	((id) == 22 || (id) == 25 || (id) == 42 || (id) == 51 || \
				 (id) == 65 || (id) == 66)
#define LCW_CPU_GETTER_OK(id)	((id) == 3 || (id) == 5 || (id) == 8 || (id) == 10)
#define LCW_CPU_SETTER_OK(id)	((id) == 4 || (id) == 6 || (id) == 9 || (id) == 11 || \
				 (id) == 17)
#define LCW_GPU_GETTER_OK(id)	((id) == 3 || (id) == 5 || (id) == 8)
#define LCW_GPU_SETTER_OK(id)	((id) == 4 || (id) == 6 || (id) == 9)

#define LCW_FW_CALL(_iface, _id, _kind, _max_ret, _ok)				\
	{ .iface = (_iface),							\
	  .method = (_id) + BUILD_BUG_ON_ZERO(!(_ok), "method ID not allowed"),	\
	  .kind = (_kind),							\
	  .max_ret = (_max_ret) }

#define LCW_GZ_GET(id)		LCW_FW_CALL(LCW_IF_GZ, id, LCW_GET_INT, 0, LCW_GZ_GETTER_OK(id))
#define LCW_GZ_SET(id, max_ret)	LCW_FW_CALL(LCW_IF_GZ, id, LCW_SET, max_ret, LCW_GZ_SETTER_OK(id))
#define LCW_CPU_GET(id)		LCW_FW_CALL(LCW_IF_CPU, id, LCW_GET_BUF, 0, LCW_CPU_GETTER_OK(id))
#define LCW_CPU_SET(id)		LCW_FW_CALL(LCW_IF_CPU, id, LCW_SET, 0, LCW_CPU_SETTER_OK(id))
#define LCW_GPU_GET(id)		LCW_FW_CALL(LCW_IF_GPU, id, LCW_GET_BUF, 0, LCW_GPU_GETTER_OK(id))
#define LCW_GPU_SET(id)		LCW_FW_CALL(LCW_IF_GPU, id, LCW_SET, 0, LCW_GPU_SETTER_OK(id))

enum lcw_fw_id {
	LCW_GZ_GPU_OC_SUPPORT,
	LCW_GZ_WINKEY_SET,
	LCW_GZ_WINKEY_GET,
	LCW_GZ_TOUCHPAD_SET,
	LCW_GZ_TOUCHPAD_GET,
	LCW_GZ_MUX_SUPPORT,
	LCW_GZ_MUX_GET,
	LCW_GZ_MUX_SET,
	LCW_GZ_MODE_SELECTED,
	LCW_GZ_AC_MODE,
	LCW_GZ_OD_SUPPORT,
	LCW_GZ_OD_GET,
	LCW_GZ_OD_SET,
	LCW_GZ_MODE_EFFECTIVE,
	LCW_GZ_IGPU_SUPPORT,
	LCW_GZ_IGPU_SET,
	LCW_GZ_DGPU_NOTIFY,
	LCW_CPU_SPPT_GET,
	LCW_CPU_SPPT_SET,
	LCW_CPU_SPL_GET,
	LCW_CPU_SPL_SET,
	LCW_CPU_FPPT_GET,
	LCW_CPU_FPPT_SET,
	LCW_CPU_TEMP_GET,
	LCW_CPU_TEMP_SET,
	LCW_CPU_CROSS_LOAD_SET,
	LCW_GPU_PPAB_GET,
	LCW_GPU_PPAB_SET,
	LCW_GPU_CTGP_GET,
	LCW_GPU_CTGP_SET,
	LCW_GPU_TEMP_GET,
	LCW_GPU_TEMP_SET,
	LCW_NUM_FW_CALLS,
};

static const struct lcw_fw_call lcw_fw_calls[LCW_NUM_FW_CALLS] = {
	[LCW_GZ_GPU_OC_SUPPORT]	= LCW_GZ_GET(4),	/* 5 if GPU overclocking is supported */
	[LCW_GZ_WINKEY_SET]	= LCW_GZ_SET(22, 0),	/* 1 = locked, else unlocked */
	[LCW_GZ_WINKEY_GET]	= LCW_GZ_GET(23),
	[LCW_GZ_TOUCHPAD_SET]	= LCW_GZ_SET(25, 0),
	[LCW_GZ_TOUCHPAD_GET]	= LCW_GZ_GET(26),
	[LCW_GZ_MUX_SUPPORT]	= LCW_GZ_GET(40),	/* > 0 if the display MUX exists */
	[LCW_GZ_MUX_GET]	= LCW_GZ_GET(41),	/* 1 = dGPU only, 0 = hybrid (this boot) */
	[LCW_GZ_MUX_SET]	= LCW_GZ_SET(42, 0),	/* same values, applies at next boot */
	[LCW_GZ_MODE_SELECTED]	= LCW_GZ_GET(45),	/* 1/2/3, 0xFF = custom (also armed) */
	[LCW_GZ_AC_MODE]	= LCW_GZ_GET(47),	/* 1 = full-power adapter, 2 = not */
	[LCW_GZ_OD_SUPPORT]	= LCW_GZ_GET(49),	/* 1 if the panel has overdrive */
	[LCW_GZ_OD_GET]		= LCW_GZ_GET(50),
	[LCW_GZ_OD_SET]		= LCW_GZ_SET(51, 0),	/* 1 = on, anything else = off */
	[LCW_GZ_MODE_EFFECTIVE]	= LCW_GZ_GET(55),	/* 1/2/3, custom reads 3 */
	[LCW_GZ_IGPU_SUPPORT]	= LCW_GZ_GET(63),	/* b0 auto, b1 iGPU only */
	[LCW_GZ_IGPU_SET]	= LCW_GZ_SET(65, 1),	/* 1 = dGPU ejected/re-attached now */
	[LCW_GZ_DGPU_NOTIFY]	= LCW_GZ_SET(66, 0),	/* 1 = the OS sees the dGPU */
	[LCW_CPU_SPPT_GET]	= LCW_CPU_GET(3),
	[LCW_CPU_SPPT_SET]	= LCW_CPU_SET(4),
	[LCW_CPU_SPL_GET]	= LCW_CPU_GET(5),
	[LCW_CPU_SPL_SET]	= LCW_CPU_SET(6),
	[LCW_CPU_FPPT_GET]	= LCW_CPU_GET(8),
	[LCW_CPU_FPPT_SET]	= LCW_CPU_SET(9),
	[LCW_CPU_TEMP_GET]	= LCW_CPU_GET(10),
	[LCW_CPU_TEMP_SET]	= LCW_CPU_SET(11),
	[LCW_CPU_CROSS_LOAD_SET] = LCW_CPU_SET(17),	/* only from custom_prepare */
	[LCW_GPU_PPAB_GET]	= LCW_GPU_GET(3),
	[LCW_GPU_PPAB_SET]	= LCW_GPU_SET(4),
	[LCW_GPU_CTGP_GET]	= LCW_GPU_GET(5),
	[LCW_GPU_CTGP_SET]	= LCW_GPU_SET(6),
	[LCW_GPU_TEMP_GET]	= LCW_GPU_GET(8),
	[LCW_GPU_TEMP_SET]	= LCW_GPU_SET(9),
};

/* Firmware values used by the attributes. */
#define LCW_MODE_PERFORMANCE	3	/* GZ 45 / GZ 55 */
#define LCW_MODE_CUSTOM		0xff	/* GZ 45 */
#define LCW_AC_FULL		1	/* GZ 47 */
#define LCW_AC_LIMITED		2	/* GZ 47: battery or a weak adapter */
#define LCW_GPU_OC_SUPPORTED	5	/* GZ 4 */
#define LCW_IGPU_BOTH		3	/* GZ 63: auto and iGPU-only offered */
#define LCW_IGPU_HYBRID		0	/* GZ 65 */
#define LCW_IGPU_AUTO		2	/* GZ 65: largest mode */
#define LCW_CROSS_LOAD_INIT_W	45	/* CPU 17 by custom_prepare */

/*
 * Getter buffer layouts of the CPU and GPU limits: little-endian fields of
 * @width bytes, @size bytes in all. The current value is always field 0;
 * @step, @min and @max are field indices.
 */
struct lcw_layout {
	u8 size;
	u8 width;
	u8 step, min, max;
};

enum {
	LCW_LAYOUT_U32_CSMM,	/* u32 { cur, step, min, max } */
	LCW_LAYOUT_U32_CDSMM,	/* u32 { cur, default, step, min, max } */
	LCW_LAYOUT_U8_CDSMM,	/* u8 { cur, default, step, min, max } */
};

#define LCW_LAYOUT_MAX_SIZE	20

static const struct lcw_layout lcw_layouts[] = {
	[LCW_LAYOUT_U32_CSMM]	= { .size = 16, .width = 4, .step = 1, .min = 2, .max = 3 },
	[LCW_LAYOUT_U32_CDSMM]	= { .size = 20, .width = 4, .step = 2, .min = 3, .max = 4 },
	[LCW_LAYOUT_U8_CDSMM]	= { .size = 5,  .width = 1, .step = 2, .min = 3, .max = 4 },
};

/**
 * struct lcw_limit - a custom-mode limit: getter, setter, getter layout
 * @get:            getter call (current value and range)
 * @set:            setter call
 * @layout:         index into lcw_layouts
 * @zero_reads_max: the getter turns an empty slot into its maximum, so a
 *                  value of 0 reads back as the maximum (GPU 3 and 5). The
 *                  value the GPU driver uses is the one the setter wrote.
 */
struct lcw_limit {
	u8 get;
	u8 set;
	u8 layout;
	bool zero_reads_max;
};

enum {
	LCW_LIMIT_PL1_SPL,	/* CPU long-term power, W */
	LCW_LIMIT_PL2_SPPT,	/* CPU short-term power, W */
	LCW_LIMIT_PL3_FPPT,	/* CPU peak power, W */
	LCW_LIMIT_CPU_TEMP,	/* CPU temperature limit, °C */
	LCW_LIMIT_GPU_CTGP,	/* GPU configurable TGP, W above the base */
	LCW_LIMIT_GPU_PPAB,	/* GPU dynamic boost, W */
	LCW_LIMIT_GPU_TEMP,	/* GPU temperature limit, °C */
	LCW_NUM_LIMITS,
};

static const struct lcw_limit lcw_limits[LCW_NUM_LIMITS] = {
	[LCW_LIMIT_PL1_SPL]	= { LCW_CPU_SPL_GET, LCW_CPU_SPL_SET, LCW_LAYOUT_U32_CSMM },
	[LCW_LIMIT_PL2_SPPT]	= { LCW_CPU_SPPT_GET, LCW_CPU_SPPT_SET, LCW_LAYOUT_U32_CSMM },
	[LCW_LIMIT_PL3_FPPT]	= { LCW_CPU_FPPT_GET, LCW_CPU_FPPT_SET, LCW_LAYOUT_U32_CDSMM },
	[LCW_LIMIT_CPU_TEMP]	= { LCW_CPU_TEMP_GET, LCW_CPU_TEMP_SET, LCW_LAYOUT_U8_CDSMM },
	[LCW_LIMIT_GPU_CTGP]	= { LCW_GPU_CTGP_GET, LCW_GPU_CTGP_SET, LCW_LAYOUT_U32_CSMM, true },
	[LCW_LIMIT_GPU_PPAB]	= { LCW_GPU_PPAB_GET, LCW_GPU_PPAB_SET, LCW_LAYOUT_U32_CSMM, true },
	[LCW_LIMIT_GPU_TEMP]	= { LCW_GPU_TEMP_GET, LCW_GPU_TEMP_SET, LCW_LAYOUT_U8_CDSMM },
};

struct lcw_range {
	u32 cur, step, min, max;
};

/*
 * Fan curve (fan method 6): one 10-point curve for both fans. Each point is
 * a level 1..10 of the fan table; point i (1-based) must be at least
 * min(i, DMFS), where DMFS is byte 0x3C of the 72-byte fan table block,
 * instance 0. The firmware sends its EC command even for an invalid mode.
 */
#define LCW_CURVE_POINTS	10
#define LCW_CURVE_MAX_LEVEL	10
#define LCW_CURVE_MODE_MIN	1
#define LCW_CURVE_MODE_MAX	3
#define LCW_CURVE_BUF_SIZE	64
#define LCW_FAN_TABLE_SIZE	72
#define LCW_FAN_TABLE_DMFS	0x3c
#define LCW_DMFS_MIN		8

/*
 * Each reading has its own lock, held across the firmware call that
 * refreshes it, so a slow full-speed query never delays cache hits on the
 * other readings. A refresh can still wait for another reading's call in
 * progress: ACPICA runs the firmware handler one call at a time.
 */
struct lcw_cache_entry {
	struct mutex lock;	/* protects the fields below */
	unsigned long expires;	/* jiffies */
	u32 value;
	int err;
	bool valid;
};

/* Conditions for an attribute to exist, decided at probe (lcw_detect()). */
enum lcw_need {
	LCW_NEED_ALWAYS,
	LCW_NEED_GZ,		/* GameZone interface present */
	LCW_NEED_OD,		/* GZ 49 == 1 */
	LCW_NEED_CURVE,		/* DMFS read and valid */
	LCW_NEED_PREPARE,	/* GameZone, CPU and GPU interfaces present */
	LCW_NEED_CPU,		/* CPU interface present */
	LCW_NEED_GPU,		/* GPU interface present */
	LCW_NEED_MUX,		/* GZ 40 > 0 */
	LCW_NEED_IGPU,		/* (GZ 63 & 3) == 3 */
};

struct lcw_priv {
	struct wmi_device *wdev;
	struct lcw_cache_entry cache[LCW_NUM_READINGS];
	unsigned long features;		/* BIT(enum lcw_need), fixed after probe */
	u8 dmfs;			/* 8..10, or 0 if unknown */
	/* Protected by lcw_fw_mutex: */
	bool curve_valid;
	u8 curve[1 + LCW_CURVE_POINTS];	/* mode, then the levels */
	int igpu_mode;			/* last value written to GZ 65, or -1 */
	bool limit_zero[LCW_NUM_LIMITS];	/* see lcw_limit.zero_reads_max */
};

/*
 * Serialises every call of lcw_fw_calls, every fan setter call with its
 * read-back, the fan table block read and the fields of lcw_priv marked
 * above.
 */
static DEFINE_MUTEX(lcw_fw_mutex);

static bool lcw_too_slow(unsigned long start)
{
	return time_after(jiffies, start + msecs_to_jiffies(LCW_SLOW_MS));
}

/*
 * Linux 7.1 added the minimum size of the result to wmidev_invoke_method();
 * 0 keeps the behaviour of 7.0, which the callers below check themselves: no
 * minimum, and a missing result object comes back with length 0.
 */
static int lcw_invoke(struct wmi_device *wdev, u32 method, const struct wmi_buffer *in,
		      struct wmi_buffer *out)
{
#if LINUX_VERSION_CODE >= KERNEL_VERSION(7, 1, 0)
	return wmidev_invoke_method(wdev, 0, method, in, out, 0);
#else
	return wmidev_invoke_method(wdev, 0, method, in, out);
#endif
}

static int lcw_call(struct wmi_device *wdev, const struct lcw_query *query, u32 *value)
{
	u8 arg[4] = { query->arg };
	const struct wmi_buffer in = { .length = query->in_len, .data = arg };
	struct wmi_buffer out;
	unsigned long start = jiffies;
	int ret;

	ret = lcw_invoke(wdev, query->method, &in, &out);
	if (ret)
		return ret == -ENOMEM ? ret : -EIO;

	/*
	 * The firmware returns a single ACPI integer, which the WMI core
	 * marshals into 4 bytes. A missing return object comes back with
	 * length 0; that, any other shape, or a slow answer (LCW_SLOW_MS) is
	 * a firmware error.
	 */
	if (out.length == sizeof(u32) && !lcw_too_slow(start))
		*value = get_unaligned_le32(out.data);
	else
		ret = -EIO;

	kfree(out.data);
	return ret;
}

static int __lcw_fan_set(struct wmi_device *wdev, u32 method, u8 *data, size_t len)
{
	const struct wmi_buffer in = { .length = len, .data = data };
	struct wmi_buffer out;
	unsigned long start = jiffies;
	int ret;

	ret = lcw_invoke(wdev, method, &in, &out);
	if (ret)
		return ret == -ENOMEM ? ret : -EIO;

	/*
	 * Neither setter returns a value: the result is no object, or the
	 * implicit integer 0 of ACPICA's slack mode. A slow call may have timed
	 * out on the EC mutex and skipped the write.
	 */
	if ((out.length && (out.length != sizeof(u32) || get_unaligned_le32(out.data))) ||
	    lcw_too_slow(start))
		ret = -EIO;

	kfree(out.data);
	return ret;
}

/* The only fan setter calls: fixed method IDs, a fixed-size local buffer. */
#define lcw_fan_set(wdev, method, buf)						\
	__lcw_fan_set(wdev, (method) +						\
		      BUILD_BUG_ON_ZERO((method) != LCW_METHOD_FULLSPEED_SET &&	\
					(method) != LCW_METHOD_FAN_TABLE_SET,	\
					"fan method: only setters 2 and 6"),	\
		      buf, sizeof(buf))

/* Returns a cached reading, querying the firmware at most once per LCW_CACHE_MS. */
static int lcw_read(struct lcw_priv *priv, enum lcw_reading reading, u32 *value)
{
	struct lcw_cache_entry *entry = &priv->cache[reading];

	guard(mutex)(&entry->lock);

	if (!entry->valid || time_after_eq(jiffies, entry->expires)) {
		/* Failures are cached too, so a misbehaving EC is not hammered. */
		entry->err = lcw_call(priv->wdev, &lcw_queries[reading], &entry->value);
		entry->expires = jiffies + msecs_to_jiffies(LCW_CACHE_MS);
		entry->valid = true;
	}

	if (entry->err)
		return entry->err;

	*value = entry->value;
	return 0;
}

static void lcw_invalidate(struct lcw_priv *priv, enum lcw_reading reading)
{
	struct lcw_cache_entry *entry = &priv->cache[reading];

	guard(mutex)(&entry->lock);
	entry->valid = false;
}

static int lcw_hwmon_read(struct device *dev, enum hwmon_sensor_types type,
			  u32 attr, int channel, long *val)
{
	struct lcw_priv *priv = dev_get_drvdata(dev);
	u32 raw;
	int ret;

	switch (type) {
	case hwmon_chip:
		if (attr != hwmon_chip_update_interval)
			return -EOPNOTSUPP;
		*val = LCW_CACHE_MS;
		return 0;
	case hwmon_fan:
		if (attr != hwmon_fan_input)
			return -EOPNOTSUPP;
		/* The firmware already scales to RPM. */
		ret = lcw_read(priv, lcw_fan_readings[channel], &raw);
		if (ret)
			return ret;
		*val = raw;
		return 0;
	case hwmon_temp:
		if (attr != hwmon_temp_input)
			return -EOPNOTSUPP;
		ret = lcw_read(priv, lcw_temp_readings[channel], &raw);
		if (ret)
			return ret;
		/*
		 * The EC reports the GPU sensor as 0 while the discrete GPU is
		 * powered off (D3cold): that means "no reading", not 0 °C.
		 */
		if (lcw_temp_readings[channel] == LCW_TEMP_GPU && !raw)
			return -ENODATA;
		*val = (long)raw * MILLIDEGREE_PER_DEGREE;
		return 0;
	default:
		return -EOPNOTSUPP;
	}
}

static int lcw_hwmon_read_string(struct device *dev, enum hwmon_sensor_types type,
				 u32 attr, int channel, const char **str)
{
	switch (type) {
	case hwmon_fan:
		if (attr != hwmon_fan_label)
			return -EOPNOTSUPP;
		*str = lcw_fan_labels[channel];
		return 0;
	case hwmon_temp:
		if (attr != hwmon_temp_label)
			return -EOPNOTSUPP;
		*str = lcw_temp_labels[channel];
		return 0;
	default:
		return -EOPNOTSUPP;
	}
}

static const struct hwmon_ops lcw_hwmon_ops = {
	.visible = 0444,
	.read = lcw_hwmon_read,
	.read_string = lcw_hwmon_read_string,
};

static const struct hwmon_channel_info * const lcw_hwmon_info[] = {
	HWMON_CHANNEL_INFO(chip, HWMON_C_UPDATE_INTERVAL),
	HWMON_CHANNEL_INFO(fan,
			   HWMON_F_INPUT | HWMON_F_LABEL,
			   HWMON_F_INPUT | HWMON_F_LABEL),
	HWMON_CHANNEL_INFO(temp,
			   HWMON_T_INPUT | HWMON_T_LABEL,
			   HWMON_T_INPUT | HWMON_T_LABEL),
	NULL
};

static const struct hwmon_chip_info lcw_chip_info = {
	.ops = &lcw_hwmon_ops,
	.info = lcw_hwmon_info,
};

/*
 * 1 while the firmware forces both fans to maximum speed, else 0. Shared by
 * the hwmon attribute and the writable one on the WMI device (same drvdata).
 */
static ssize_t fan_fullspeed_show(struct device *dev, struct device_attribute *attr,
				  char *buf)
{
	struct lcw_priv *priv = dev_get_drvdata(dev);
	u32 raw;
	int ret;

	ret = lcw_read(priv, LCW_FULLSPEED, &raw);
	if (ret)
		return ret;

	return sysfs_emit(buf, "%d\n", raw ? 1 : 0);
}
static DEVICE_ATTR_RO(fan_fullspeed);

static struct attribute *lcw_attrs[] = {
	&dev_attr_fan_fullspeed.attr,
	NULL
};
ATTRIBUTE_GROUPS(lcw);

/* Evaluates call @id with argument @arg; the caller frees *@result. */
static int lcw_fw_eval(enum lcw_fw_id id, u32 arg, union acpi_object **result)
{
	const struct lcw_fw_call *call = &lcw_fw_calls[id];
	u8 in_data[4];
	struct acpi_buffer in = { sizeof(in_data), in_data };
	struct acpi_buffer out = { ACPI_ALLOCATE_BUFFER, NULL };
	unsigned long start = jiffies;
	acpi_status status;

	lockdep_assert_held(&lcw_fw_mutex);
	/* Method 0 is never valid: an entry missing from lcw_fw_calls. */
	if (WARN_ON_ONCE(!call->method))
		return -EINVAL;

	put_unaligned_le32(call->kind == LCW_SET ? arg : 0, in_data);
	status = wmi_evaluate_method(lcw_iface_guid[call->iface], 0, call->method, &in, &out);
	if (ACPI_FAILURE(status))
		return -EIO;

	if (lcw_too_slow(start)) {
		kfree(out.pointer);
		return -EIO;
	}

	*result = out.pointer;
	return 0;
}

static int lcw_fw_get(enum lcw_fw_id id, u32 *value)
{
	union acpi_object *obj;
	int ret;

	if (WARN_ON_ONCE(lcw_fw_calls[id].kind != LCW_GET_INT))
		return -EINVAL;

	ret = lcw_fw_eval(id, 0, &obj);
	if (ret)
		return ret;

	if (obj && obj->type == ACPI_TYPE_INTEGER)
		*value = obj->integer.value;
	else
		ret = -EIO;

	kfree(obj);
	return ret;
}

static int lcw_fw_get_buf(enum lcw_fw_id id, u8 *buf, size_t len)
{
	union acpi_object *obj;
	int ret;

	if (WARN_ON_ONCE(lcw_fw_calls[id].kind != LCW_GET_BUF))
		return -EINVAL;

	ret = lcw_fw_eval(id, 0, &obj);
	if (ret)
		return ret;

	if (obj && obj->type == ACPI_TYPE_BUFFER && obj->buffer.length == len)
		memcpy(buf, obj->buffer.pointer, len);
	else
		ret = -EIO;

	kfree(obj);
	return ret;
}

/* @arg must already be validated by the caller. */
static int lcw_fw_set(enum lcw_fw_id id, u32 arg)
{
	union acpi_object *obj;
	int ret;

	if (WARN_ON_ONCE(lcw_fw_calls[id].kind != LCW_SET))
		return -EINVAL;

	ret = lcw_fw_eval(id, arg, &obj);
	if (ret)
		return ret;

	/* No object, or the implicit integer 0 of ACPICA's slack mode. */
	if (obj && (obj->type != ACPI_TYPE_INTEGER ||
		    obj->integer.value > lcw_fw_calls[id].max_ret))
		ret = -EIO;

	kfree(obj);
	return ret;
}

/* Polls @matches until the firmware reports @want; -EIO if it never does. */
static int lcw_read_back(bool (*matches)(struct lcw_priv *priv, int index, u32 want),
			 struct lcw_priv *priv, int index, u32 want)
{
	int i;

	for (i = 0; i < LCW_READBACK_TRIES; i++) {
		if (i)
			msleep(LCW_READBACK_GAP_MS);
		if (matches(priv, index, want))
			return 0;
	}

	return -EIO;
}

static bool lcw_gz_matches(struct lcw_priv *priv, int id, u32 want)
{
	u32 now;

	return !lcw_fw_get(id, &now) && now == want;
}

/* Reads integer getter @id under the module lock. */
static int lcw_fw_read(enum lcw_fw_id id, u32 *value)
{
	guard(mutex)(&lcw_fw_mutex);
	return lcw_fw_get(id, value);
}

/* Parses a decimal value in 0..@max. */
static int lcw_parse_max(const char *buf, u32 max, u32 *value)
{
	if (kstrtou32(buf, 10, value) || *value > max)
		return -EINVAL;
	return 0;
}

/* Parses exactly @n decimal values separated by spaces or tabs. */
static int lcw_parse_list(const char *buf, size_t count, u32 *values, unsigned int n)
{
	char line[64];
	char *rest, *tok;
	unsigned int i = 0;

	if (count >= sizeof(line))
		return -EINVAL;
	memcpy(line, buf, count);
	line[count] = '\0';

	rest = strim(line);
	while ((tok = strsep(&rest, " \t"))) {
		if (!*tok)
			continue;
		if (i == n || kstrtou32(tok, 10, &values[i]))
			return -EINVAL;
		i++;
	}

	return i == n ? 0 : -EINVAL;
}

/**
 * struct lcw_attr - an attribute of the WMI device
 * @dev_attr: the device attribute
 * @need:     enum lcw_need: when the attribute exists
 * @index:    lock or limit index, for callbacks shared by several attributes
 */
struct lcw_attr {
	struct device_attribute dev_attr;
	u8 need;
	u8 index;
};

#define to_lcw_attr(_attr) container_of(_attr, struct lcw_attr, dev_attr)

/*
 * Win-key and touchpad locks: setters 22 / 25 (1 = locked, anything else =
 * unlocked; no EC mutex, no return value), getters 23 / 26 (1 if locked;
 * they take the EC mutex). Verified on the 82RG: the getter shows the new
 * state on its first read, and the firmware raises the KEYLOCK event
 * (notify 0xE2) after every change.
 */
enum { LCW_LOCK_WIN, LCW_LOCK_TP, LCW_NUM_LOCKS };

static const struct {
	u8 set;
	u8 get;
} lcw_locks[LCW_NUM_LOCKS] = {
	[LCW_LOCK_WIN]	= { LCW_GZ_WINKEY_SET, LCW_GZ_WINKEY_GET },
	[LCW_LOCK_TP]	= { LCW_GZ_TOUCHPAD_SET, LCW_GZ_TOUCHPAD_GET },
};

static ssize_t lcw_lock_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	u32 locked;
	int ret;

	ret = lcw_fw_read(lcw_locks[to_lcw_attr(attr)->index].get, &locked);
	if (ret)
		return ret;
	if (locked > 1)
		return -EIO;

	return sysfs_emit(buf, "%u\n", locked);
}

static ssize_t lcw_lock_store(struct device *dev, struct device_attribute *attr,
			      const char *buf, size_t count)
{
	int lock = to_lcw_attr(attr)->index;
	bool want;
	int ret;

	ret = kstrtobool(buf, &want);
	if (ret)
		return ret;

	guard(mutex)(&lcw_fw_mutex);

	ret = lcw_fw_set(lcw_locks[lock].set, want);
	if (ret)
		return ret;

	ret = lcw_read_back(lcw_gz_matches, NULL, lcw_locks[lock].get, want);
	if (ret)
		return ret;

	return count;
}

/* GZ 45: the selected mode, 1 quiet, 2 balanced, 3 performance, 255 custom. */
static ssize_t thermal_mode_selected_show(struct device *dev, struct device_attribute *attr,
					  char *buf)
{
	u32 mode;
	int ret;

	ret = lcw_fw_read(LCW_GZ_MODE_SELECTED, &mode);
	if (ret)
		return ret;
	if ((mode < 1 || mode > LCW_MODE_PERFORMANCE) && mode != LCW_MODE_CUSTOM)
		return -EIO;

	return sysfs_emit(buf, "%u\n", mode);
}

/* GZ 55: the mode in effect, 1..3 (custom reads 3; performance on battery 2). */
static ssize_t thermal_mode_effective_show(struct device *dev, struct device_attribute *attr,
					   char *buf)
{
	u32 mode;
	int ret;

	ret = lcw_fw_read(LCW_GZ_MODE_EFFECTIVE, &mode);
	if (ret)
		return ret;
	if (mode < 1 || mode > LCW_MODE_PERFORMANCE)
		return -EIO;

	return sysfs_emit(buf, "%u\n", mode);
}

static ssize_t ac_full_power_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	u32 ac;
	int ret;

	ret = lcw_fw_read(LCW_GZ_AC_MODE, &ac);
	if (ret)
		return ret;
	if (ac != LCW_AC_FULL && ac != LCW_AC_LIMITED)
		return -EIO;

	return sysfs_emit(buf, "%d\n", ac == LCW_AC_FULL);
}

static ssize_t gpu_oc_supported_show(struct device *dev, struct device_attribute *attr,
				     char *buf)
{
	u32 oc;
	int ret;

	ret = lcw_fw_read(LCW_GZ_GPU_OC_SUPPORT, &oc);
	if (ret)
		return ret;

	return sysfs_emit(buf, "%d\n", oc == LCW_GPU_OC_SUPPORTED);
}

/* 0 if custom mode is in effect (GZ 45 == 0xFF and GZ 55 == 3), else -EBUSY. */
static int lcw_custom_active(void)
{
	u32 selected, effective;
	int ret;

	ret = lcw_fw_get(LCW_GZ_MODE_SELECTED, &selected);
	if (ret)
		return ret;
	ret = lcw_fw_get(LCW_GZ_MODE_EFFECTIVE, &effective);
	if (ret)
		return ret;

	/* Custom requested on battery reads 0xFF / 2: armed, not active. */
	if (selected != LCW_MODE_CUSTOM || effective != LCW_MODE_PERFORMANCE)
		return -EBUSY;
	return 0;
}

static ssize_t panel_overdrive_show(struct device *dev, struct device_attribute *attr,
				    char *buf)
{
	u32 on;
	int ret;

	ret = lcw_fw_read(LCW_GZ_OD_GET, &on);
	if (ret)
		return ret;
	if (on > 1)
		return -EIO;

	return sysfs_emit(buf, "%u\n", on);
}

/* Applies immediately; the firmware does not restore it after resume. */
static ssize_t panel_overdrive_store(struct device *dev, struct device_attribute *attr,
				     const char *buf, size_t count)
{
	bool want;
	int ret;

	ret = kstrtobool(buf, &want);
	if (ret)
		return ret;

	guard(mutex)(&lcw_fw_mutex);

	ret = lcw_fw_set(LCW_GZ_OD_SET, want);
	if (ret)
		return ret;

	ret = lcw_read_back(lcw_gz_matches, NULL, LCW_GZ_OD_GET, want);
	if (ret)
		return ret;

	return count;
}

static bool lcw_fullspeed_matches(struct lcw_priv *priv, int unused, u32 want)
{
	u32 now;

	return !lcw_call(priv->wdev, &lcw_queries[LCW_FULLSPEED], &now) && !!now == want;
}

/* Fan method 2 (u32 1 = on, 0 = off), read back with method 1. */
static int lcw_fullspeed_write(struct lcw_priv *priv, bool on)
{
	u8 arg[4];
	int ret;

	lockdep_assert_held(&lcw_fw_mutex);

	put_unaligned_le32(on, arg);
	ret = lcw_fan_set(priv->wdev, LCW_METHOD_FULLSPEED_SET, arg);
	if (!ret)
		ret = lcw_read_back(lcw_fullspeed_matches, priv, 0, on);

	/* The cached hwmon reading is stale now, whatever happened. */
	lcw_invalidate(priv, LCW_FULLSPEED);
	return ret;
}

static ssize_t lcw_fullspeed_store(struct device *dev, struct device_attribute *attr,
				   const char *buf, size_t count)
{
	struct lcw_priv *priv = dev_get_drvdata(dev);
	bool want;
	int ret;

	ret = kstrtobool(buf, &want);
	if (ret)
		return ret;

	guard(mutex)(&lcw_fw_mutex);

	ret = lcw_fullspeed_write(priv, want);
	if (ret)
		return ret;

	return count;
}

/* Lowest level allowed for curve point @i (0-based): min(i + 1, DMFS). */
static unsigned int lcw_curve_min(const struct lcw_priv *priv, int i)
{
	return min_t(unsigned int, i + 1, priv->dmfs);
}

/* The last curve this driver wrote since it was bound: "M L1 .. L10". */
static ssize_t fan_curve_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	struct lcw_priv *priv = dev_get_drvdata(dev);
	int i, len = 0;

	guard(mutex)(&lcw_fw_mutex);

	/* The firmware cannot report the curve it uses. */
	if (!priv->curve_valid)
		return -ENODATA;

	for (i = 0; i <= LCW_CURVE_POINTS; i++)
		len += sysfs_emit_at(buf, len, "%s%u", i ? " " : "", priv->curve[i]);
	len += sysfs_emit_at(buf, len, "\n");
	return len;
}

/*
 * Writes "M L1 .. L10": mode 1..3, levels within [min(i, DMFS), 10] and
 * non-decreasing. Only in custom mode. Full speed is switched off first
 * (it would override the curve), then the curve goes out as the 64-byte
 * table: mode, 1, u32 point count 10, then one u16 level per point.
 */
static ssize_t fan_curve_store(struct device *dev, struct device_attribute *attr,
			       const char *buf, size_t count)
{
	struct lcw_priv *priv = dev_get_drvdata(dev);
	u8 table[LCW_CURVE_BUF_SIZE] = { };
	u32 val[1 + LCW_CURVE_POINTS];
	int i, ret;

	ret = lcw_parse_list(buf, count, val, ARRAY_SIZE(val));
	if (ret)
		return ret;

	if (val[0] < LCW_CURVE_MODE_MIN || val[0] > LCW_CURVE_MODE_MAX)
		return -EINVAL;
	for (i = 0; i < LCW_CURVE_POINTS; i++) {
		u32 level = val[1 + i];

		if (level < lcw_curve_min(priv, i) || level > LCW_CURVE_MAX_LEVEL ||
		    (i && level < val[i]))
			return -EINVAL;
	}

	table[0] = val[0];
	table[1] = 1;
	put_unaligned_le32(LCW_CURVE_POINTS, &table[2]);
	for (i = 0; i < LCW_CURVE_POINTS; i++)
		put_unaligned_le16(val[1 + i], &table[6 + 2 * i]);

	guard(mutex)(&lcw_fw_mutex);

	ret = lcw_custom_active();
	if (ret)
		return ret;

	ret = lcw_fullspeed_write(priv, false);
	if (ret)
		return ret;

	/* The table cannot be read back: after a failure the curve is unknown. */
	priv->curve_valid = false;
	ret = lcw_fan_set(priv->wdev, LCW_METHOD_FAN_TABLE_SET, table);
	if (ret)
		return ret;

	for (i = 0; i <= LCW_CURVE_POINTS; i++)
		priv->curve[i] = val[i];
	priv->curve_valid = true;
	return count;
}

static ssize_t fan_curve_min_show(struct device *dev, struct device_attribute *attr,
				  char *buf)
{
	struct lcw_priv *priv = dev_get_drvdata(dev);
	int i, len = 0;

	for (i = 0; i < LCW_CURVE_POINTS; i++)
		len += sysfs_emit_at(buf, len, "%s%u", i ? " " : "", lcw_curve_min(priv, i));
	len += sysfs_emit_at(buf, len, "\n");
	return len;
}

static u32 lcw_field(const u8 *buf, const struct lcw_layout *layout, u8 index)
{
	return layout->width == 1 ? buf[index] : get_unaligned_le32(&buf[4 * index]);
}

/* Runs the getter of limit @l: the firmware's current value and its range. */
static int lcw_limit_get(int l, struct lcw_range *r)
{
	const struct lcw_layout *layout = &lcw_layouts[lcw_limits[l].layout];
	u8 buf[LCW_LAYOUT_MAX_SIZE];
	int ret;

	ret = lcw_fw_get_buf(lcw_limits[l].get, buf, layout->size);
	if (ret)
		return ret;

	r->cur = lcw_field(buf, layout, 0);
	r->step = lcw_field(buf, layout, layout->step);
	r->min = lcw_field(buf, layout, layout->min);
	r->max = lcw_field(buf, layout, layout->max);

	/* A range the checks cannot use is a firmware error. */
	if (!r->step || r->min > r->max)
		return -EIO;
	return 0;
}

/* As lcw_limit_get(), with the value this driver last set (zero_reads_max). */
static int lcw_limit_read(struct lcw_priv *priv, int l, struct lcw_range *r)
{
	int ret;

	ret = lcw_limit_get(l, r);
	if (!ret && lcw_limits[l].zero_reads_max && priv->limit_zero[l] && r->cur == r->max)
		r->cur = 0;
	return ret;
}

static bool lcw_limit_matches(struct lcw_priv *priv, int l, u32 want)
{
	struct lcw_range r;

	if (lcw_limit_get(l, &r))
		return false;

	return r.cur == want || (lcw_limits[l].zero_reads_max && !want && r.cur == r.max);
}

/* Sets limit @l to @value, already checked against its range, and reads it back. */
static int lcw_limit_write(struct lcw_priv *priv, int l, u32 value)
{
	int ret;

	lockdep_assert_held(&lcw_fw_mutex);

	priv->limit_zero[l] = false;
	ret = lcw_fw_set(lcw_limits[l].set, value);
	if (!ret)
		ret = lcw_read_back(lcw_limit_matches, priv, l, value);
	if (!ret)
		priv->limit_zero[l] = !value;
	return ret;
}

static ssize_t lcw_limit_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	struct lcw_priv *priv = dev_get_drvdata(dev);
	struct lcw_range r;
	int ret;

	guard(mutex)(&lcw_fw_mutex);

	ret = lcw_limit_read(priv, to_lcw_attr(attr)->index, &r);
	if (ret)
		return ret;

	return sysfs_emit(buf, "%u\n", r.cur);
}

static ssize_t lcw_limit_range_show(struct device *dev, struct device_attribute *attr,
				    char *buf)
{
	struct lcw_range r;
	int ret;

	guard(mutex)(&lcw_fw_mutex);

	ret = lcw_limit_get(to_lcw_attr(attr)->index, &r);
	if (ret)
		return ret;

	return sysfs_emit(buf, "%u %u %u\n", r.min, r.max, r.step);
}

/*
 * The firmware checks neither range nor mode: out of range is refused here,
 * never clamped, and writes are refused outside custom mode (the next mode
 * switch would overwrite them anyway).
 */
static ssize_t lcw_limit_store(struct device *dev, struct device_attribute *attr,
			       const char *buf, size_t count)
{
	struct lcw_priv *priv = dev_get_drvdata(dev);
	int l = to_lcw_attr(attr)->index;
	struct lcw_range r;
	u32 value;
	int ret;

	if (kstrtou32(buf, 10, &value))
		return -EINVAL;

	guard(mutex)(&lcw_fw_mutex);

	ret = lcw_limit_get(l, &r);
	if (ret)
		return ret;
	if (value < r.min || value > r.max || (value - r.min) % r.step)
		return -EINVAL;

	ret = lcw_custom_active();
	if (ret)
		return ret;

	ret = lcw_limit_write(priv, l, value);
	if (ret)
		return ret;

	return count;
}

/* Checks that a getter's current value lies in its own range. */
static int lcw_limit_sane(const struct lcw_range *r)
{
	return r->cur >= r->min && r->cur <= r->max ? 0 : -EIO;
}

/*
 * Writing 1 initialises the firmware slots that custom mode reads, without
 * any SMU effect, before the daemon enters custom mode. After boot they are
 * 0 on the 82RG, and custom mode would send a 0 W power limit and a 0 °C GPU
 * target. Only on the full-power adapter. It does not change the mode.
 */
static ssize_t custom_prepare_store(struct device *dev, struct device_attribute *attr,
				    const char *buf, size_t count)
{
	static const int gpu_limits[] = { LCW_LIMIT_GPU_CTGP, LCW_LIMIT_GPU_PPAB };
	struct lcw_priv *priv = dev_get_drvdata(dev);
	struct lcw_range r;
	unsigned int i;
	u32 v;
	int ret;

	if (lcw_parse_max(buf, 1, &v) || v != 1)
		return -EINVAL;

	guard(mutex)(&lcw_fw_mutex);

	ret = lcw_fw_get(LCW_GZ_AC_MODE, &v);
	if (ret)
		return ret;
	if (v != LCW_AC_FULL)
		return v == LCW_AC_LIMITED ? -EAGAIN : -EIO;

	/* CPU 5 fills an empty long-term slot. */
	ret = lcw_limit_get(LCW_LIMIT_PL1_SPL, &r);
	if (!ret)
		ret = lcw_limit_sane(&r);
	if (ret)
		return ret;

	/* GPU 8 fills an empty GPU temperature target. */
	ret = lcw_limit_get(LCW_LIMIT_GPU_TEMP, &r);
	if (!ret)
		ret = lcw_limit_sane(&r);
	if (ret)
		return ret;

	/*
	 * CPU 17 fills the cross-load slot. Its getter (CPU 16) hits an AML
	 * error on the 82RG, so the stock value is written instead. Outside
	 * cross-load it only stores the slot.
	 */
	ret = lcw_fw_set(LCW_CPU_CROSS_LOAD_SET, LCW_CROSS_LOAD_INIT_W);
	if (ret)
		return ret;

	/*
	 * cTGP and dynamic boost: the GPU driver reads the EC bytes that only
	 * the setters write, so write the values the getters report.
	 */
	for (i = 0; i < ARRAY_SIZE(gpu_limits); i++) {
		ret = lcw_limit_read(priv, gpu_limits[i], &r);
		if (!ret)
			ret = lcw_limit_sane(&r);
		if (!ret)
			ret = lcw_limit_write(priv, gpu_limits[i], r.cur);
		if (ret)
			return ret;
	}

	return count;
}

/* GZ 41: the MUX position of the running boot, 0 hybrid, 1 dGPU only. */
static ssize_t gpu_mux_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	u32 dgpu_only;
	int ret;

	ret = lcw_fw_read(LCW_GZ_MUX_GET, &dgpu_only);
	if (ret)
		return ret;
	if (dgpu_only > 1)
		return -EIO;

	return sysfs_emit(buf, "%u\n", dgpu_only);
}

/*
 * GZ 42: takes effect at the next boot (the firmware stores it), so it
 * cannot be read back now. Before hybrid, the iGPU mode goes back to hybrid
 * too (GZ 65(0)), as the firmware expects. dGPU only is refused while this
 * module has set an iGPU mode that may have detached the dGPU (-EBUSY).
 */
static ssize_t gpu_mux_store(struct device *dev, struct device_attribute *attr,
			     const char *buf, size_t count)
{
	struct lcw_priv *priv = dev_get_drvdata(dev);
	u32 dgpu_only;
	int ret;

	ret = lcw_parse_max(buf, 1, &dgpu_only);
	if (ret)
		return ret;

	guard(mutex)(&lcw_fw_mutex);

	if (dgpu_only && priv->igpu_mode > LCW_IGPU_HYBRID)
		return -EBUSY;

	if (!dgpu_only && (priv->features & BIT(LCW_NEED_IGPU))) {
		priv->igpu_mode = -1;
		ret = lcw_fw_set(LCW_GZ_IGPU_SET, LCW_IGPU_HYBRID);
		if (ret)
			return ret;
		priv->igpu_mode = LCW_IGPU_HYBRID;
	}

	ret = lcw_fw_set(LCW_GZ_MUX_SET, dgpu_only);
	if (ret)
		return ret;

	return count;
}

/*
 * The iGPU mode is write-only: its getter (GZ 64) returns holding the EC
 * mutex, so it is never called. Shows the last value written since bind.
 */
static ssize_t igpu_mode_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	struct lcw_priv *priv = dev_get_drvdata(dev);

	guard(mutex)(&lcw_fw_mutex);

	if (priv->igpu_mode < 0)
		return -ENODATA;

	return sysfs_emit(buf, "%d\n", priv->igpu_mode);
}

/*
 * 0 hybrid, 1 iGPU only, 2 auto (GZ 65). Only while the running boot is
 * hybrid. The firmware ejects or re-attaches the dGPU only when it is
 * powered off, so the effect may come later (runtime PM).
 */
static ssize_t igpu_mode_store(struct device *dev, struct device_attribute *attr,
			       const char *buf, size_t count)
{
	struct lcw_priv *priv = dev_get_drvdata(dev);
	u32 mode, dgpu_only;
	int ret;

	ret = lcw_parse_max(buf, LCW_IGPU_AUTO, &mode);
	if (ret)
		return ret;

	guard(mutex)(&lcw_fw_mutex);

	ret = lcw_fw_get(LCW_GZ_MUX_GET, &dgpu_only);
	if (ret)
		return ret;
	if (dgpu_only)
		return dgpu_only == 1 ? -EBUSY : -EIO;

	priv->igpu_mode = -1;
	ret = lcw_fw_set(LCW_GZ_IGPU_SET, mode);
	if (ret)
		return ret;
	priv->igpu_mode = mode;

	return count;
}

/* GZ 66: tells the firmware whether the OS sees the dGPU (1) or not (0). */
static ssize_t dgpu_notify_store(struct device *dev, struct device_attribute *attr,
				 const char *buf, size_t count)
{
	u32 present;
	int ret;

	ret = lcw_parse_max(buf, 1, &present);
	if (ret)
		return ret;

	guard(mutex)(&lcw_fw_mutex);

	ret = lcw_fw_set(LCW_GZ_DGPU_NOTIFY, present);
	if (ret)
		return ret;

	return count;
}

#define LCW_ATTR(_name, _mode, _show, _store, _need, _index)		\
	static struct lcw_attr lcw_attr_##_name = {			\
		.dev_attr = __ATTR(_name, _mode, _show, _store),	\
		.need = (_need),					\
		.index = (_index),					\
	}
#define LCW_ATTR_RO(_name, _need)	LCW_ATTR(_name, 0444, _name##_show, NULL, _need, 0)
#define LCW_ATTR_RW(_name, _need)	LCW_ATTR(_name, 0644, _name##_show, _name##_store, _need, 0)
#define LCW_ATTR_WO(_name, _need)	LCW_ATTR(_name, 0200, NULL, _name##_store, _need, 0)
#define LCW_LIMIT_ATTR(_name, _need, _limit)	\
	LCW_ATTR(_name, 0644, lcw_limit_show, lcw_limit_store, _need, _limit)
#define LCW_RANGE_ATTR(_name, _need, _limit)	\
	LCW_ATTR(_name##_range, 0444, lcw_limit_range_show, NULL, _need, _limit)

LCW_ATTR(win_key_lock, 0644, lcw_lock_show, lcw_lock_store, LCW_NEED_GZ, LCW_LOCK_WIN);
LCW_ATTR(touchpad_lock, 0644, lcw_lock_show, lcw_lock_store, LCW_NEED_GZ, LCW_LOCK_TP);
LCW_ATTR_RO(thermal_mode_selected, LCW_NEED_GZ);
LCW_ATTR_RO(thermal_mode_effective, LCW_NEED_GZ);
LCW_ATTR_RO(ac_full_power, LCW_NEED_GZ);
LCW_ATTR_RO(gpu_oc_supported, LCW_NEED_GZ);
LCW_ATTR_RW(panel_overdrive, LCW_NEED_OD);
LCW_ATTR(fan_fullspeed, 0644, fan_fullspeed_show, lcw_fullspeed_store, LCW_NEED_ALWAYS, 0);
LCW_ATTR_RW(fan_curve, LCW_NEED_CURVE);
LCW_ATTR_RO(fan_curve_min, LCW_NEED_CURVE);
LCW_ATTR_WO(custom_prepare, LCW_NEED_PREPARE);
LCW_LIMIT_ATTR(ppt_pl1_spl, LCW_NEED_CPU, LCW_LIMIT_PL1_SPL);
LCW_RANGE_ATTR(ppt_pl1_spl, LCW_NEED_CPU, LCW_LIMIT_PL1_SPL);
LCW_LIMIT_ATTR(ppt_pl2_sppt, LCW_NEED_CPU, LCW_LIMIT_PL2_SPPT);
LCW_RANGE_ATTR(ppt_pl2_sppt, LCW_NEED_CPU, LCW_LIMIT_PL2_SPPT);
LCW_LIMIT_ATTR(ppt_pl3_fppt, LCW_NEED_CPU, LCW_LIMIT_PL3_FPPT);
LCW_RANGE_ATTR(ppt_pl3_fppt, LCW_NEED_CPU, LCW_LIMIT_PL3_FPPT);
LCW_LIMIT_ATTR(cpu_temp, LCW_NEED_CPU, LCW_LIMIT_CPU_TEMP);
LCW_RANGE_ATTR(cpu_temp, LCW_NEED_CPU, LCW_LIMIT_CPU_TEMP);
LCW_LIMIT_ATTR(gpu_ctgp, LCW_NEED_GPU, LCW_LIMIT_GPU_CTGP);
LCW_RANGE_ATTR(gpu_ctgp, LCW_NEED_GPU, LCW_LIMIT_GPU_CTGP);
LCW_LIMIT_ATTR(gpu_ppab, LCW_NEED_GPU, LCW_LIMIT_GPU_PPAB);
LCW_RANGE_ATTR(gpu_ppab, LCW_NEED_GPU, LCW_LIMIT_GPU_PPAB);
LCW_LIMIT_ATTR(gpu_temp_limit, LCW_NEED_GPU, LCW_LIMIT_GPU_TEMP);
LCW_RANGE_ATTR(gpu_temp_limit, LCW_NEED_GPU, LCW_LIMIT_GPU_TEMP);
LCW_ATTR_RW(gpu_mux, LCW_NEED_MUX);
LCW_ATTR_RW(igpu_mode, LCW_NEED_IGPU);
LCW_ATTR_WO(dgpu_notify, LCW_NEED_IGPU);

/*
 * The settings live on the WMI device itself, so their path is fixed
 * (/sys/bus/wmi/devices/<fan GUID>/...), unlike the hwmon number.
 */
static struct attribute *lcw_fw_attrs[] = {
	&lcw_attr_win_key_lock.dev_attr.attr,
	&lcw_attr_touchpad_lock.dev_attr.attr,
	&lcw_attr_thermal_mode_selected.dev_attr.attr,
	&lcw_attr_thermal_mode_effective.dev_attr.attr,
	&lcw_attr_ac_full_power.dev_attr.attr,
	&lcw_attr_gpu_oc_supported.dev_attr.attr,
	&lcw_attr_panel_overdrive.dev_attr.attr,
	&lcw_attr_fan_fullspeed.dev_attr.attr,
	&lcw_attr_fan_curve.dev_attr.attr,
	&lcw_attr_fan_curve_min.dev_attr.attr,
	&lcw_attr_custom_prepare.dev_attr.attr,
	&lcw_attr_ppt_pl1_spl.dev_attr.attr,
	&lcw_attr_ppt_pl1_spl_range.dev_attr.attr,
	&lcw_attr_ppt_pl2_sppt.dev_attr.attr,
	&lcw_attr_ppt_pl2_sppt_range.dev_attr.attr,
	&lcw_attr_ppt_pl3_fppt.dev_attr.attr,
	&lcw_attr_ppt_pl3_fppt_range.dev_attr.attr,
	&lcw_attr_cpu_temp.dev_attr.attr,
	&lcw_attr_cpu_temp_range.dev_attr.attr,
	&lcw_attr_gpu_ctgp.dev_attr.attr,
	&lcw_attr_gpu_ctgp_range.dev_attr.attr,
	&lcw_attr_gpu_ppab.dev_attr.attr,
	&lcw_attr_gpu_ppab_range.dev_attr.attr,
	&lcw_attr_gpu_temp_limit.dev_attr.attr,
	&lcw_attr_gpu_temp_limit_range.dev_attr.attr,
	&lcw_attr_gpu_mux.dev_attr.attr,
	&lcw_attr_igpu_mode.dev_attr.attr,
	&lcw_attr_dgpu_notify.dev_attr.attr,
	NULL
};

/* Driver groups are added after probe, so drvdata is set by then. */
static umode_t lcw_fw_visible(struct kobject *kobj, struct attribute *attr, int n)
{
	const struct lcw_priv *priv = dev_get_drvdata(kobj_to_dev(kobj));
	const struct lcw_attr *la = container_of(attr, struct lcw_attr, dev_attr.attr);

	return priv->features & BIT(la->need) ? attr->mode : 0;
}

static const struct attribute_group lcw_fw_group = {
	.attrs = lcw_fw_attrs,
	.is_visible = lcw_fw_visible,
};
__ATTRIBUTE_GROUPS(lcw_fw);

/*
 * DMFS from the fan table block, instance 0 (72 bytes). The block's AML
 * fills a global buffer, so it is read once, under the module lock.
 * Returns 8..10, or 0 if unavailable.
 */
static u8 lcw_read_dmfs(void)
{
	struct acpi_buffer out = { ACPI_ALLOCATE_BUFFER, NULL };
	union acpi_object *obj;
	u8 dmfs = 0;

	lockdep_assert_held(&lcw_fw_mutex);

	if (ACPI_FAILURE(wmi_query_block(LCW_FAN_TABLE_GUID, 0, &out)))
		return 0;

	obj = out.pointer;
	if (obj && obj->type == ACPI_TYPE_BUFFER && obj->buffer.length == LCW_FAN_TABLE_SIZE)
		dmfs = obj->buffer.pointer[LCW_FAN_TABLE_DMFS];
	kfree(obj);

	return dmfs >= LCW_DMFS_MIN && dmfs <= LCW_CURVE_MAX_LEVEL ? dmfs : 0;
}

/* Probe-time facts that decide which settings exist (lcw_fw_visible()). */
static void lcw_detect(struct lcw_priv *priv)
{
	bool cpu = wmi_has_guid(LCW_CPU_METHOD_GUID);
	bool gpu = wmi_has_guid(LCW_GPU_METHOD_GUID);
	u32 v;

	priv->features = BIT(LCW_NEED_ALWAYS);
	if (cpu)
		priv->features |= BIT(LCW_NEED_CPU);
	if (gpu)
		priv->features |= BIT(LCW_NEED_GPU);

	guard(mutex)(&lcw_fw_mutex);

	if (wmi_has_guid(LCW_GAMEZONE_GUID)) {
		priv->features |= BIT(LCW_NEED_GZ);
		if (cpu && gpu)
			priv->features |= BIT(LCW_NEED_PREPARE);
		if (!lcw_fw_get(LCW_GZ_OD_SUPPORT, &v) && v == 1)
			priv->features |= BIT(LCW_NEED_OD);
		if (!lcw_fw_get(LCW_GZ_MUX_SUPPORT, &v) && v > 0)
			priv->features |= BIT(LCW_NEED_MUX);
		if (!lcw_fw_get(LCW_GZ_IGPU_SUPPORT, &v) &&
		    (v & LCW_IGPU_BOTH) == LCW_IGPU_BOTH)
			priv->features |= BIT(LCW_NEED_IGPU);
	}

	priv->dmfs = lcw_read_dmfs();
	if (priv->dmfs)
		priv->features |= BIT(LCW_NEED_CURVE);
}

/*
 * Machines whose firmware has been checked to handle every call of this
 * driver exactly as described above: the fan getters of lcw_queries and the
 * fan setters 2 and 6 (buffer layout of 6), every entry of lcw_fw_calls
 * with its argument and result (including the getter layouts of
 * lcw_layouts, the getters that fill empty slots, CPU 17 only storing its
 * slot outside cross-load, and GZ 65 returning 0/1), the fan table block
 * (72 bytes, DMFS at 0x3C) and the custom-mode facts behind custom_prepare
 * and lcw_custom_active(). To add a model, check its AML for all of these
 * first (and that no listed ID returns holding the EC mutex), then add an
 * entry (sys_vendor + exact machine type).
 *
 * The check runs at probe time: the WMI modalias autoloads the module on any
 * machine exposing the fan GUID, and there it simply stays unbound.
 */
static const struct dmi_system_id lcw_allowlist[] = {
	{
		.ident = "Legion 5 Pro 16ARH7H (82RG)",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "LENOVO"),
			DMI_EXACT_MATCH(DMI_PRODUCT_NAME, "82RG"),
		},
	},
	{ }
};

static bool force;
module_param_unsafe(force, bool, 0444);
MODULE_PARM_DESC(force,
		 "Bind on machines missing from the DMI allowlist (unsafe: other firmware may fault on these WMI calls)");

static int lcw_probe(struct wmi_device *wdev, const void *context)
{
	struct device *dev = &wdev->dev;
	struct device *hwmon;
	struct lcw_priv *priv;
	int i, ret;

	if (!dmi_first_match(lcw_allowlist)) {
		if (!force) {
			dev_info(dev, "machine not in allowlist, not binding\n");
			return -ENODEV;
		}
		dev_warn(dev, "machine not in allowlist, binding anyway because force=1\n");
	}

	priv = devm_kzalloc(dev, sizeof(*priv), GFP_KERNEL);
	if (!priv)
		return -ENOMEM;

	priv->wdev = wdev;
	priv->igpu_mode = -1;

	for (i = 0; i < LCW_NUM_READINGS; i++) {
		ret = devm_mutex_init(dev, &priv->cache[i].lock);
		if (ret)
			return ret;
	}

	lcw_detect(priv);
	dev_set_drvdata(dev, priv);

	hwmon = devm_hwmon_device_register_with_info(dev, LCW_HWMON_NAME, priv,
						     &lcw_chip_info, lcw_groups);
	return PTR_ERR_OR_ZERO(hwmon);
}

static const struct wmi_device_id lcw_wmi_ids[] = {
	{ .guid_string = LCW_FAN_METHOD_GUID },
	{ }
};
MODULE_DEVICE_TABLE(wmi, lcw_wmi_ids);

static struct wmi_driver lcw_driver = {
	.driver = {
		.name = "legion_control_wmi",
		.probe_type = PROBE_PREFER_ASYNCHRONOUS,
		.dev_groups = lcw_fw_groups,
	},
	.id_table = lcw_wmi_ids,
	.probe = lcw_probe,
	/* All state is per device, so multiple instances are fine. */
	.no_singleton = true,
};
module_wmi_driver(lcw_driver);

MODULE_DESCRIPTION("Fan and EC sensors and firmware settings for Lenovo Legion laptops (unofficial)");
MODULE_LICENSE("GPL");
