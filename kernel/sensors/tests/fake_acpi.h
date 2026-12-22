/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Minimal userspace stand-ins for the kernel APIs used by legion_control_sensors.c and
 * lcs_index.c. run.sh makes every <linux/...> header they include this file. What the module
 * must never use (a setter, a data block, an ACPI evaluator, the embedded controller, ports,
 * memory, a module parameter, an alias) is not here, so it does not build with it.
 */
#ifndef FAKE_ACPI_H
#define FAKE_ACPI_H

#include <assert.h>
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
typedef uint32_t __le32;
typedef unsigned short umode_t;

#define U8_MAX	UINT8_MAX
#define U32_MAX	UINT32_MAX
#define __packed __attribute__((packed))
#define __init
#define __exit
#define __initconst

#define __stringify_1(x) #x
#define __stringify(x) __stringify_1(x)
#define FK_CONCAT1(a, b) a##b
#define FK_CONCAT(a, b) FK_CONCAT1(a, b)

#define BUILD_BUG_ON_ZERO(e, msg) ((int)(sizeof(struct { _Static_assert(!(e), msg); int _x; }) * 0))
#define ARRAY_SIZE(a) (sizeof(a) / sizeof((a)[0]))
#define BIT(n) (1UL << (n))
#define min_t(t, a, b) ((t)(a) < (t)(b) ? (t)(a) : (t)(b))
#define max_t(t, a, b) ((t)(a) > (t)(b) ? (t)(a) : (t)(b))
#define min(a, b) min_t(__typeof__(a), a, b)
#define max(a, b) max_t(__typeof__(a), a, b)
#define check_add_overflow(a, b, d) __builtin_add_overflow(a, b, d)
#define roundup_pow_of_two(n) ((n) < 2 ? 1UL : 1UL << (64 - __builtin_clzl((unsigned long)(n) - 1)))
#define READ_ONCE(x) (x)
#define WRITE_ONCE(x, v) ((x) = (v))
#define div_u64(a, b) ((u64)(a) / (u32)(b))
#define strstarts(s, prefix) (!strncmp(s, prefix, strlen(prefix)))

extern int fake_warns;
#define WARN_ON_ONCE(c) ({ int __w = !!(c); if (__w) { fake_warns++; fprintf(stderr, "WARN %s:%d\n", __FILE__, __LINE__); } __w; })

/* How often the module offered to give the CPU away: once for each thing it reads. */
extern u64 fake_steps;
#define cond_resched() ((void)fake_steps++)

/* time */
extern unsigned long jiffies;
#define msecs_to_jiffies(ms) ((unsigned long)(ms))
#define jiffies_to_msecs(j) ((unsigned int)(j))
#define time_after(a, b) ((long)((b) - (a)) < 0)
#define time_before(a, b) time_after(b, a)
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

/* memory: counted, and the one that fake_alloc_fails counts down to fails */
#define GFP_KERNEL 0
extern int fake_allocated;
extern int fake_alloc_fails;
static inline void *kvcalloc(size_t n, size_t size, int gfp)
{
	void *p;

	(void)gfp;
	if (fake_alloc_fails && !--fake_alloc_fails)
		return NULL;
	p = calloc(n, size);
	assert(p);
	fake_allocated++;
	return p;
}
static inline void *kzalloc(size_t size, int gfp) { return kvcalloc(1, size, gfp); }
static inline void kfree(const void *p) { if (p) fake_allocated--; free((void *)p); }
#define kvfree kfree
static inline void fake_free_kfree(void *p) { kfree(*(void **)p); }
#define __free(how) __attribute__((cleanup(fake_free_##how)))

#define ERR_PTR(e) ((void *)(long)(e))
#define PTR_ERR(p) ((long)(p))
#define IS_ERR(p) ((unsigned long)(p) >= (unsigned long)-4095)
#define PTR_ERR_OR_ZERO(p) (IS_ERR(p) ? (int)PTR_ERR(p) : 0)

/* unaligned */
static inline u16 get_unaligned_le16(const void *p) { const u8 *b = p; return b[0] | b[1] << 8; }
static inline u32 get_unaligned_le32(const void *p) { const u8 *b = p; return b[0] | b[1] << 8 | b[2] << 16 | (u32)b[3] << 24; }
static inline u64 get_unaligned_le64(const void *p) { return get_unaligned_le32(p) | (u64)get_unaligned_le32((const u8 *)p + 4) << 32; }
static inline void put_unaligned_le32(u32 v, void *p) { u8 *b = p; b[0] = v; b[1] = v >> 8; b[2] = v >> 16; b[3] = v >> 24; }
static inline void put_unaligned_le64(u64 v, void *p) { put_unaligned_le32(v, p); put_unaligned_le32(v >> 32, (u8 *)p + 4); }
static inline __le32 cpu_to_le32(u32 v) { __le32 le; put_unaligned_le32(v, &le); return le; }

#define MILLIDEGREE_PER_DEGREE 1000

