// SPDX-License-Identifier: GPL-2.0-only
/*
 * Legion Control sensors: fan speeds and embedded controller temperatures of Lenovo Legion
 * and LOQ laptops whose firmware was reviewed byte by byte. Read-only.
 *
 * Unofficial and not affiliated with Lenovo. Written from interoperability facts (GUIDs,
 * method IDs, encodings) only; no Lenovo code or text is included.
 *
 * At load the module reads the firmware's ACPI tables (lcs_index.c) and compares them with
 * the reviewed firmware of lcs_known.h: which object each GUID means, the bytes of the
 * method behind it, and every object that method uses for these calls. Only where all of it
 * is the same does it register a hwmon device, with the readings of that firmware. On any
 * other laptop nothing of the firmware is ever called, and "status" says why.
 *
 * Every firmware call it can make is one of the getters of lcs_calls[], with a constant
 * input. No input comes from the user, every file is read-only, there is no module
 * parameter, and no alias loads the module: a person has to turn it on.
 */

#include <linux/acpi.h>
#include <linux/array_size.h>
#include <linux/bits.h>
#include <linux/build_bug.h>
#include <linux/cleanup.h>
#include <linux/compiler.h>
#include <linux/delay.h>
#include <linux/device.h>
#include <linux/dmi.h>
#include <linux/err.h>
#include <linux/hwmon.h>
#include <linux/init.h>
#include <linux/jiffies.h>
#include <linux/lockdep.h>
#include <linux/math64.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/pci.h>
#include <linux/platform_device.h>
#include <linux/pm.h>
#include <linux/pm_runtime.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/sysfs.h>
#include <linux/types.h>
#include <linux/unaligned.h>
#include <linux/units.h>
#include <linux/vgaarb.h>

/*
 * The calls. The handlers hold getters and setters side by side and check nothing, so a call
 * gets its number only from the constructors below, which do not build with any other ID
 * than the reviewed ones: fan method 7 (fan 0 or 1, RPM), fan method 8 (sensor 3 or 4, °C),
 * GameZone methods 8 and 9 (RPM) and 18 (°C), and method 17 of the "Other" interface, its
 * getter, with the ID of the speed of fan 1 or 2.
 */
enum lcs_call_id {
	LCS_CALL_NONE,		/* never valid */
	LCS_CALL_FAN7_0,
	LCS_CALL_FAN7_1,
	LCS_CALL_FAN8_3,
	LCS_CALL_FAN8_4,
	LCS_CALL_GZ_8,
	LCS_CALL_GZ_9,
	LCS_CALL_GZ_18,
	LCS_CALL_OTHER_FAN1,
	LCS_CALL_OTHER_FAN2,
	LCS_NUM_CALLS,
};

#define LCS_FAN7(fan)								\
	(LCS_CALL_FAN7_0 + (fan) +						\
	 BUILD_BUG_ON_ZERO((fan) != 0 && (fan) != 1, "fan method 7: only fans 0 and 1"))
#define LCS_FAN8(sensor)							\
	(LCS_CALL_FAN8_3 + (sensor) - 3 +					\
	 BUILD_BUG_ON_ZERO((sensor) != 3 && (sensor) != 4, "fan method 8: only sensors 3 and 4"))
#define LCS_GZ(method)								\
	(((method) == 18 ? LCS_CALL_GZ_18 : LCS_CALL_GZ_8 + (method) - 8) +	\
	 BUILD_BUG_ON_ZERO((method) != 8 && (method) != 9 && (method) != 18,	\
			   "GameZone: only getters 8, 9 and 18"))
#define LCS_OTHER(id)								\
	(LCS_CALL_OTHER_FAN1 + (id) - 0x04030001 +				\
	 BUILD_BUG_ON_ZERO((id) != 0x04030001 && (id) != 0x04030002,		\
			   "Other: only the speeds of fans 1 and 2"))

#include "lcs_known.h"

/*
 * One object, so that everything in it is static: the checks cannot be called from outside,
 * and nothing is added to the kernel's names.
 */
#include "lcs_index.h"
#include "lcs_index.c"

#define LCS_NAME_STRING		"legion_control_sensors"

/* The readings are served from a cache for this long, whoever asks; errors too. */
#define LCS_CACHE_MS		5000
/* From the end of one firmware call to the next, at least. */
#define LCS_GAP_MS		250
/*
 * A handler answers in a few milliseconds. One that takes longer than this waits for a lock
 * or for the embedded controller: its answer is not used, and it is left alone for a while.
 */
