// SPDX-License-Identifier: GPL-2.0-only
/*
 * Userspace test of legion_control_sensors.c and lcs_index.c: the real source of the module
 * against fake kernel APIs and made-up firmware (aml/, our own bytes only). run.sh builds it
 * with the manifests of that firmware (known_test.h) in place of the real ones, which are
 * here as real_manifests.
 *
 * Usage: test <checks made by run.sh> <how many of them failed> <mutated tables to try>
 */
#include <time.h>

#include "fake_acpi.h"

int fake_warns;
u64 fake_steps;
unsigned long jiffies = 100000;
int fake_allocated, fake_alloc_fails;
const char *fake_dmi[2];

#include MODULE_SOURCE

#define NREAL	ARRAY_SIZE(real_manifests)
#define NTEST	ARRAY_SIZE(lcs_manifests)

static int checks, failures;

#define check(cond, ...) do {							\
	checks++;								\
	if (!(cond)) {								\
		failures++;							\
		if (failures <= 40) {						\
			printf("FAIL %s:%d: ", __func__, __LINE__);		\
			printf(__VA_ARGS__);					\
			printf("\n");						\
		}								\
	}									\
} while (0)

/* ---- the fake tables ---- */

struct image { u8 *bytes; u32 length; };
static struct image images[100];
static int nimages;
static int tables_asked, tables_mapped;
static const char *broken_table;	/* a signature that cannot be mapped */

static void drop_images(void)
{
	while (nimages)
		free(images[--nimages].bytes);
}

static void add_image(const u8 *bytes, u32 length)
{
	struct image *image = &images[nimages++];

	assert(nimages <= (int)ARRAY_SIZE(images));
	image->bytes = malloc(length ? length : 1);
	image->length = length;
	memcpy(image->bytes, bytes, length);
}

/* The tables of a case: one after the other, each as long as its header says. */
static void load_case(const char *name)
{
	static u8 file[1 << 16];
	char path[200];
	size_t size, at = 0;
	FILE *f;

	snprintf(path, sizeof(path), "aml/%s.aml", name);
	f = fopen(path, "rb");
	if (!f) {
		perror(path);
		exit(2);
	}
	size = fread(file, 1, sizeof(file), f);
	fclose(f);
	assert(size < sizeof(file));
	drop_images();
	while (at < size) {
		u32 length = get_unaligned_le32(file + at + 4);

		assert(length >= 36 && length <= size - at);
		add_image(file + at, length);
		at += length;
	}
}

/* Every table is a copy as long as it says, so that ASan sees a read past its end or after put. */
acpi_status acpi_get_table(char *signature, u32 instance, struct acpi_table_header **out)
{
	int i;

	tables_asked++;
	assert(instance > 0);
	if (broken_table && !strcmp(signature, broken_table))
		return AE_ERROR;
	for (i = 0; i < nimages; i++) {
		if (memcmp(images[i].bytes, signature, 4) || --instance)
			continue;
		*out = malloc(images[i].length);
		memcpy(*out, images[i].bytes, images[i].length);
		tables_mapped++;
		return AE_OK;
	}
	return AE_NOT_FOUND;
}

void acpi_put_table(struct acpi_table_header *table)
{
	tables_mapped--;
	free(table);
}

/* Nothing is left behind. */
static void check_clean(const char *what)
{
	check(!tables_mapped, "%s: %d tables still mapped", what, tables_mapped);
	check(!fake_allocated, "%s: %d allocations not freed", what, fake_allocated);
	check(!fake_warns, "%s: %d warnings", what, fake_warns);
	tables_mapped = fake_allocated = fake_warns = 0;
}

/* ---- the differential test: expected.txt is what the service finds ---- */

struct listed { u8 path[LCS_MAX_PATH * 4]; u8 depth; struct lcs_def def; };

static int by_place(const void *a, const void *b)
{
	const struct listed *x = a, *y = b;
	int order;

	if (x->def.table != y->def.table)
		return x->def.table < y->def.table ? -1 : 1;
	if (x->def.start != y->def.start)
		return x->def.start < y->def.start ? -1 : 1;
	order = memcmp(x->path, y->path, 4 * (x->depth < y->depth ? x->depth : y->depth));
	return order ? order : x->depth - y->depth;
}

static void hex(const u8 *bytes, char *text)
{
	int i;

	for (i = 0; i < 16; i++)
		sprintf(text + 2 * i, "%02x", bytes[i]);
}

/* The "index" line of expected.txt. */
static void describe_index(const struct lcs_index *index, char *line, size_t size)
{
	struct listed *list;
	struct sha256_ctx ctx;
	u8 digest[32];
	char text[33];
	u32 i, n = 0;

	if (index->fault) {
		snprintf(line, size, "index %s", index->fault == -E2BIG ? "limit" : "incomplete");
		return;
	}
	list = calloc(index->nnodes, sizeof(*list));
	for (i = 0; i < index->nnodes; i++) {
		const struct lcs_node *node = &index->nodes[i];
		struct listed *l = &list[n];
		u32 at = i;
		int d;

		if (!node->def.kind)
			continue;
		l->def = node->def;
		l->depth = node->depth;
		for (d = node->depth; d; d--) {
			put_unaligned_le32(index->nodes[at].seg, l->path + 4 * (d - 1));
			at = index->nodes[at].parent;
		}
		check(!at, "a path that does not end at the root");
		n++;
	}
	qsort(list, n, sizeof(*list), by_place);
	lcs_record(&ctx, 'O');
	for (i = 0; i < n; i++) {
		const struct lcs_def *d = &list[i].def;
		u8 rest[13] = { d->kind, d->table, 0 };

		put_unaligned_le32(d->start, rest + 3);
		put_unaligned_le32(d->end, rest + 7);
		rest[11] = d->argc;
		rest[12] = d->conditional;
		sha256_update(&ctx, &list[i].depth, 1);
		sha256_update(&ctx, list[i].path, 4 * list[i].depth);
		sha256_update(&ctx, rest, sizeof(rest));
	}
	sha256_final(&ctx, digest);
	hex(digest, text);
	snprintf(line, size, "index whole %u %u %s", index->nnodes, n, text);
	free(list);
}

/* A manifest's line of expected.txt. */
static void describe_manifest(const struct lcs_index *index, const struct lcs_manifest *m, char *line,
			      size_t size)
{
	u32 channels, i;
	int len;

	len = snprintf(line, size, "%s %s", m->id, lcs_code_names[lcs_check(index, m, &channels)]);
	for (i = 0; i < 32; i++) {
		if (channels & BIT(i))
			len += snprintf(line + len, size - len, " %s%u",
					m->ch[i].type == LCS_FAN ? "fan" : "temp", m->ch[i].index);
	}
}