/* random numbers and the hash table's hash: any will do, and the same every time is best */
static inline void get_random_bytes(void *p, size_t n) { memset(p, 0x5a, n); }
typedef struct { unsigned long key[2]; } hsiphash_key_t;
static inline u32 hsiphash_2u32(u32 a, u32 b, const hsiphash_key_t *key)
{
	u64 h = (a ^ key->key[0]) * 0x9e3779b97f4a7c15ULL;

	h = (h ^ (h >> 32) ^ b ^ key->key[1]) * 0xd6e8feb86659fd93ULL;
	return h ^ (h >> 32);
}

/* GUIDs */
typedef struct { u8 b[16]; } guid_t;
static inline bool guid_equal(const guid_t *a, const guid_t *b) { return !memcmp(a, b, sizeof(*a)); }
static inline int guid_parse(const char *text, guid_t *guid)
{
	/* Where each byte of the text goes: the first three groups are little-endian. */
	static const u8 order[16] = { 3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15 };
	unsigned int value;
	int i;

	for (i = 0; i < 16; i++) {
		if (i == 4 || i == 6 || i == 8 || i == 10) {
			if (*text++ != '-')
				return -EINVAL;
		}
		if (sscanf(text, "%2x", &value) != 1)
			return -EINVAL;
		guid->b[order[i]] = value;
		text += 2;
	}
	return *text ? -EINVAL : 0;
}

/* SHA-256 (FIPS 180-4), one block at a time; test.c checks it with the standard's examples. */
#define SHA256_DIGEST_SIZE 32
struct sha256_ctx { u32 h[8]; u8 block[64]; u64 length; };
static inline u32 fake_ror(u32 x, int n) { return x >> n | x << (32 - n); }
static inline void fake_sha256_block(struct sha256_ctx *ctx)
{
	/* The first 32 bits of the fractional parts of the cube roots of the first 64 primes. */
	static const u32 k[64] = {
		0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
		0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
		0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
		0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
		0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
		0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
		0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
		0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
	};
	u32 w[64], v[8];
	int t;

	for (t = 0; t < 64; t++) {
		if (t < 16) {
			w[t] = __builtin_bswap32(get_unaligned_le32(ctx->block + 4 * t));
			continue;
		}
		w[t] = w[t - 16] + w[t - 7] +
		       (fake_ror(w[t - 15], 7) ^ fake_ror(w[t - 15], 18) ^ w[t - 15] >> 3) +
		       (fake_ror(w[t - 2], 17) ^ fake_ror(w[t - 2], 19) ^ w[t - 2] >> 10);
	}
	memcpy(v, ctx->h, sizeof(v));
	for (t = 0; t < 64; t++) {
		u32 a = v[0], e = v[4];
		u32 t1 = v[7] + (fake_ror(e, 6) ^ fake_ror(e, 11) ^ fake_ror(e, 25)) +
			 ((e & v[5]) ^ (~e & v[6])) + k[t] + w[t];
		u32 t2 = (fake_ror(a, 2) ^ fake_ror(a, 13) ^ fake_ror(a, 22)) +
			 ((a & v[1]) ^ (a & v[2]) ^ (v[1] & v[2]));

		memmove(v + 1, v, 7 * sizeof(*v));
		v[4] += t1;
		v[0] = t1 + t2;
	}
	for (t = 0; t < 8; t++)
		ctx->h[t] += v[t];
}
static inline void sha256_init(struct sha256_ctx *ctx)
{
	*ctx = (struct sha256_ctx){ .h = { 0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
					   0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19 } };
}
static inline void sha256_update(struct sha256_ctx *ctx, const u8 *data, size_t len)
{
	while (len--) {
		ctx->block[ctx->length++ % 64] = *data++;
		if (!(ctx->length % 64))
			fake_sha256_block(ctx);
	}
}
static inline void sha256_final(struct sha256_ctx *ctx, u8 *out)
{
	static const u8 one = 0x80, zero;
	u64 bits = ctx->length * 8;
	u8 length[8];
	int i;

	for (i = 0; i < 8; i++)
		length[i] = bits >> (56 - 8 * i);
	sha256_update(ctx, &one, 1);
	while (ctx->length % 64 != 56)
		sha256_update(ctx, &zero, 1);
	sha256_update(ctx, length, 8);
	for (i = 0; i < 32; i++)
		out[i] = ctx->h[i / 4] >> (24 - 8 * (i % 4));
}

/* sysfs / devices */
#define PAGE_SIZE 4096
struct attribute { const char *name; umode_t mode; };
struct device;
struct device_attribute {
	struct attribute attr;
	ssize_t (*show)(struct device *dev, struct device_attribute *attr, char *buf);
	ssize_t (*store)(struct device *dev, struct device_attribute *attr, const char *buf, size_t count);
};
struct attribute_group { const char *name; struct attribute **attrs; };
struct dev_pm_ops { int (*prepare)(struct device *dev); void (*complete)(struct device *dev); };
#define pm_sleep_ptr(p) (p)
struct device_driver { const char *name; const struct attribute_group **dev_groups; const struct dev_pm_ops *pm; };
struct device { bool suspended; };
#define DEVICE_ATTR_RO(_name) struct device_attribute dev_attr_##_name = { \
	.attr = { .name = __stringify(_name), .mode = 0444 }, .show = _name##_show }