#define LCS_SLOW_MS		2000
#define LCS_BACKOFF_MS		60000
/* After so many slow calls no other is made until the module is loaded again. */
#define LCS_MAX_SLOW		3
/* After a resume the embedded controller first takes its readings again. */
#define LCS_SETTLE_MS		3000

/* A value outside these is not what was reviewed. 1..99 RPM would be a fan in hundreds. */
#define LCS_MIN_RPM		100
#define LCS_MAX_RPM		12000
#define LCS_MAX_CELSIUS		125

/**
 * struct lcs_call - one firmware getter call
 * @iface:  enum lcs_iface
 * @method: WMI method ID; 0 is none
 * @length: bytes of @input
 * @dgpu:   a reading of the discrete GPU
 * @input:  the whole input
 */
struct lcs_call {
	u8 iface;
	u8 method;
	u8 length;
	bool dgpu;
	u8 input[8];
};

/* Every call there is. "Other" takes two le32, the ID and 0; GameZone one, not used: 0. */
static const struct lcs_call lcs_calls[LCS_NUM_CALLS] = {
	[LCS_CALL_FAN7_0]	= { LCS_IFACE_FAN, 7, 1, false, { 0 } },
	[LCS_CALL_FAN7_1]	= { LCS_IFACE_FAN, 7, 1, false, { 1 } },
	[LCS_CALL_FAN8_3]	= { LCS_IFACE_FAN, 8, 1, false, { 3 } },
	[LCS_CALL_FAN8_4]	= { LCS_IFACE_FAN, 8, 1, true, { 4 } },
	[LCS_CALL_GZ_8]		= { LCS_IFACE_GZ, 8, 4, false, { 0 } },
	[LCS_CALL_GZ_9]		= { LCS_IFACE_GZ, 9, 4, false, { 0 } },
	[LCS_CALL_GZ_18]	= { LCS_IFACE_GZ, 18, 4, false, { 0 } },
	[LCS_CALL_OTHER_FAN1]	= { LCS_IFACE_OTHER, 17, 8, false, { 0x01, 0x00, 0x03, 0x04 } },
	[LCS_CALL_OTHER_FAN2]	= { LCS_IFACE_OTHER, 17, 8, false, { 0x02, 0x00, 0x03, 0x04 } },
};

/* Machine types with their own, complete module (legion_control_wmi). */
static const char * const lcs_refused[] = { "82RG" };

static const char * const lcs_code_names[LCS_NUM_CODES] = {
	[LCS_LIMIT]		= "LIMIT",
	[LCS_INCOMPLETE]	= "INCOMPLETE",
	[LCS_WDG_DYNAMIC]	= "WDG_DYNAMIC",
	[LCS_NO_GUID]		= "NO_GUID",
	[LCS_DUP_GUID]		= "DUP_GUID",
	[LCS_WDG_MAP]		= "WDG_MAP",
	[LCS_NO_HANDLER]	= "NO_HANDLER",
	[LCS_CONDITIONAL]	= "CONDITIONAL",
	[LCS_DIGEST]		= "DIGEST",
	[LCS_RESOLVE]		= "RESOLVE",
	[LCS_FANS_MAINLINE]	= "FANS_MAINLINE",
	[LCS_NOT_LIVE]		= "NOT_LIVE",
	[LCS_OK]		= "OK",
};

/* Fans and temperatures there may be, of each. */
#define LCS_CHANNELS	2

/**
 * struct lcs_reading - one hwmon channel
 * @channel: what it reads; NULL when this firmware does not have it
 * @valid:   @value or @error is of the last call
 * @expires: jiffies: until then no other call is made
 * @error:   0 or a negative error
 * @value:   in hwmon's unit
 */
struct lcs_reading {
	const struct lcs_channel *channel;
	bool valid;
	unsigned long expires;
	int error;
	long value;
};

/* Fixed after init. */
static u8 lcs_codes[ARRAY_SIZE(lcs_manifests)];

/* Serialises the firmware calls and protects everything below; channels are fixed after init. */
static DEFINE_MUTEX(lcs_lock);
static struct lcs_reading lcs_fans[LCS_CHANNELS];
static struct lcs_reading lcs_temps[LCS_CHANNELS];
static bool lcs_called;			/* a call was made, ... */
static unsigned long lcs_last_call;	/* ... which ended then (jiffies) */
static unsigned int lcs_slow_calls;
static bool lcs_stopped;		/* written under the lock, read without it by status */
static bool lcs_asleep;
static bool lcs_settling;		/* after a resume, until lcs_settled (jiffies) */
static unsigned long lcs_settled;