static void test_expected(void)
{
	char want[300], got[300], name[300] = "";
	struct lcs_index *index = NULL;
	int cases = 0, lines = 0;
	unsigned int at = 0, i;
	FILE *f = fopen("expected.txt", "r");

	assert(f);
	while (fgets(want, sizeof(want), f)) {
		want[strcspn(want, "\n")] = '\0';
		if (!*want || *want == '#')
			continue;
		if (!strncmp(want, "case ", 5)) {
			if (index) {
				check(at == NTEST, "%s: %u manifests", name, at);
				lcs_index_close(index);
				check_clean(name);
			}
			snprintf(name, sizeof(name), "%s", want + 5);
			load_case(name);
			index = lcs_index_open();
			assert(!IS_ERR(index));
			cases++;
			at = 0;
			/* No made-up firmware is one of the real ones. */
			for (i = 0; i < NREAL; i++) {
				u32 channels;

				check(lcs_check(index, &real_manifests[i], &channels) != LCS_OK && !channels,
				      "%s: OK for %s", name, real_manifests[i].id);
			}
			continue;
		}
		assert(index);
		if (!strncmp(want, "index ", 6)) {
			describe_index(index, got, sizeof(got));
		} else {
			assert(at < NTEST);
			describe_manifest(index, &lcs_manifests[at++], got, sizeof(got));
		}
		check(!strcmp(want, got), "%s: want \"%s\", got \"%s\"", name, want, got);
		lines++;
	}
	check(at == NTEST, "%s: %u manifests", name, at);
	lcs_index_close(index);
	fclose(f);
	check_clean("the last case");
	printf("%d cases, %d lines as the service has them\n", cases, lines);
	check(cases >= 135, "only %d cases", cases);
}

static void test_sha256(void)
{
	/* FIPS 180-4 examples: "abc", and the two-block message. */
	static const struct { const char *text, *digest; } known[] = {
		{ "abc", "ba7816bf8f01cfea414140de5dae2223" },
		{ "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
		  "248d6a61d20638b8e5c026930c3e6039" },
		{ "", "e3b0c44298fc1c149afbf4c8996fb924" },
	};
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(known); i++) {
		struct sha256_ctx ctx;
		u8 digest[32];
		char text[33];

		sha256_init(&ctx);
		sha256_update(&ctx, (const u8 *)known[i].text, strlen(known[i].text));
		sha256_final(&ctx, digest);
		hex(digest, text);
		check(!strcmp(text, known[i].digest), "SHA-256 of \"%s\"", known[i].text);
	}
}

/* ---- tables made here: too large for files ---- */

static u8 *aml;
static u32 aml_len;

static void put(const void *bytes, u32 n) { memcpy(aml + aml_len, bytes, n); aml_len += n; }
static void put_byte(u8 b) { put(&b, 1); }

/* Opens a package with a length of four bytes; close_package() writes it. */
static u32 open_package(void) { aml_len += 4; return aml_len - 4; }
static void close_package(u32 at)
{
	u32 length = aml_len - at;

	aml[at] = 0xc0 | (length & 0x0f);
	aml[at + 1] = length >> 4;
	aml[at + 2] = length >> 12;
	aml[at + 3] = length >> 20;
}

static void start_dsdt(void)
{
	free(aml);
	aml = calloc(1, 16 << 20);
	memcpy(aml, "DSDT", 4);
	aml[8] = 2;
	aml_len = 36;
}

static struct lcs_index *open_dsdt(void)
{
	put_unaligned_le32(aml_len, aml + 4);
	drop_images();
	add_image(aml, aml_len);
	return lcs_index_open();
}

static void put_seg(u32 i)
{
	put_byte('A' + i / 17576 % 26);
	put_byte('A' + i / 676 % 26);
	put_byte('A' + i / 26 % 26);
	put_byte('A' + i % 26);
}

/* A DSDT whose tree has @nodes nodes: the root, a region, and the units of a field. */
static struct lcs_index *with_nodes(u32 nodes)
{
	u32 i, at;

	start_dsdt();
	put("\x5b\x80REGN\x01\x00\x01", 9);
	put("\x5b\x81", 2);
	at = open_package();
	put("REGN\x00", 5);
	for (i = 0; i < nodes - 2; i++) {
		put_seg(i);
		put_byte(1);
	}
	close_package(at);
	return open_dsdt();
}

static double seconds_since(clock_t start) { return (double)(clock() - start) / CLOCKS_PER_SEC; }

static void test_limits(void)
{
	struct lcs_index *index = with_nodes(LCS_MAX_NODES);
	u32 channels, i, at, inner;
	clock_t start;

	check(!index->fault && index->nnodes == LCS_MAX_NODES, "100 000 nodes: %d", index->fault);
	lcs_index_close(index);
	index = with_nodes(LCS_MAX_NODES + 1);
	check(index->fault == -E2BIG, "one node more: %d", index->fault);
	check(lcs_check(index, &lcs_manifests[0], &channels) == LCS_LIMIT, "not LIMIT");
	lcs_index_close(index);
	check_clean("the node limit");

	/*
	 * 90 000 definitions of one path, and 400 000 uses of it: the time grows with the bytes.
	 * Going through the definitions at each use would be 36 billion steps.
	 */
	start_dsdt();
	for (i = 0; i < 90000; i++)
		put("\x08" "AAAA\x00", 6);
	for (i = 0; i < 400000; i++)
		put("AAAA", 4);
	start = clock();
	index = open_dsdt();
	check(!index->fault && index->nnodes == 90001, "many definitions: %d", index->fault);
	check(seconds_since(start) < 30, "many definitions took %.1f s", seconds_since(start));
	lcs_index_close(index);

	/* Names 64 scopes down that are at the root. */
	start_dsdt();
	put("\x5b\x02\\AAAA\x10", 8);
	at = open_package();
	put("\\\x2f\x40", 3);
	for (i = 0; i < 64; i++)
		put("SEGM", 4);
	for (i = 0; i < 400000; i++)
		put("AAAA", 4);
	close_package(at);
	start = clock();
	index = open_dsdt();
	check(!index->fault && index->nnodes == 66, "names far down: %d", index->fault);
	check(seconds_since(start) < 30, "names far down took %.1f s", seconds_since(start));
	lcs_index_close(index);

	/* 20 000 devices whose _WDG says it is 65 520 bytes long and has none. */
	start_dsdt();
	for (i = 0; i < 20000; i++) {
		put("\x5b\x82", 2);
		at = open_package();
		put_seg(i);
		put("\x08_WDG\x11", 6);
		inner = open_package();
		put("\x0b\xf0\xff", 3);
		close_package(inner);
		close_package(at);
	}
	start = clock();
	index = open_dsdt();
	check(!index->fault, "long _WDGs: %d", index->fault);
	check(lcs_check(index, &lcs_manifests[0], &channels) == LCS_NO_GUID, "long _WDGs: not NO_GUID");
	check(seconds_since(start) < 30, "long _WDGs took %.1f s", seconds_since(start));
	lcs_index_close(index);

	free(aml);
	aml = NULL;
	check_clean("the large tables");
}

static const struct lcs_node *node_at(const struct lcs_index *index, const char *path)
{
	u32 at = lcs_at_path(index, path);

	return at == LCS_NONE || !index->nodes[at].def.kind ? NULL : &index->nodes[at];
}

/* Small tables for what the files do not have: the service reads them the same way. */
static void test_walks(void)
{
#define AML(text)	(const u8 *)(text), sizeof(text) - 1
	static const struct { const char *what; const u8 *aml; u32 length; int fault; } walks[] = {
		{ "nothing", AML(""), 0 },
		{ "a package that ends before its own length", AML("\x11\x00"), -EINVAL },
		{ "a package of its length alone", AML("\x10\x01"), -EINVAL },
		/*
		 * The first walk reads a unit AAAA where the second, which knows that FOOM takes an
		 * argument, reads a string: each definition of the second is in the tree, but not all
		 * of the first are found again.
		 */
		{ "a unit that is an argument",
		  AML("\x5b\x87\x1b" "REGNBANKFOOM\x0d" "AAAA\x00\x01\x00\x08" "BBBB\x08"
		      "\x14\x06" "FOOM\x01"), -EINVAL },
		{ "the same with a method of no argument",
		  AML("\x5b\x87\x1b" "REGNBANKFOOM\x0d" "AAAA\x00\x01\x00\x08" "BBBB\x08"
		      "\x14\x06" "FOOM\x00"), 0 },
		{ "256 parents", NULL, 0, -EINVAL },
	};
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(walks); i++) {
		struct lcs_index *index;

		start_dsdt();
		if (walks[i].aml) {
			put(walks[i].aml, walks[i].length);
		} else {
			put("\x5b\x02", 2);
			memset(aml + aml_len, '^', 256);
			aml_len += 256;
			put("AAAA", 4);
		}
		index = open_dsdt();
		check(index->fault == walks[i].fault, "%s: %d", walks[i].what, index->fault);
		lcs_index_close(index);
	}
	check_clean("small tables");
}

