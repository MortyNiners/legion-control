/* SPDX-License-Identifier: GPL-2.0-only */
/* Minimal userspace stand-ins for the kernel APIs used by legion_control_wmi.c. */
#ifndef FAKE_KERNEL_H
#define FAKE_KERNEL_H

#include <assert.h>
#include <ctype.h>
#include <errno.h>
#include <limits.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;
typedef unsigned short umode_t;

#ifndef ENODATA
#define ENODATA 61
#endif
#define EOPNOTSUPP 95

#define __stringify_1(x) #x
#define __stringify(x) __stringify_1(x)
#define FK_CONCAT1(a, b) a##b
#define FK_CONCAT(a, b) FK_CONCAT1(a, b)

#define BUILD_BUG_ON_ZERO(e, msg) ((int)(sizeof(struct { _Static_assert(!(e), msg); int _x; }) * 0))
#define ARRAY_SIZE(a) (sizeof(a) / sizeof((a)[0]))
#define BIT(n) (1UL << (n))
#define min_t(t, a, b) ((t)(a) < (t)(b) ? (t)(a) : (t)(b))
#define container_of(ptr, type, member) ((type *)((char *)(ptr) - offsetof(type, member)))
#define container_of_const container_of

extern int fake_warns;
#define WARN_ON_ONCE(c) ({ int __w = !!(c); if (__w) { fake_warns++; fprintf(stderr, "WARN %s:%d\n", __FILE__, __LINE__); } __w; })

/* time */
#define HZ 1000
extern unsigned long jiffies;
#define msecs_to_jiffies(ms) ((unsigned long)(ms))
#define time_after(a, b) ((long)((b) - (a)) < 0)
#define time_after_eq(a, b) ((long)((a) - (b)) >= 0)
static inline void msleep(unsigned int ms) { jiffies += ms; }

/* locking */
struct mutex { int locked; };
#define DEFINE_MUTEX(name) struct mutex name = { 0 }
static inline void mutex_lock(struct mutex *m) { assert(!m->locked); m->locked = 1; }
static inline void mutex_unlock(struct mutex *m) { assert(m->locked); m->locked = 0; }
#define lockdep_assert_held(m) assert((m)->locked)
typedef struct { struct mutex *m; } guard_mutex_t;
static inline guard_mutex_t guard_mutex_init(struct mutex *m) { mutex_lock(m); return (guard_mutex_t){ m }; }
static inline void guard_mutex_cleanup(guard_mutex_t *g) { mutex_unlock(g->m); }
#define guard(type) \
	guard_##type##_t FK_CONCAT(__guard_, __COUNTER__) __attribute__((cleanup(guard_##type##_cleanup))) = guard_##type##_init

/* memory */
#define GFP_KERNEL 0
static inline void kfree(const void *p) { free((void *)p); }
#define IS_ERR(p) ((unsigned long)(p) >= (unsigned long)-4095)
#define PTR_ERR_OR_ZERO(p) (IS_ERR(p) ? (int)(long)(p) : 0)

/* unaligned */
static inline u32 get_unaligned_le32(const void *p) { const u8 *b = p; return b[0] | b[1] << 8 | b[2] << 16 | (u32)b[3] << 24; }
static inline void put_unaligned_le32(u32 v, void *p) { u8 *b = p; b[0] = v; b[1] = v >> 8; b[2] = v >> 16; b[3] = v >> 24; }
static inline void put_unaligned_le16(u16 v, void *p) { u8 *b = p; b[0] = v; b[1] = v >> 8; }

#define MILLIDEGREE_PER_DEGREE 1000

/* strings */
static inline int kstrtou32(const char *s, unsigned int base, u32 *res)
{
	unsigned long long v = 0;
	const char *p = s;

	assert(base == 10);
	if (*p == '+')
		p++;
	if (!isdigit((unsigned char)*p))
		return -EINVAL;
	while (isdigit((unsigned char)*p)) {
		v = v * 10 + (*p++ - '0');
		if (v > UINT32_MAX)
			return -ERANGE;
	}
	if (*p == '\n')
		p++;
	if (*p)
		return -EINVAL;
	*res = v;
	return 0;
}