/* ---- readings ---- */

/*
 * The only firmware call of the module. Gives the integer the getter returns; *@slow when
 * the call took too long, whatever it returned.
 */
static int lcs_evaluate(const struct lcs_call *call, u32 *value, bool *slow)
{
	u8 input[sizeof(call->input)];
	struct acpi_buffer in = { call->length, input };
	struct acpi_buffer out = { ACPI_ALLOCATE_BUFFER, NULL };
	unsigned long start = jiffies;
	union acpi_object *obj;
	acpi_status status;
	int ret = 0;

	lockdep_assert_held(&lcs_lock);
	memcpy(input, call->input, sizeof(input));
	status = wmi_evaluate_method(lcs_guids[call->iface], 0, call->method, &in, &out);
	*slow = time_after(jiffies, start + msecs_to_jiffies(LCS_SLOW_MS));
	if (ACPI_FAILURE(status))
		return -EIO;

	obj = out.pointer;
	if (obj && obj->type == ACPI_TYPE_INTEGER && obj->integer.value <= U32_MAX)
		*value = obj->integer.value;
	else if (obj && obj->type == ACPI_TYPE_BUFFER && obj->buffer.length >= sizeof(u32))
		*value = get_unaligned_le32(obj->buffer.pointer);
	else
		ret = -EIO;
	kfree(obj);
	return ret;
}

/* From the firmware's number to hwmon's unit, if it can be a reading at all. */
static int lcs_scale(const struct lcs_channel *channel, u32 raw, long *value)
{
	u64 scaled = div_u64((u64)raw * channel->mul, channel->div);

	if (channel->type == LCS_FAN) {
		if (scaled && (scaled < LCS_MIN_RPM || scaled > LCS_MAX_RPM))
			return -EIO;
		*value = scaled;
		return 0;
	}

	/* The embedded controller gives 0 for a sensor that is off. */
	if (!scaled)
		return -ENODATA;
	if (scaled > LCS_MAX_CELSIUS)
		return -EIO;
	*value = scaled * MILLIDEGREE_PER_DEGREE;
	return 0;
}

static void lcs_refresh(struct lcs_reading *reading)
{
	unsigned long gap = msecs_to_jiffies(LCS_GAP_MS);
	unsigned long since = jiffies - lcs_last_call;
	unsigned int keep = LCS_CACHE_MS;
	bool slow;
	u32 raw;

	lockdep_assert_held(&lcs_lock);
	if (lcs_called && since < gap)
		msleep(jiffies_to_msecs(gap - since));

	reading->error = lcs_evaluate(&lcs_calls[reading->channel->call], &raw, &slow);
	lcs_called = true;
	lcs_last_call = jiffies;

	if (slow) {
		reading->error = -EIO;
		keep = LCS_BACKOFF_MS;
		if (++lcs_slow_calls >= LCS_MAX_SLOW)
			WRITE_ONCE(lcs_stopped, true);
	} else if (!reading->error) {
		reading->error = lcs_scale(reading->channel, raw, &reading->value);
	}
	reading->expires = jiffies + msecs_to_jiffies(keep);
	reading->valid = true;
}

/*
 * A discrete GPU is powered off, or on its way there. The firmware's reading of its
 * temperature only asks the embedded controller, but would say nothing of it then.
 */
static bool lcs_dgpu_suspended(void)
{
	struct pci_dev *pdev = NULL;

	while ((pdev = pci_get_base_class(PCI_BASE_CLASS_DISPLAY, pdev))) {
		bool discrete = pdev->vendor == PCI_VENDOR_ID_NVIDIA ||
				(pdev->vendor == PCI_VENDOR_ID_ATI &&
				 pdev != vga_default_device());

		if (discrete && pm_runtime_suspended(&pdev->dev)) {
			pci_dev_put(pdev);
			return true;
		}
	}
	return false;
}

static int lcs_read(struct lcs_reading *reading, long *value)
{
	guard(mutex)(&lcs_lock);

	if (lcs_asleep)
		return -EAGAIN;
	if (lcs_settling) {
		if (time_before(jiffies, lcs_settled))
			return -EAGAIN;
		lcs_settling = false;
	}
	if (lcs_calls[reading->channel->call].dgpu && lcs_dgpu_suspended())
		return -ENODATA;

	if (!reading->valid || time_after_eq(jiffies, reading->expires)) {
		if (lcs_stopped)
			return -EIO;
		lcs_refresh(reading);
	}
	if (reading->error)
		return reading->error;
	*value = reading->value;
	return 0;
}