/*
 * Device AAAA has a PARE under a condition, and a Scope of it, which may open \PARE instead:
 * nothing below that one is sure, however far. A name with a prefix is not searched for.
 */
static void test_doubtful(void)
{
	static const struct { const char *what, *scope; u32 length; bool sure; } opened[] = {
		{ "a Scope that is searched for", "\x10\x05" "PARE", 6, false },
		{ "a Scope that is not", "\x10\x0b^\x2e" "AAAAPARE", 12, true },
	};
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(opened); i++) {
		struct lcs_index *index;
		u32 at;

		start_dsdt();
		put("\x5b\x82\x12" "PARE" "\x5b\x82\x0b" "DEEP" "\x08" "XXXX\x01", 20);
		put("\x5b\x82", 2);
		at = open_package();
		put("AAAA" "\xa0\x09\x00" "\x5b\x82\x05" "PARE", 14);
		put(opened[i].scope, opened[i].length);
		close_package(at);
		index = open_dsdt();
		check(!index->fault, "%s: %d", opened[i].what, index->fault);
		check(lcs_is_sure(index, lcs_at_path(index, "\\PARE")), "%s: PARE", opened[i].what);
		check(lcs_is_sure(index, lcs_at_path(index, "\\PARE.DEEP.XXXX")) == opened[i].sure,
		      "%s: PARE.DEEP.XXXX", opened[i].what);
		lcs_index_close(index);
	}
	check_clean("doubtful objects");
}

/* The reviewed _WDG method on a device that is not the manifest's: its buffers are not those. */
static void test_wdg_elsewhere(void)
{
	const struct lcs_manifest *m = NULL;
	const struct lcs_node *node;
	struct lcs_index *index;
	u32 channels, at, length;
	unsigned int i;
	u8 *bytes;

	for (i = 0; i < NTEST; i++) {
		if (!strcmp(lcs_manifests[i].id, "g2-method"))
			m = &lcs_manifests[i];
	}
	load_case("method");
	index = lcs_index_open();
	check(lcs_check(index, m, &channels) == LCS_OK, "the method where it was");
	node = node_at(index, "\\_SB_.WMID._WDG");
	assert(node && !node->def.table);
	start_dsdt();
	memcpy(aml, "SSDT", 4);
	put("\x5b\x82", 2);
	at = open_package();
	put("OTHR", 4);
	bytes = images[0].bytes + node->def.start;
	length = node->def.end - node->def.start;
	put(bytes, length);
	close_package(at);
	put_unaligned_le32(aml_len, aml + 4);
	add_image(aml, aml_len);
	/* Noop */
	memset(bytes, 0xa3, length);
	lcs_index_close(index);

	index = lcs_index_open();
	check(!index->fault && node_at(index, "\\OTHR._WDG"), "the method was not moved");
	check(lcs_check(index, m, &channels) == LCS_WDG_DYNAMIC, "the method on another device");
	lcs_index_close(index);
	check_clean("the method on another device");
}

/* What acpi_get_table() may do besides giving a table. */
static void test_tables(void)
{
	static const char * const broken[] = { "DSDT", "SSDT", "PSDT", "OSDT" };
	struct lcs_index *index;
	u32 channels;
	unsigned int i;

	load_case("unchanged");
	for (i = 0; i < ARRAY_SIZE(broken); i++) {
		broken_table = broken[i];
		index = lcs_index_open();
		check(lcs_check(index, &lcs_manifests[0], &channels) == LCS_INCOMPLETE,
		      "a %s that cannot be mapped", broken[i]);
		lcs_index_close(index);
		check_clean(broken[i]);
	}
	broken_table = NULL;

	/* A length shorter than the header. */
	put_unaligned_le32(35, images[1].bytes + 4);
	index = lcs_index_open();
	check(index->fault == -EINVAL, "a table of 35 bytes");
	lcs_index_close(index);
	check_clean("a table of 35 bytes");
}

/* ---- mutated tables ---- */

static u64 seed;
static u32 any(u32 below)
{
	seed ^= seed << 13;
	seed ^= seed >> 7;
	seed ^= seed << 17;
	return (seed >> 16) % below;
}

/* The bytes of the methods and Names that each manifest names, from the tables it was made of. */
struct hashed { const struct lcs_manifest *m; const char *path; u8 *bytes; u32 length; };
static struct hashed hashed[200];
static int nhashed;

static void remember(const struct lcs_index *index, const struct lcs_manifest *m, const char *path)
{
	const struct lcs_node *node = node_at(index, path);
	struct hashed *h = &hashed[nhashed++];

	assert(node && nhashed <= (int)ARRAY_SIZE(hashed));
	h->m = m;
	h->path = path;
	h->length = node->def.end - node->def.start;
	h->bytes = malloc(h->length);
	memcpy(h->bytes, index->tables[node->def.table].bytes + node->def.start, h->length);
}

static const char *home_of(const struct lcs_manifest *m)
{
	return m->wdg_kind == LCS_WDG_METHOD ? "method" :
	       !strcmp(m->id, "g2-edges") ? "edges" : "unchanged";
}

static void remember_hashed(void)
{
	unsigned int i, r;

	for (i = 0; i < NTEST; i++) {
		const struct lcs_manifest *m = &lcs_manifests[i];
		struct lcs_index *index;

		load_case(home_of(m));
		index = lcs_index_open();
		remember(index, m, m->handler);
		if (m->wdg_kind == LCS_WDG_METHOD)
			remember(index, m, "\\_SB_.WMID._WDG");
		for (r = 0; r < m->nrefs; r++) {
			if (m->refs[r].kind == LCS_REF_METHOD || m->refs[r].kind == LCS_REF_NAME)
				remember(index, m, m->refs[r].path);
		}
		lcs_index_close(index);
	}
	check_clean("the hashed bytes");
}

static int survived, accepted;