#define ATTRIBUTE_GROUPS(_name) \
	static const struct attribute_group _name##_group = { .attrs = _name##_attrs }; \
	static const struct attribute_group *_name##_groups[] = { &_name##_group, NULL }
static inline int sysfs_emit_at(char *buf, int at, const char *fmt, ...)
{
	va_list ap;
	int n;

	assert(at >= 0 && at < PAGE_SIZE);
	va_start(ap, fmt);
	n = vsnprintf(buf + at, PAGE_SIZE - at, fmt, ap);
	va_end(ap);
	return n;
}
#define dev_info(dev, ...) ((void)(dev))
static inline bool pm_runtime_suspended(struct device *dev) { return dev->suspended; }

struct platform_device { struct device dev; };
struct platform_driver { struct device_driver driver; };
struct platform_device *platform_create_bundle(struct platform_driver *driver,
					       int (*probe)(struct platform_device *),
					       void *res, unsigned int nres, const void *data, size_t size);
void platform_device_unregister(struct platform_device *pdev);
void platform_driver_unregister(struct platform_driver *driver);

/* module */
#define module_init(f)
#define module_exit(f)
#define MODULE_DESCRIPTION(d)
#define MODULE_LICENSE(l)
#define MODULE_VERSION(v)

/* DMI */
enum { DMI_SYS_VENDOR, DMI_PRODUCT_NAME };
extern const char *fake_dmi[2];
static inline const char *dmi_get_system_info(int field) { return fake_dmi[field]; }

/* PCI */
#define PCI_BASE_CLASS_DISPLAY 0x03
#define PCI_VENDOR_ID_ATI 0x1002
#define PCI_VENDOR_ID_NVIDIA 0x10de
struct pci_dev { struct device dev; unsigned short vendor; unsigned int base_class; };
struct pci_dev *pci_get_base_class(unsigned int base_class, struct pci_dev *from);
void pci_dev_put(struct pci_dev *pdev);
struct pci_dev *vga_default_device(void);

/* ACPI */
typedef u32 acpi_status;
#define AE_OK 0
#define AE_ERROR 1
#define AE_NOT_FOUND 5
#define ACPI_SUCCESS(s) ((s) == AE_OK)
#define ACPI_FAILURE(s) ((s) != AE_OK)
#define ACPI_METHOD_NUM_ARGS 7
#define ACPI_ADR_SPACE_SYSTEM_MEMORY 0
#define ACPI_ALLOCATE_BUFFER ((size_t)-1)
struct acpi_buffer { size_t length; void *pointer; };
#define ACPI_TYPE_INTEGER 1
#define ACPI_TYPE_STRING 2
#define ACPI_TYPE_BUFFER 3
#define ACPI_TYPE_METHOD 8
union acpi_object {
	u32 type;
	struct { u32 type; u64 value; } integer;
	struct { u32 type; u32 length; u8 *pointer; } buffer;
};
struct acpi_table_header {
	char signature[4];
	u32 length;
	u8 rest[28];
} __packed;
acpi_status acpi_get_table(char *signature, u32 instance, struct acpi_table_header **out);
void acpi_put_table(struct acpi_table_header *table);
acpi_status wmi_evaluate_method(const char *guid, u8 instance, u32 method_id,
				const struct acpi_buffer *in, struct acpi_buffer *out);
int wmi_instance_count(const char *guid);
char *wmi_get_acpi_device_uid(const char *guid);

/* hwmon */
enum hwmon_sensor_types { hwmon_chip, hwmon_temp, hwmon_in, hwmon_curr, hwmon_power,
			  hwmon_energy, hwmon_energy64, hwmon_humidity, hwmon_fan };
enum { hwmon_fan_input = 1, hwmon_fan_label };
enum { hwmon_temp_input = 1, hwmon_temp_label = 4 };
#define HWMON_F_INPUT BIT(hwmon_fan_input)
#define HWMON_F_LABEL BIT(hwmon_fan_label)
#define HWMON_T_INPUT BIT(hwmon_temp_input)
#define HWMON_T_LABEL BIT(hwmon_temp_label)
struct hwmon_channel_info { enum hwmon_sensor_types type; const u32 *config; };
#define HWMON_CHANNEL_INFO(stype, ...) \
	(&(const struct hwmon_channel_info) { .type = hwmon_##stype, .config = (const u32 []) { __VA_ARGS__, 0 } })
struct hwmon_ops {
	umode_t (*is_visible)(const void *drvdata, enum hwmon_sensor_types type, u32 attr, int channel);
	int (*read)(struct device *, enum hwmon_sensor_types, u32, int, long *);
	int (*read_string)(struct device *, enum hwmon_sensor_types, u32, int, const char **);
};
struct hwmon_chip_info { const struct hwmon_ops *ops; const struct hwmon_channel_info * const *info; };
struct device *devm_hwmon_device_register_with_info(struct device *dev, const char *name, void *drvdata,
						    const struct hwmon_chip_info *info,
						    const struct attribute_group **groups);

#endif