/* ---- hwmon ---- */

static struct lcs_reading *lcs_reading_of(enum hwmon_sensor_types type, int channel)
{
	struct lcs_reading *reading;

	if (channel < 0 || channel >= LCS_CHANNELS)
		return NULL;
	if (type == hwmon_fan)
		reading = &lcs_fans[channel];
	else if (type == hwmon_temp)
		reading = &lcs_temps[channel];
	else
		return NULL;
	return reading->channel ? reading : NULL;
}

static umode_t lcs_hwmon_visible(const void *data, enum hwmon_sensor_types type, u32 attr,
				 int channel)
{
	return lcs_reading_of(type, channel) ? 0444 : 0;
}

static int lcs_hwmon_read(struct device *dev, enum hwmon_sensor_types type, u32 attr, int channel,
			  long *value)
{
	struct lcs_reading *reading = lcs_reading_of(type, channel);

	if (!reading || attr != (type == hwmon_fan ? (u32)hwmon_fan_input : (u32)hwmon_temp_input))
		return -EOPNOTSUPP;
	return lcs_read(reading, value);
}

static int lcs_hwmon_read_string(struct device *dev, enum hwmon_sensor_types type, u32 attr,
				 int channel, const char **str)
{
	struct lcs_reading *reading = lcs_reading_of(type, channel);

	if (!reading || attr != (type == hwmon_fan ? (u32)hwmon_fan_label : (u32)hwmon_temp_label))
		return -EOPNOTSUPP;
	*str = reading->channel->label;
	return 0;
}

static const struct hwmon_ops lcs_hwmon_ops = {
	.is_visible = lcs_hwmon_visible,
	.read = lcs_hwmon_read,
	.read_string = lcs_hwmon_read_string,
};

static const struct hwmon_channel_info * const lcs_hwmon_info[] = {
	HWMON_CHANNEL_INFO(fan,
			   HWMON_F_INPUT | HWMON_F_LABEL,
			   HWMON_F_INPUT | HWMON_F_LABEL),
	HWMON_CHANNEL_INFO(temp,
			   HWMON_T_INPUT | HWMON_T_LABEL,
			   HWMON_T_INPUT | HWMON_T_LABEL),
	NULL
};

static const struct hwmon_chip_info lcs_chip_info = {
	.ops = &lcs_hwmon_ops,
	.info = lcs_hwmon_info,
};

/* ---- the device ---- */

/* One line for each reviewed firmware, "<id> <code>", and "stopped" after the slow calls. */
static ssize_t status_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	unsigned int i;
	int len = 0;

	for (i = 0; i < ARRAY_SIZE(lcs_manifests); i++)
		len += sysfs_emit_at(buf, len, "%s %s\n", lcs_manifests[i].id,
				     lcs_code_names[lcs_codes[i]]);
	/* Without the lock, which a firmware call may hold for long. */
	if (READ_ONCE(lcs_stopped))
		len += sysfs_emit_at(buf, len, "stopped\n");
	return len;
}
static DEVICE_ATTR_RO(status);

static struct attribute *lcs_attrs[] = {
	&dev_attr_status.attr,
	NULL
};
ATTRIBUTE_GROUPS(lcs);

static void lcs_forget(struct lcs_reading *reading)
{
	lockdep_assert_held(&lcs_lock);
	/* An error stays for its time, a slow call's above all. */
	if (!reading->error)
		reading->valid = false;
}

/* Waits for the call in progress; there is no other until lcs_complete(). */
static int lcs_prepare(struct device *dev)
{
	unsigned int i;

	guard(mutex)(&lcs_lock);
	lcs_asleep = true;
	for (i = 0; i < LCS_CHANNELS; i++) {
		lcs_forget(&lcs_fans[i]);
		lcs_forget(&lcs_temps[i]);
	}
	return 0;
}

/* After a resume, and after a suspend that failed. */
static void lcs_complete(struct device *dev)
{
	guard(mutex)(&lcs_lock);
	lcs_asleep = false;
	lcs_settling = true;
	lcs_settled = jiffies + msecs_to_jiffies(LCS_SETTLE_MS);
}

static const struct dev_pm_ops lcs_pm_ops = {
	.prepare = lcs_prepare,
	.complete = lcs_complete,
};