/* Reads the tables as they are now. Whatever they hold, the answer must be a sound one. */
static void survive(const char *what, u32 number)
{
	struct lcs_index *index;
	u64 bytes = 0, before = fake_steps;
	u32 channels;
	unsigned int i;
	int h;

	for (i = 0; (int)i < nimages; i++)
		bytes += images[i].length;
	index = lcs_index_open();
	assert(!IS_ERR(index));
	check(!index->fault || index->fault == -EINVAL || index->fault == -E2BIG, "%s %u: fault %d",
	      what, number, index->fault);
	check(index->nnodes <= index->capacity, "%s %u: too many nodes", what, number);
	for (i = 0; i < NTEST; i++) {
		const struct lcs_manifest *m = &lcs_manifests[i];
		enum lcs_code code = lcs_check(index, m, &channels);

		check(code < LCS_NUM_CODES && code != LCS_NOT_LIVE, "%s %u: code %d", what, number, code);
		check((code == LCS_OK) == !!channels && channels < BIT(m->nch), "%s %u: channels %x",
		      what, number, channels);
		if (code != LCS_OK)
			continue;
		accepted++;
		/* Every byte the manifest has a digest of is the reviewed one. */
		for (h = 0; h < nhashed; h++) {
			const struct lcs_node *node;

			if (hashed[h].m != m)
				continue;
			node = node_at(index, hashed[h].path);
			check(node && node->def.end - node->def.start == hashed[h].length &&
			      !memcmp(index->tables[node->def.table].bytes + node->def.start,
				      hashed[h].bytes, hashed[h].length),
			      "%s %u: %s is OK with other bytes in %s", what, number, m->id, hashed[h].path);
		}
	}
	for (i = 0; i < NREAL; i++)
		check(lcs_check(index, &real_manifests[i], &channels) != LCS_OK, "%s %u: OK for %s",
		      what, number, real_manifests[i].id);
	lcs_index_close(index);
	check(fake_steps - before < 16 * bytes + 10000, "%s %u: %llu steps for %llu bytes", what,
	      number, (unsigned long long)(fake_steps - before), (unsigned long long)bytes);
	if (tables_mapped || fake_allocated || fake_warns)
		check_clean(what);
	survived++;
}

static void fix_length(struct image *image) { put_unaligned_le32(image->length, image->bytes + 4); }

/* Every truncation, and every byte changed to @changes other values. */
static void survive_each(const char *name, int changes)
{
	static const u8 flips[] = { 0x01, 0x80, 0xff };
	u32 at, length;
	int t, c;

	load_case(name);
	for (t = 0; t < nimages; t++) {
		struct image *image = &images[t];
		u8 *whole = image->bytes;

		length = image->length;
		for (at = 36; at < length; at++) {
			image->bytes = malloc(at);
			image->length = at;
			memcpy(image->bytes, whole, at);
			fix_length(image);
			survive(name, at);
			free(image->bytes);
		}
		image->bytes = whole;
		image->length = length;
		for (at = 36; at < length; at++) {
			u8 old = whole[at];

			for (c = 0; c < changes; c++) {
				whole[at] = changes == 255 ? old + c + 1 : old ^ flips[c];
				survive(name, at);
			}
			whole[at] = old;
		}
	}
}

static void mutate(void)
{
	struct image *image = &images[any(nimages)];
	u32 room = image->length - 36, at, from, n;
	u8 *bytes;

	if (room < 8)
		return;
	at = 36 + any(room);
	switch (any(6)) {
	case 0:
		image->bytes[at] = any(256);
		break;
	case 1:
		image->bytes[at] ^= 1 << any(8);
		break;
	case 2:		/* an opcode or a prefix of a length or a name */
		image->bytes[at] = "\x00\x06\x08\x0a\x0d\x10\x11\x14\x15\x2e\x2f\x3f\x40\x5b\x5c\x5e\x80\x81"
				   "\x82\x86\x87\x88\xa0\xa1\xc0\xff"[any(26)];
		break;
	case 3:		/* bytes copied over others */
		from = 36 + any(room);
		n = any(12);
		for (; n && at < image->length && from < image->length; n--)
			image->bytes[at++] = image->bytes[from++];
		break;
	case 4:		/* cut off */
		image->length = at;
		fix_length(image);
		break;
	case 5:		/* bytes put in */
		n = 1 + any(6);
		bytes = malloc(image->length + n);
		memcpy(bytes, image->bytes, at);
		from = 36 + any(room - 6);
		memcpy(bytes + at, image->bytes + from, n);
		memcpy(bytes + at + n, image->bytes + at, image->length - at);
		free(image->bytes);
		image->bytes = bytes;
		image->length += n;
		fix_length(image);
		break;
	}
}

static void test_mutated(u32 runs)
{
	/* Between them they hold every construct that is read. */
	static const char * const bases[] = {
		"unchanged", "statements", "declarations", "regions", "conditional-objects",
		"every-expression", "every-place", "edges", "method", "external-twice",
		"call-of-a-later-table", "fan-test-unusable", "expression-16-everywhere",
		"containers-32-of-every-kind", "path-of-64", "method-and-a-static-duplicate",
	};
	u32 i, n;

	seed = 0x4c43536d75746174ULL;
	remember_hashed();
	for (i = 0; i < runs; i++) {
		load_case(bases[i % ARRAY_SIZE(bases)]);
		for (n = 1 + any(4); n; n--)
			mutate();
		survive("mutation", i);
	}
	printf("%d mutated tables, %d answers OK\n", survived, accepted);

	survived = accepted = 0;
	survive_each("unchanged", runs >= 10000 ? 255 : 3);
	survive_each("method", 3);
	survive_each("edges", 3);
	survive_each("regions", 3);
	survive_each("fan-test-unusable", 3);
	printf("%d truncated or with one byte changed, %d answers OK\n", survived, accepted);
	while (nhashed)
		free(hashed[--nhashed].bytes);
}

/* ---- the real manifests, and the calls ---- */

static void test_real_manifests(void)
{
	bool used[LCS_NUM_CALLS] = { };
	u8 segs[LCS_TEXT_SEGS * 4];
	struct lcs_path name;
	unsigned int i, j;

	check(NREAL == 9, "%zu manifests", NREAL);
	for (i = 0; i < NREAL; i++) {
		const struct lcs_manifest *m = &real_manifests[i];
		char handler[64];

		check(m->nrefs && m->nch && m->nch <= 32, "%s: empty", m->id);
		snprintf(handler, sizeof(handler), "%s.WM%s", m->wdg_device, m->objid);
		check(!strcmp(handler, m->handler), "%s: the handler is %s", m->id, m->handler);
		check(lcs_parse_name(m->handler, &name, segs) && name.root, "%s: handler", m->id);
		check((m->wdg_kind == LCS_WDG_METHOD) == !!m->nbuffers, "%s: buffers", m->id);
		for (j = 0; j < m->nrefs; j++) {
			const struct lcs_ref *ref = &m->refs[j];

			check(lcs_parse_name(ref->scope, &name, segs) && name.root &&
			      lcs_parse_name(ref->path, &name, segs) && name.root &&
			      lcs_parse_name(ref->name, &name, segs), "%s: ref %s", m->id, ref->name);
		}
		for (j = 0; j < m->nch; j++) {
			const struct lcs_channel *ch = &m->ch[j];

			check(ch->index >= 1 && ch->index <= LCS_CHANNELS, "%s: index", m->id);
			check(ch->mul == 1 && ch->div == 1, "%s: scale", m->id);
			check(ch->call > LCS_CALL_NONE && ch->call < LCS_NUM_CALLS, "%s: call", m->id);
			check(lcs_calls[ch->call].iface == m->iface, "%s: a call of another handler", m->id);
			used[ch->call] = true;
		}
	}
	/* The list never allows more than was reviewed. */
	for (i = 1; i < LCS_NUM_CALLS; i++)
		check(used[i], "call %u is used by no manifest", i);
	check(!lcs_calls[LCS_CALL_NONE].method, "call 0 is one");
}

/* ---- the fake firmware behind the WMI bus ---- */