static inline int kstrtobool(const char *s, bool *res)
{
	switch (s[0]) {
	case 'y': case 'Y': case 't': case 'T': case '1': *res = true; return 0;
	case 'n': case 'N': case 'f': case 'F': case '0': *res = false; return 0;
	case 'o': case 'O':
		if (s[1] == 'n' || s[1] == 'N') { *res = true; return 0; }
		if (s[1] == 'f' || s[1] == 'F') { *res = false; return 0; }
		return -EINVAL;
	default: return -EINVAL;
	}
}

static inline char *strim(char *s)
{
	size_t n = strlen(s);

	while (n && isspace((unsigned char)s[n - 1]))
		s[--n] = '\0';
	while (*s && isspace((unsigned char)*s))
		s++;
	return s;
}

/* sysfs / devices */
#define PAGE_SIZE 4096
struct kobject { int dummy; };
struct attribute { const char *name; umode_t mode; };
struct device;
struct device_attribute {
	struct attribute attr;
	ssize_t (*show)(struct device *dev, struct device_attribute *attr, char *buf);
	ssize_t (*store)(struct device *dev, struct device_attribute *attr, const char *buf, size_t count);
};
struct attribute_group {
	const char *name;
	umode_t (*is_visible)(struct kobject *, struct attribute *, int);
	struct attribute **attrs;
};
struct device { struct kobject kobj; void *driver_data; };
#define kobj_to_dev(k) container_of(k, struct device, kobj)
static inline void *dev_get_drvdata(const struct device *dev) { return dev->driver_data; }
static inline void dev_set_drvdata(struct device *dev, void *d) { dev->driver_data = d; }
#define VERIFY_OCTAL_PERMISSIONS(m) (m)
#define __ATTR(_name, _mode, _show, _store) { \
	.attr = { .name = __stringify(_name), .mode = VERIFY_OCTAL_PERMISSIONS(_mode) }, \
	.show = _show, .store = _store }
#define DEVICE_ATTR_RO(_name) struct device_attribute dev_attr_##_name = __ATTR(_name, 0444, _name##_show, NULL)
#define __ATTRIBUTE_GROUPS(_name) \
	static const struct attribute_group *_name##_groups[] = { &_name##_group, NULL }
#define ATTRIBUTE_GROUPS(_name) \
	static const struct attribute_group _name##_group = { .attrs = _name##_attrs }; \
	__ATTRIBUTE_GROUPS(_name)

static inline int sysfs_emit_at(char *buf, int at, const char *fmt, ...)
{
	va_list ap;
	int n;

	va_start(ap, fmt);
	n = vsnprintf(buf + at, PAGE_SIZE - at, fmt, ap);
	va_end(ap);
	return n;
}
#define sysfs_emit(buf, ...) sysfs_emit_at(buf, 0, __VA_ARGS__)

static inline void *devm_kzalloc(struct device *dev, size_t n, int gfp) { (void)dev; (void)gfp; return calloc(1, n); }
static inline int devm_mutex_init(struct device *dev, struct mutex *m) { (void)dev; m->locked = 0; return 0; }
#define dev_info(dev, ...) fprintf(stderr, __VA_ARGS__)
#define dev_warn(dev, ...) fprintf(stderr, __VA_ARGS__)

/* driver model */
enum probe_type { PROBE_DEFAULT_STRATEGY, PROBE_PREFER_ASYNCHRONOUS };
struct device_driver { const char *name; int probe_type; const struct attribute_group **dev_groups; };

/* module */
#define module_param_unsafe(n, t, p)
#define MODULE_PARM_DESC(n, d)
#define MODULE_DEVICE_TABLE(t, n)
#define MODULE_DESCRIPTION(d)
#define MODULE_LICENSE(l)
#define module_wmi_driver(d)

