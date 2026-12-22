/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * What the firmware's tables declare, and whether that is a reviewed firmware
 * (lcs_index.c). crates/legion-control-core/src/aml/raw.rs is the same reader in the
 * service: the same grammar, limits, records and codes. tests/expected.txt holds the two
 * together.
 */
#ifndef LCS_INDEX_H
#define LCS_INDEX_H

#include <linux/acpi.h>
#include <linux/siphash.h>
#include <linux/types.h>

#include "lcs_known.h"

/* The DSDT and the SSDTs. */
#define LCS_MAX_TABLES		64
/*
 * The root, one node for each segment of every path declared, opened by a Scope or named by
 * an External, and one for each further definition of the same path.
 */
#define LCS_MAX_NODES		100000
/* Containers open at once, If, Else and While included. */
#define LCS_MAX_CONTAINERS	32
/* The deepest operand of an expression. */
#define LCS_MAX_EXPRESSION	16
/* Segments of an absolute path. */
#define LCS_MAX_PATH		64
/* The largest _WDG buffer read. */
#define LCS_MAX_WDG		0xffff

#define LCS_GZ_GUID		"887B54E3-DDDC-4B2C-8B88-68A26A8835D0"
#define LCS_FAN_GUID		"92549549-4BDE-4F06-AC04-CE8BF898DBAA"
#define LCS_OTHER_GUID		"DC2A8805-3A8C-41BA-A6F7-092E0089CD3B"
/* The mainline driver needs this data block to show a fan. It is only looked for here. */
#define LCS_FAN_TEST_GUID	"B642801B-3D21-45DE-90AE-6E86F164FB21"

static const char * const lcs_guids[] = {
	[LCS_IFACE_GZ]		= LCS_GZ_GUID,
	[LCS_IFACE_FAN]		= LCS_FAN_GUID,
	[LCS_IFACE_OTHER]	= LCS_OTHER_GUID,
};

/* The answer for one manifest, in the order of the checks: the first that holds. */
enum lcs_code {
	LCS_LIMIT,		/* the tables are larger than what is read */
	LCS_INCOMPLETE,		/* the tables hold something that is not read */
	LCS_WDG_DYNAMIC,	/* the WMI mapping cannot be read from the tables */
	LCS_NO_GUID,
	LCS_DUP_GUID,
	LCS_WDG_MAP,		/* the GUID's record is not the reviewed one */
	LCS_NO_HANDLER,
	LCS_CONDITIONAL,	/* the handler is defined twice, or under a condition */
	LCS_DIGEST,		/* the handler is other code */
	LCS_RESOLVE,		/* an object the handler uses is another one */
	LCS_FANS_MAINLINE,	/* the mainline driver shows the fans; nothing else is here */
	LCS_NOT_LIVE,		/* the kernel's WMI device is not the reviewed one */
	LCS_OK,
	LCS_NUM_CODES,
};

/* What a definition is; 0 for a node that only has others below it. */
enum lcs_kind {
	LCS_ALIAS = 1,
	LCS_NAME,
	LCS_MUTEX,
	LCS_EVENT,
	LCS_REGION,
	LCS_DATA_REGION,
	LCS_BUFFER_FIELD,
	LCS_FIELD,
	LCS_INDEX_FIELD,
	LCS_BANK_FIELD,
	LCS_DEVICE,
	LCS_PROCESSOR,
	LCS_POWER_RESOURCE,
	LCS_THERMAL_ZONE,
	LCS_METHOD,
};

/**
 * struct lcs_def - one definition of a table
 * @start:       offset of its opcode in the table
 * @end:         offset of its end; a field unit has the span of its whole Field
 * @table:       index of the table, in load order
 * @kind:        enum lcs_kind, or 0 for no definition
 * @argc:        arguments of a method, else 0
 * @conditional: the interpreter may skip it: inside a table-level If, Else or While, or in
 *               the body of a Scope of something that may not be there yet, or of an object
 *               whose path is taken
 */
struct lcs_def {
	u32 start, end;
	u8 table;
	u8 kind;
	u8 argc;
	u8 conditional;
};

/**
 * struct lcs_node - one path, or a further definition of one
 * @parent:        index of the node above; the root (0) is its own
 * @seg:           the last segment of its path, its bytes read as a le32
 * @chain:         next node of the same hash bucket, 0 for none
 * @next:          next definition of the same path in reading order, 0 for none
 * @last:          in the first node of a path with definitions: the last of them
 * @again:         there too: the one the second walk must find next, 0 after the last
 * @def:           the definition
 * @depth:         segments of its path
 * @external:      an External names this path
 * @ext_type:      object type of the first such External
 * @ext_argc:      its argument count
 * @counts_differ: in the first node: not all definitions take as many arguments
 * @alias:         there too: one of them is an Alias, so nothing is looked for below it
 * @doubtful:      a Scope further down may have declared objects below this one
 */
struct lcs_node {
	u32 parent;
	u32 seg;
	u32 chain;
	u32 next, last, again;
	struct lcs_def def;
	u8 depth;
	bool external;
	u8 ext_type;
	u8 ext_argc;
	bool counts_differ;
	bool alias;
	bool doubtful;
};

struct lcs_table {
	struct acpi_table_header *header;
	const u8 *bytes;	/* the same, header included */
	u32 length;
};

/**
 * struct lcs_index - the definitions of every table
 * @fault:    0, -E2BIG (a limit) or -EINVAL (something that is not read): no index then
 * @ntables:  tables mapped, until lcs_index_close()
 * @tables:   in load order
 * @nodes:    the tree; the root is the first
 * @nnodes:   nodes used
 * @capacity: nodes allocated
 * @buckets:  first node of each hash bucket, 0 for none
 * @mask:     number of buckets less one
 * @key:      key of the hash, so that no table can be written to collide
 */
struct lcs_index {
	int fault;
	unsigned int ntables;
	struct lcs_table tables[LCS_MAX_TABLES];
	struct lcs_node *nodes;
	u32 nnodes;
	u32 capacity;
	u32 *buckets;
	u32 mask;
	hsiphash_key_t key;
};

#endif /* LCS_INDEX_H */