/* The getters there are, written out again: the module's own list is what is tested. */
enum { F70, F71, F83, F84, G8, G9, G18, O1, O2, NGETTERS };
static const struct { const char *guid; u32 method, length; u8 input[8]; } getters[NGETTERS] = {
	[F70] = { "92549549-4BDE-4F06-AC04-CE8BF898DBAA", 7, 1, { 0 } },
	[F71] = { "92549549-4BDE-4F06-AC04-CE8BF898DBAA", 7, 1, { 1 } },
	[F83] = { "92549549-4BDE-4F06-AC04-CE8BF898DBAA", 8, 1, { 3 } },
	[F84] = { "92549549-4BDE-4F06-AC04-CE8BF898DBAA", 8, 1, { 4 } },
	[G8] = { "887B54E3-DDDC-4B2C-8B88-68A26A8835D0", 8, 4, { 0, 0, 0, 0 } },
	[G9] = { "887B54E3-DDDC-4B2C-8B88-68A26A8835D0", 9, 4, { 0, 0, 0, 0 } },
	[G18] = { "887B54E3-DDDC-4B2C-8B88-68A26A8835D0", 18, 4, { 0, 0, 0, 0 } },
	[O1] = { "DC2A8805-3A8C-41BA-A6F7-092E0089CD3B", 17, 8, { 1, 0, 3, 4, 0, 0, 0, 0 } },
	[O2] = { "DC2A8805-3A8C-41BA-A6F7-092E0089CD3B", 17, 8, { 2, 0, 3, 4, 0, 0, 0, 0 } },
};

enum shape { INTEGER, BUFFER4, BUFFER8, BUFFER3, STRING, NOTHING, FAILS };

static struct {
	const char *guid;	/* the only live WMI device */
	int instances;
	char *uid;
	unsigned int allowed;	/* getters of the firmware's manifest */
	u64 value[NGETTERS];
	unsigned long takes;	/* ms per call */
	enum shape shape;
} fw;

static int calls[NGETTERS], ncalls, forbidden, live_asked;
static unsigned long last_end;
static bool gap_broken;

acpi_status wmi_evaluate_method(const char *guid, u8 instance, u32 method_id, const struct acpi_buffer *in,
				struct acpi_buffer *out)
{
	union acpi_object *obj;
	u8 *data;
	u64 value;
	int i;

	for (i = 0; i < NGETTERS; i++) {
		if (!strcmp(guid, getters[i].guid) && method_id == getters[i].method &&
		    in->length == getters[i].length &&
		    !memcmp(in->pointer, getters[i].input, in->length))
			break;
	}
	if (i == NGETTERS || !(fw.allowed & BIT(i)) || instance || !fw.guid || strcmp(guid, fw.guid)) {
		forbidden++;
		printf("FORBIDDEN %s method %u\n", guid, method_id);
		return AE_ERROR;
	}
	assert(out->length == ACPI_ALLOCATE_BUFFER && !out->pointer);
	if (ncalls && jiffies - last_end < 250)
		gap_broken = true;
	calls[i]++;
	ncalls++;
	jiffies += fw.takes;
	last_end = jiffies;
	value = fw.value[i];
	if (fw.shape == FAILS)
		return AE_ERROR;
	if (fw.shape == NOTHING)
		return AE_OK;
	/* Exactly as large as it says, so that ASan sees a read past it. */
	obj = kzalloc(sizeof(*obj) + (fw.shape == BUFFER8 ? 8 : fw.shape == BUFFER3 ? 3 : 4), 0);
	data = (u8 *)(obj + 1);
	if (fw.shape == INTEGER) {
		obj->integer.type = ACPI_TYPE_INTEGER;
		obj->integer.value = value;
	} else {
		obj->buffer.type = fw.shape == STRING ? ACPI_TYPE_STRING : ACPI_TYPE_BUFFER;
		obj->buffer.length = fw.shape == BUFFER8 ? 8 : fw.shape == BUFFER3 ? 3 : 4;
		obj->buffer.pointer = data;
		for (i = 0; i < (int)obj->buffer.length && i < 4; i++)
			data[i] = value >> (8 * i);
	}
	out->pointer = obj;
	return AE_OK;
}

/* Like the WMI core: both ask the first device of the GUID, and say nothing of a second. */
int wmi_instance_count(const char *guid)
{
	live_asked++;
	return fw.guid && !strcmp(guid, fw.guid) ? fw.instances : -ENODEV;
}

char *wmi_get_acpi_device_uid(const char *guid)
{
	live_asked++;
	return fw.guid && !strcmp(guid, fw.guid) ? fw.uid : NULL;
}

/* ---- the fake PCI bus ---- */

static struct pci_dev pci[3];
static int pci_held;
static struct pci_dev *vga;

struct pci_dev *pci_get_base_class(unsigned int base_class, struct pci_dev *from)
{
	struct pci_dev *pdev = from ? from + 1 : pci;

	if (from)
		pci_held--;
	for (; pdev < pci + ARRAY_SIZE(pci); pdev++) {
		if (pdev->vendor && pdev->base_class == base_class) {
			pci_held++;
			return pdev;
		}
	}
	return NULL;
}

void pci_dev_put(struct pci_dev *pdev) { pci_held--; }
struct pci_dev *vga_default_device(void) { return vga; }

/* ---- the fake driver core ---- */

static struct platform_device the_device;
static struct platform_driver *the_driver;
static bool device_there, hwmon_there, bundle_fails, hwmon_fails;
static const struct hwmon_chip_info *the_chip;

struct platform_device *platform_create_bundle(struct platform_driver *driver,
					       int (*probe)(struct platform_device *),
					       void *res, unsigned int nres, const void *data, size_t size)
{
	int ret;

	assert(!device_there && !the_driver);
	if (bundle_fails)
		return ERR_PTR(-ENOMEM);
	ret = probe(&the_device);
	if (ret)
		return ERR_PTR(ret);
	the_driver = driver;
	device_there = true;
	return &the_device;
}

void platform_device_unregister(struct platform_device *pdev)
{
	assert(pdev == &the_device && device_there);
	device_there = hwmon_there = false;
}

void platform_driver_unregister(struct platform_driver *driver)
{
	assert(driver == the_driver && !device_there);
	the_driver = NULL;
}

struct device *devm_hwmon_device_register_with_info(struct device *dev, const char *name, void *drvdata,
						    const struct hwmon_chip_info *info,
						    const struct attribute_group **groups)
{
	check(!strcmp(name, "legion_control_sensors"), "hwmon name %s", name);
	check(!groups, "more hwmon files");
	if (hwmon_fails)
		return ERR_PTR(-ENOMEM);
	the_chip = info;
	hwmon_there = true;
	return dev;
}

/* ---- loading ---- */

/* A module that was never loaded. */
static void reset_module(void)
{
	memset(lcs_codes, 0, sizeof(lcs_codes));
	memset(lcs_fans, 0, sizeof(lcs_fans));
	memset(lcs_temps, 0, sizeof(lcs_temps));
	lcs_called = lcs_stopped = lcs_asleep = lcs_settling = false;
	lcs_slow_calls = 0;
	lcs_last_call = lcs_settled = 0;
	lcs_device = NULL;
}

static void forget_calls(void)
{
	memset(calls, 0, sizeof(calls));
	ncalls = 0;
}

static int load(void)
{
	int ret;

	reset_module();
	forget_calls();
	live_asked = tables_asked = 0;
	ret = lcs_init();
	check(!ncalls, "%d firmware calls at load", ncalls);
	check_clean("after loading");
	return ret;
}