/* DMI */
struct dmi_strmatch { int slot; const char *substr; };
struct dmi_system_id { const char *ident; struct dmi_strmatch matches[4]; };
#define DMI_MATCH(a, b) { a, b }
#define DMI_EXACT_MATCH(a, b) { a, b }
enum { DMI_SYS_VENDOR, DMI_PRODUCT_NAME };
extern bool fake_dmi_ok;
static inline const struct dmi_system_id *dmi_first_match(const struct dmi_system_id *l) { return fake_dmi_ok ? l : NULL; }

/* ACPI */
typedef u32 acpi_status;
#define AE_OK 0
#define AE_ERROR 1
#define ACPI_FAILURE(s) ((s) != AE_OK)
#define ACPI_ALLOCATE_BUFFER ((size_t)-1)
struct acpi_buffer { size_t length; void *pointer; };
#define ACPI_TYPE_INTEGER 1
#define ACPI_TYPE_STRING 2
#define ACPI_TYPE_BUFFER 3
union acpi_object {
	u32 type;
	struct { u32 type; u64 value; } integer;
	struct { u32 type; u32 length; u8 *pointer; } buffer;
};
acpi_status wmi_evaluate_method(const char *guid, u8 instance, u32 method_id,
				const struct acpi_buffer *in, struct acpi_buffer *out);
acpi_status wmi_query_block(const char *guid, u8 instance, struct acpi_buffer *out);
bool wmi_has_guid(const char *guid);

/* WMI bus */
struct wmi_buffer { size_t length; void *data; };
struct wmi_device { struct device dev; };
struct wmi_device_id { const char *guid_string; };
struct wmi_driver {
	struct device_driver driver;
	const struct wmi_device_id *id_table;
	bool no_singleton;
	int (*probe)(struct wmi_device *wdev, const void *context);
};
/* <linux/version.h>: 7.0 unless the test is built as 7.1 (run.sh builds both). */
#define KERNEL_VERSION(a, b, c) (((a) << 16) + ((b) << 8) + ((c) > 255 ? 255 : (c)))
#ifdef LCW_FAKE_LINUX_7_1
#define LINUX_VERSION_CODE KERNEL_VERSION(7, 1, 0)
int wmidev_invoke_method(struct wmi_device *wdev, u8 instance, u32 method_id,
			 const struct wmi_buffer *in, struct wmi_buffer *out, size_t min_size);
#else
#define LINUX_VERSION_CODE KERNEL_VERSION(7, 0, 0)
int wmidev_invoke_method(struct wmi_device *wdev, u8 instance, u32 method_id,
			 const struct wmi_buffer *in, struct wmi_buffer *out);
#endif

/* hwmon */
enum hwmon_sensor_types { hwmon_chip, hwmon_temp, hwmon_fan };
enum { hwmon_chip_update_interval = 1 };
enum { hwmon_fan_input = 1, hwmon_fan_label };
enum { hwmon_temp_input = 1, hwmon_temp_label };
#define HWMON_C_UPDATE_INTERVAL 1
#define HWMON_F_INPUT 1
#define HWMON_F_LABEL 2
#define HWMON_T_INPUT 1
#define HWMON_T_LABEL 2
struct hwmon_channel_info { enum hwmon_sensor_types type; const u32 *config; };
#define HWMON_CHANNEL_INFO(stype, ...) \
	(&(const struct hwmon_channel_info) { .type = hwmon_##stype, .config = (const u32 []) { __VA_ARGS__, 0 } })
struct hwmon_ops {
	umode_t visible;
	int (*read)(struct device *, enum hwmon_sensor_types, u32, int, long *);
	int (*read_string)(struct device *, enum hwmon_sensor_types, u32, int, const char **);
};
struct hwmon_chip_info { const struct hwmon_ops *ops; const struct hwmon_channel_info * const *info; };
struct device *devm_hwmon_device_register_with_info(struct device *dev, const char *name, void *drvdata,
						    const struct hwmon_chip_info *info,
						    const struct attribute_group **groups);

#endif