static int __init lcs_probe(struct platform_device *pdev)
{
	struct device *hwmon;
	bool any = false;
	int i;

	for (i = 0; i < LCS_CHANNELS; i++)
		any |= lcs_fans[i].channel || lcs_temps[i].channel;
	if (!any) {
		dev_info(&pdev->dev, "no reviewed firmware here, nothing to show\n");
		return 0;
	}

	hwmon = devm_hwmon_device_register_with_info(&pdev->dev, LCS_NAME_STRING, NULL,
						     &lcs_chip_info, NULL);
	return PTR_ERR_OR_ZERO(hwmon);
}

/* Cannot be bound or unbound by hand: platform_create_bundle() sees to it. */
static struct platform_driver lcs_driver = {
	.driver = {
		.name = LCS_NAME_STRING,
		.dev_groups = lcs_groups,
		.pm = pm_sleep_ptr(&lcs_pm_ops),
	},
};

static struct platform_device *lcs_device;

/* ---- loading ---- */

static bool __init lcs_machine_is_allowed(void)
{
	const char *vendor = dmi_get_system_info(DMI_SYS_VENDOR);
	const char *product = dmi_get_system_info(DMI_PRODUCT_NAME);
	unsigned int i;

	if (!vendor || !product || strcmp(vendor, "LENOVO"))
		return false;
	for (i = 0; i < ARRAY_SIZE(lcs_refused); i++) {
		if (strstarts(product, lcs_refused[i]))
			return false;
	}
	return true;
}

/*
 * The WMI core has a device for the GUID, and the first one, which it would call, belongs to
 * the reviewed ACPI device. Looks at the WMI bus only, no AML runs.
 */
static bool __init lcs_is_live(const struct lcs_manifest *m)
{
	const char *guid = lcs_guids[m->iface];
	const char *uid;

	if (wmi_instance_count(guid) < 1)
		return false;
	uid = wmi_get_acpi_device_uid(guid);
	return uid && !strcmp(uid, m->uid);
}

/* Offers the channels of @m; one that another manifest gives already stays that one's. */
static void __init lcs_offer(const struct lcs_manifest *m, u32 channels)
{
	unsigned int i;

	for (i = 0; i < m->nch; i++) {
		const struct lcs_channel *channel = &m->ch[i];
		struct lcs_reading *reading;

		if (!(channels & BIT(i)))
			continue;
		/* The call goes to the handler that was checked, and is one of the list. */
		if (WARN_ON_ONCE(!channel->index || channel->index > LCS_CHANNELS ||
				 !channel->call || channel->call >= LCS_NUM_CALLS ||
				 lcs_calls[channel->call].iface != m->iface))
			continue;
		reading = channel->type == LCS_FAN ? &lcs_fans[channel->index - 1] :
						     &lcs_temps[channel->index - 1];
		if (!reading->channel)
			reading->channel = channel;
	}
}

/* Compares the firmware with every manifest. Calls nothing of it. */
static int __init lcs_verify(void)
{
	struct lcs_index *index;
	unsigned int i;
	u32 channels;

	index = lcs_index_open();
	if (IS_ERR(index))
		return PTR_ERR(index);

	for (i = 0; i < ARRAY_SIZE(lcs_manifests); i++) {
		const struct lcs_manifest *m = &lcs_manifests[i];

		lcs_codes[i] = lcs_check(index, m, &channels);
		if (lcs_codes[i] != LCS_OK)
			continue;
		if (!lcs_is_live(m)) {
			lcs_codes[i] = LCS_NOT_LIVE;
			continue;
		}
		lcs_offer(m, channels);
	}

	lcs_index_close(index);
	return 0;
}

static int __init lcs_init(void)
{
	int ret;

	if (!lcs_machine_is_allowed())
		return -ENODEV;

	ret = lcs_verify();
	if (ret)
		return ret;

	lcs_device = platform_create_bundle(&lcs_driver, lcs_probe, NULL, 0, NULL, 0);
	return PTR_ERR_OR_ZERO(lcs_device);
}
module_init(lcs_init);

static void __exit lcs_exit(void)
{
	platform_device_unregister(lcs_device);
	platform_driver_unregister(&lcs_driver);
}
module_exit(lcs_exit);

MODULE_DESCRIPTION("Fan speeds and temperatures of reviewed Lenovo Legion and LOQ firmware (unofficial)");
MODULE_LICENSE("GPL");
MODULE_VERSION("0.1.0");