static void unload(void)
{
	lcs_exit();
	check(!device_there && !the_driver && !hwmon_there, "something stays after unloading");
	check_clean("after unloading");
}

/* A laptop with the tables of @name, of which only @guid is live. */
static void laptop(const char *name, const char *guid, unsigned int allowed)
{
	static const u64 values[NGETTERS] = { 1800, 1900, 48, 52, 2000, 2100, 50, 2200, 2300 };

	load_case(name);
	fake_dmi[DMI_SYS_VENDOR] = "LENOVO";
	fake_dmi[DMI_PRODUCT_NAME] = "82RE";
	memset(&fw, 0, sizeof(fw));
	fw.guid = guid;
	fw.instances = 1;
	fw.uid = "TEST";
	fw.allowed = allowed;
	fw.takes = 3;
	memcpy(fw.value, values, sizeof(values));
	memset(pci, 0, sizeof(pci));
	vga = NULL;
}

#define G0_GETTERS	(BIT(G8) | BIT(G9) | BIT(G18))
#define G1_GETTERS	(BIT(F70) | BIT(F71) | BIT(F83) | BIT(F84))
#define G2_GETTERS	(BIT(O1) | BIT(O2))
static void laptop_g0(void) { laptop("unchanged", getters[G8].guid, G0_GETTERS); }
static void laptop_g1(void) { laptop("unchanged", getters[F70].guid, G1_GETTERS); }
static void laptop_g2(void) { laptop("method", getters[O1].guid, G2_GETTERS); }

/* The files of the hwmon device, "fan1 fan2 temp1"; each is read-only and has its label. */
static const char *hwmon_files(void)
{
	static char text[200];
	const struct hwmon_channel_info * const *info;
	int len = 0;

	text[0] = '\0';
	if (!hwmon_there)
		return "none";
	for (info = the_chip->info; *info; info++) {
		enum hwmon_sensor_types type = (*info)->type;
		const char *kind = type == hwmon_fan ? "fan" : type == hwmon_temp ? "temp" : "other";
		u32 input = type == hwmon_fan ? hwmon_fan_input : hwmon_temp_input;
		u32 label = type == hwmon_fan ? hwmon_fan_label : hwmon_temp_label;
		int ch;

		for (ch = 0; (*info)->config[ch]; ch++) {
			umode_t mode = the_chip->ops->is_visible(NULL, type, input, ch);
			const char *name = NULL;

			check((*info)->config[ch] == (BIT(input) | BIT(label)), "other %s files", kind);
			check(mode == the_chip->ops->is_visible(NULL, type, label, ch), "label mode");
			if (!mode)
				continue;
			check(mode == 0444, "%s%d_input has mode %o", kind, ch + 1, mode);
			check(!the_chip->ops->read_string(&the_device.dev, type, label, ch, &name) && name &&
			      !strcmp(name, type == hwmon_fan ? (ch ? "Fan 2" : "Fan 1") :
				      (ch ? "EC GPU" : "EC CPU")), "%s%d_label", kind, ch + 1);
			check(the_chip->ops->read_string(&the_device.dev, type, input, ch, &name) == -EOPNOTSUPP,
			      "a string of %s%d_input", kind, ch + 1);
			len += snprintf(text + len, sizeof(text) - len, "%s%s%d", len ? " " : "", kind, ch + 1);
		}
	}
	return text;
}

static char status_text[PAGE_SIZE];
static const char *read_status(void)
{
	struct attribute **attrs = the_driver->driver.dev_groups[0]->attrs;
	struct device_attribute *attr = (struct device_attribute *)attrs[0];

	check(!attrs[1] && !the_driver->driver.dev_groups[1], "more files than status");
	check(!strcmp(attr->attr.name, "status"), "the file is %s", attr->attr.name);
	check(attr->attr.mode == 0444 && !attr->store, "status can be written");
	attr->show(&the_device.dev, attr, status_text);
	return status_text;
}

static bool status_has(const char *line)
{
	const char *at = strstr(read_status(), line);

	return at && (at == status_text || at[-1] == '\n') && at[strlen(line)] == '\n';
}

/* The reading, or the error. */
static long read_input(enum hwmon_sensor_types type, int number)
{
	long value = -12345;
	int ret = the_chip->ops->read(&the_device.dev, type, type == hwmon_fan ? (u32)hwmon_fan_input :
				      (u32)hwmon_temp_input, number - 1, &value);

	check(!pci_held, "%d PCI devices held", pci_held);
	return ret ? ret : value;
}
#define fan(n)	read_input(hwmon_fan, n)
#define temp(n)	read_input(hwmon_temp, n)

/* ---- the module ---- */

static void test_machines(void)
{
	static const struct { const char *vendor, *product; int want; } machines[] = {
		{ "LENOVO", "82RG", -ENODEV },
		{ "LENOVO", "82RG ", -ENODEV },
		{ "Lenovo", "82RE", -ENODEV },
		{ "LENOVO ", "82RE", -ENODEV },
		{ "ASUS", "82RE", -ENODEV },
		{ NULL, "82RE", -ENODEV },
		{ "LENOVO", NULL, -ENODEV },
		{ "LENOVO", "82RE", 0 },
		{ "LENOVO", "83XX", 0 },
	};
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(machines); i++) {
		int ret;

		laptop_g1();
		fake_dmi[DMI_SYS_VENDOR] = machines[i].vendor;
		fake_dmi[DMI_PRODUCT_NAME] = machines[i].product;
		ret = load();
		check(ret == machines[i].want, "\"%s\" \"%s\": %d", machines[i].vendor ?: "-",
		      machines[i].product ?: "-", ret);
		if (!ret) {
			unload();
			continue;
		}
		check(!tables_asked && !live_asked && !device_there && !hwmon_there,
		      "\"%s\" \"%s\": something was done", machines[i].vendor ?: "-",
		      machines[i].product ?: "-");
	}
}

static void test_families(void)
{
	laptop_g0();
	check(!load(), "G0");
	check(status_has("g0-sensors OK") && status_has("g1-sensors NOT_LIVE") &&
	      status_has("g2-method WDG_DYNAMIC"), "G0: %s", status_text);
	check(!strcmp(hwmon_files(), "fan1 fan2 temp1"), "G0: %s", hwmon_files());
	check(fan(1) == 2000 && fan(2) == 2100 && temp(1) == 50000, "G0: readings");
	check(calls[G8] == 1 && calls[G9] == 1 && calls[G18] == 1 && ncalls == 3, "G0: calls");
	check(temp(2) == -EOPNOTSUPP && ncalls == 3, "G0: a channel it does not have");
	unload();

	laptop_g1();
	check(!load(), "G1");
	check(status_has("g1-sensors OK") && status_has("g0-sensors NOT_LIVE"), "G1: %s", status_text);
	check(!strcmp(hwmon_files(), "fan1 fan2 temp1 temp2"), "G1: %s", hwmon_files());
	check(fan(1) == 1800 && fan(2) == 1900 && temp(1) == 48000 && temp(2) == 52000, "G1: readings");
	check(calls[F70] == 1 && calls[F71] == 1 && calls[F83] == 1 && calls[F84] == 1 && ncalls == 4,
	      "G1: calls");
	unload();

	laptop_g2();
	check(!load(), "G2");
	check(status_has("g2-method OK") && status_has("g2-fans WDG_DYNAMIC"), "G2: %s", status_text);
	check(!strcmp(hwmon_files(), "fan1 fan2"), "G2: %s", hwmon_files());
	check(fan(1) == 2200 && fan(2) == 2300 && ncalls == 2, "G2: readings");
	unload();

	/* The same names with a handler that holds the firmware's lock: other code, no call. */
	laptop("handler-that-holds-a-mutex", getters[O1].guid, 0);
	check(!load(), "other code");
	check(status_has("g2-fans DIGEST") && !strstr(read_status(), "OK"), "other code: %s", status_text);
	check(!strcmp(hwmon_files(), "none") && device_there, "other code: %s", hwmon_files());
	unload();

	/* Tables that are not read whole. */
	laptop("load", getters[F70].guid, 0);
	check(!load(), "Load");
	check(status_has("g1-sensors INCOMPLETE") && status_has("g2-edges INCOMPLETE"), "Load: %s",
	      status_text);
	check(!strcmp(hwmon_files(), "none"), "Load: %s", hwmon_files());
	unload();

	/* Two manifests that match: the first one's channel stays. */
	laptop("unchanged", getters[O1].guid, G2_GETTERS);
	check(!load(), "two manifests");
	check(status_has("g2-fans OK") && status_has("g2-mixed OK"), "two manifests: %s", status_text);
	check(lcs_fans[0].channel == &lcs_manifests[2].ch[0], "two manifests: not the first");
	unload();
}

/* The GUID's record of the only _WDG of "unchanged". */
static u8 *record_of(const char *guid_text)
{
	guid_t guid;
	u32 at;

	assert(!guid_parse(guid_text, &guid));
	for (at = 36; at + 20 <= images[0].length; at++) {
		if (!memcmp(images[0].bytes + at, &guid, 16))
			return images[0].bytes + at;
	}
	assert(0);
	return NULL;
}

static void test_mainline_fans(void)
{
	guid_t cd00;

	/* The Fan Test Data is declared: no fan of "Other", and another channel stays. */
	laptop("fan-test-a-buffer", getters[O1].guid, G2_GETTERS);
	check(!load(), "Fan Test Data");
	check(status_has("g2-fans FANS_MAINLINE") && status_has("g2-unusable FANS_MAINLINE"),
	      "Fan Test Data: %s", status_text);
	check(!strcmp(hwmon_files(), "temp1"), "Fan Test Data: %s", hwmon_files());
	check(lcs_fans[0].channel == NULL && the_chip->ops->read(&the_device.dev, hwmon_fan,
	      hwmon_fan_input, 0, &(long){ 0 }) == -EOPNOTSUPP, "Fan Test Data: a fan");
	unload();

	/* Declared, but as the manifest says the driver cannot use it. */
	laptop("fan-test-unusable", getters[O1].guid, G2_GETTERS);
	check(!load(), "unusable Fan Test Data");
	check(status_has("g2-unusable OK") && status_has("g2-fans FANS_MAINLINE"),
	      "unusable Fan Test Data: %s", status_text);
	check(strstr(hwmon_files(), "fan1 fan2") && fan(1) == 2200, "unusable: %s", hwmon_files());
	unload();

	/* The capability data alone (CD00) does not make the driver show a fan. */
	laptop("unchanged", getters[O1].guid, G2_GETTERS);
	assert(!guid_parse("362A3AFE-3D96-4665-8530-96DAD5BB300E", &cd00));
	memcpy(record_of("4C435445-5645-4E54-8000-000000000001"), &cd00, 16);
	check(!load(), "CD00");
	check(status_has("g2-fans OK") && strstr(hwmon_files(), "fan1 fan2"), "CD00: %s", status_text);
	unload();
}

static void test_live(void)
{
	static const struct { int instances; char *uid; } wrong[] = {
		{ 0, "TEST" }, { -ENODEV, "TEST" }, { 1, NULL }, { 1, "TESU" }, { 1, "TES" }, { 1, "TEST1" },
	};
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(wrong); i++) {
		laptop_g1();
		fw.instances = wrong[i].instances;
		fw.uid = wrong[i].uid;
		fw.allowed = 0;
		check(!load(), "live %u", i);
		check(status_has("g1-sensors NOT_LIVE") && !strcmp(hwmon_files(), "none"), "live %u: %s", i,
		      status_text);
		unload();
	}

	/* A GUID that is there twice looks right on the bus; only the tables tell. */
	laptop("wdg-guid-twice", getters[O1].guid, 0);
	check(!load(), "a duplicate");
	check(status_has("g2-fans DUP_GUID") && !strcmp(hwmon_files(), "none"), "a duplicate: %s",
	      status_text);
	unload();

	/* The bus is asked only about a firmware that the tables say is the reviewed one. */
	laptop("wdg-a-package", getters[F70].guid, 0);
	check(!load() && !live_asked, "the bus was asked %d times", live_asked);
	unload();
}

static void test_cache(void)
{
	unsigned long start;

	laptop_g1();
	check(!load(), "cache");
	check(fan(1) == 1800 && ncalls == 1, "the first reading");
	start = jiffies;
	fw.value[F70] = 2500;
	jiffies = start + 4999;
	check(fan(1) == 1800 && ncalls == 1, "a call before 5 s");
	jiffies = start + 5000;
	check(fan(1) == 2500 && ncalls == 2, "no new call after 5 s");

	/* Each reading has its own, and the calls are 250 ms apart. */
	gap_broken = false;
	start = jiffies;
	check(fan(2) == 1900 && temp(1) == 48000 && temp(2) == 52000 && ncalls == 5, "the others");
	check(!gap_broken, "two calls within 250 ms");
	check(jiffies - start <= 3 * (250 + 3), "waited %lu ms", jiffies - start);
	jiffies += 100;
	check(fan(1) == 2500 && temp(2) == 52000 && ncalls == 5, "from the cache");

	/* No wait when the last call is long ago. */
	jiffies += 10000;
	start = jiffies;
	check(fan(1) == 2500 && jiffies - start == 3, "waited for nothing");

	/* An error is kept as long. */
	jiffies += 10000;
	fw.shape = FAILS;
	forget_calls();
	check(fan(1) == -EIO && fan(1) == -EIO && ncalls == 1, "an error is not kept");
	fw.shape = INTEGER;
	jiffies += 4990;
	check(fan(1) == -EIO && ncalls == 1, "an error is kept 5 s");
	jiffies += 10;
	check(fan(1) == 2500 && ncalls == 2, "an error is kept longer");
	unload();

	/* The first reading after loading does not wait, and the jiffies may wrap around. */
	laptop_g1();
	start = jiffies;
	jiffies = -2000UL;
	check(!load() && fan(1) == 1800 && jiffies == -2000UL + 3, "the first call waits");
	jiffies += 4999;
	check(fan(1) == 1800 && ncalls == 1, "jiffies wrapped: a call too early");
	jiffies += 1;
	check(fan(1) == 1800 && ncalls == 2, "jiffies wrapped: no call");
	unload();
	jiffies = start + 100000;
}

/* One fresh reading of @value in @shape. */
static long fresh(enum hwmon_sensor_types type, enum shape shape, u64 value)
{
	int i;

	jiffies += 100000;
	fw.shape = shape;
	for (i = 0; i < NGETTERS; i++)
		fw.value[i] = value;
	return read_input(type, 1);
}

static void test_values(void)
{
	static const struct { u64 raw; long rpm, celsius; } values[] = {
		{ 0, 0, -ENODATA },
		{ 1, -EIO, 1000 },
		{ 18, -EIO, 18000 },
		{ 99, -EIO, 99000 },
		{ 100, 100, 100000 },
		{ 125, 125, 125000 },
		{ 126, 126, -EIO },
		{ 1800, 1800, -EIO },
		{ 12000, 12000, -EIO },
		{ 12001, -EIO, -EIO },
		{ 0xffffffff, -EIO, -EIO },
		{ 0x100000000ULL + 1800, -EIO, -EIO },
	};
	unsigned int i;

	laptop_g1();
	check(!load(), "values");
	for (i = 0; i < ARRAY_SIZE(values); i++) {
		check(fresh(hwmon_fan, INTEGER, values[i].raw) == values[i].rpm, "%llu RPM",
		      (unsigned long long)values[i].raw);
		check(fresh(hwmon_temp, INTEGER, values[i].raw) == values[i].celsius, "%llu degrees",
		      (unsigned long long)values[i].raw);
	}
	check(fresh(hwmon_fan, BUFFER4, 1800) == 1800, "a buffer of 4 bytes");
	check(fresh(hwmon_fan, BUFFER8, 1800) == 1800, "a buffer of 8 bytes");
	check(fresh(hwmon_fan, BUFFER3, 1800) == -EIO, "a buffer of 3 bytes");
	check(fresh(hwmon_fan, STRING, 1800) == -EIO, "a string");
	check(fresh(hwmon_fan, NOTHING, 1800) == -EIO, "no answer");
	check(fresh(hwmon_fan, FAILS, 1800) == -EIO, "a failure");
	unload();
}

static void test_slow(void)
{
	unsigned long start;

	laptop_g1();
	check(!load(), "slow");
	fw.takes = 2000;
	check(fan(1) == 1800, "2 s is not slow");
	jiffies += 10000;

	/* A slow call: no value, and 60 s without another on that channel. */
	fw.takes = 2001;
	forget_calls();
	check(fan(1) == -EIO && ncalls == 1, "a slow call gives a value");
	start = jiffies;
	fw.takes = 3;
	jiffies = start + 59000;
	check(fan(1) == -EIO && ncalls == 1, "called again within 60 s");
	check(fan(2) == 1900 && ncalls == 2, "another channel waits too");
	jiffies = start + 60000;
	check(fan(1) == 1800 && ncalls == 3, "not called after 60 s");
	check(!status_has("stopped"), "stopped after one");

	/* A failure may be slow as well; the third slow call is the last one. */
	jiffies += 10000;
	fw.takes = 41000;
	fw.shape = FAILS;
	check(temp(1) == -EIO && !status_has("stopped"), "stopped after two");
	fw.shape = INTEGER;
	check(temp(2) == -EIO && status_has("stopped"), "not stopped after three");
	fw.takes = 3;
	forget_calls();
	jiffies += 1000000;
	check(fan(1) == -EIO && fan(2) == -EIO && temp(1) == -EIO && temp(2) == -EIO && !ncalls,
	      "a call after the stop");
	check(status_has("g1-sensors OK"), "the codes are gone");
	unload();

	/* Only a new load starts again. */
	check(!load() && !status_has("stopped") && fan(1) == 1800, "a new load");
	unload();
}

static void test_sleep(void)
{
	const struct dev_pm_ops *pm;

	laptop_g1();
	check(!load(), "sleep");
	pm = the_driver->driver.pm;
	check(fan(1) == 1800 && temp(1) == 48000, "before");
	fw.takes = 3000;
	check(fan(2) == -EIO, "a slow one before");
	fw.takes = 3;
	forget_calls();

	check(!pm->prepare(&the_device.dev), "prepare");
	fw.value[F70] = 2500;
	fw.value[F83] = 55;
	jiffies += 10000;
	check(fan(1) == -EAGAIN && temp(1) == -EAGAIN && !ncalls, "a call while asleep");
	pm->complete(&the_device.dev);
	check(fan(1) == -EAGAIN && !ncalls, "a call right after the resume");
	jiffies += 2999;
	check(fan(1) == -EAGAIN && !ncalls, "a call before 3 s");
	jiffies += 1;
	check(fan(1) == 2500 && temp(1) == 55000 && ncalls == 2, "not read after 3 s");

	/* A short sleep: no old value is shown, a slow call is not forgotten. */
	pm->prepare(&the_device.dev);
	pm->complete(&the_device.dev);
	jiffies += 3000;
	fw.value[F70] = 2600;
	fw.value[F83] = 56;
	check(fan(1) == 2600 && ncalls == 3, "the speed from before the sleep");
	check(temp(1) == 56000 && ncalls == 4, "the temperature from before the sleep");
	check(fan(2) == -EIO && ncalls == 4, "a slow call was forgotten");
	unload();
}

static void test_dgpu(void)
{
	laptop_g1();
	check(!load(), "dGPU");
	pci[0] = (struct pci_dev){ .vendor = 0x1002, .base_class = 3 };
	pci[1] = (struct pci_dev){ .vendor = 0x10de, .base_class = 3, .dev.suspended = true };
	pci[2] = (struct pci_dev){ .vendor = 0x10de, .base_class = 4, .dev.suspended = true };
	vga = &pci[0];
	check(temp(2) == -ENODATA && !ncalls, "a call for a suspended GPU");
	check(temp(1) == 48000 && fan(1) == 1800, "the others");
	pci[1].dev.suspended = false;
	check(temp(2) == 52000, "an active GPU");
	pci[1].dev.suspended = true;
	forget_calls();
	check(temp(2) == -ENODATA && !ncalls, "the cache of a suspended GPU");

	/* An AMD one that is not the primary; the integrated one may sleep. */
	pci[1] = (struct pci_dev){ .vendor = 0x1002, .base_class = 3, .dev.suspended = true };
	check(temp(2) == -ENODATA, "a suspended AMD GPU");
	pci[1].dev.suspended = false;
	pci[0].dev.suspended = true;
	check(temp(2) == 52000, "the integrated GPU sleeps");
	pci[0].vendor = 0x8086;
	vga = NULL;
	check(temp(2) == 52000, "an Intel GPU sleeps");
	unload();
}

static void test_failures(void)
{
	int n;

	laptop_g1();
	bundle_fails = true;
	check(load() == -ENOMEM && !hwmon_there, "no device");
	bundle_fails = false;
	hwmon_fails = true;
	check(load() == -ENOMEM && !device_there, "no hwmon device");
	hwmon_fails = false;

	/* Each allocation of the load in turn. */
	for (n = 1; n < 100; n++) {
		int ret;

		fake_alloc_fails = n;
		ret = load();
		if (!ret)
			break;
		check(ret == -ENOMEM && !device_there && !hwmon_there, "allocation %d: %d", n, ret);
	}
	check(n == 5, "%d allocations", n - 1);
	fake_alloc_fails = 0;
	unload();
}

int main(int argc, char **argv)
{
	assert(argc == 4);
	checks = atoi(argv[1]);
	failures = atoi(argv[2]);

	test_sha256();
	test_expected();
	test_tables();
	test_walks();
	test_doubtful();
	test_wdg_elsewhere();
	test_real_manifests();
	test_machines();
	test_families();
	test_mainline_fans();
	test_live();
	test_cache();
	test_values();
	test_slow();
	test_sleep();
	test_dgpu();
	test_failures();
	test_limits();
	test_mutated(atoi(argv[3]));
	check(!forbidden, "%d forbidden firmware calls", forbidden);
	drop_images();

	printf("%d checks, %d failures\n", checks, failures);
	return failures ? 1 : 0;
}
