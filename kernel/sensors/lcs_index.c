// SPDX-License-Identifier: GPL-2.0-only
/*
 * Reads what the firmware's ACPI tables declare outside methods, and checks it against the
 * reviewed firmware of lcs_known.h. It only reads bytes in memory: no AML runs, and nothing
 * of the firmware is called. Part of legion_control_sensors.c, which includes it.
 *
 * The bytes alone do not say how many arguments a name takes, so every table is read twice.
 * The first walk builds the tree, and a name it does not know yet takes no argument. The
 * second takes the argument counts from that tree and must declare the same objects, in the
 * same order at each path. Anything that is not read ends the walk, and then no manifest
 * matches: no guess is ever made.
 *
 * The interpreter creates the objects of a table in reading order, and skips the body of
 * what it cannot open. What it may not have, or may have elsewhere, is conditional or
 * doubtful here, and no manifest accepts it.
 *
 * Everything read is checked against the end of the innermost package. Nothing recurses: the
 * open containers and the open operand lists have fixed stacks. The time grows only with the
 * length of the tables: the definitions of one path are never gone through, and a name costs
 * at most two searches in each of the LCS_MAX_PATH + 1 scopes it may be in.
 */

#include <linux/acpi.h>
#include <linux/err.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/log2.h>
#include <linux/minmax.h>
#include <linux/overflow.h>
#include <linux/random.h>
#include <linux/sched.h>
#include <linux/siphash.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/types.h>
#include <linux/unaligned.h>
#include <linux/uuid.h>
#include <crypto/sha2.h>

#include "lcs_index.h"

#define LCS_ROOT	0
#define LCS_NONE	U32_MAX

/* Opcodes of AML (ACPI 6.5 section 20.3); 0x5b.. are the two-byte ones. */
enum lcs_op {
	LCS_OP_ZERO		= 0x00,
	LCS_OP_ONE		= 0x01,
	LCS_OP_ALIAS		= 0x06,
	LCS_OP_NAME		= 0x08,
	LCS_OP_BYTE		= 0x0a,
	LCS_OP_WORD		= 0x0b,
	LCS_OP_DWORD		= 0x0c,
	LCS_OP_STRING		= 0x0d,
	LCS_OP_QWORD		= 0x0e,
	LCS_OP_SCOPE		= 0x10,
	LCS_OP_BUFFER		= 0x11,
	LCS_OP_PACKAGE		= 0x12,
	LCS_OP_VAR_PACKAGE	= 0x13,
	LCS_OP_METHOD		= 0x14,
	LCS_OP_EXTERNAL		= 0x15,
	LCS_OP_EXT		= 0x5b,
	LCS_OP_LOCAL0		= 0x60,
	LCS_OP_ARG6		= 0x6e,
	LCS_OP_STORE		= 0x70,
	LCS_OP_REF_OF		= 0x71,
	LCS_OP_ADD		= 0x72,
	LCS_OP_CONCAT		= 0x73,
	LCS_OP_SUBTRACT		= 0x74,
	LCS_OP_INCREMENT	= 0x75,
	LCS_OP_DECREMENT	= 0x76,
	LCS_OP_MULTIPLY		= 0x77,
	LCS_OP_DIVIDE		= 0x78,
	LCS_OP_SHIFT_LEFT	= 0x79,
	LCS_OP_SHIFT_RIGHT	= 0x7a,
	LCS_OP_AND		= 0x7b,
	LCS_OP_NAND		= 0x7c,
	LCS_OP_OR		= 0x7d,
	LCS_OP_NOR		= 0x7e,
	LCS_OP_XOR		= 0x7f,
	LCS_OP_NOT		= 0x80,
	LCS_OP_FIND_SET_LEFT	= 0x81,
	LCS_OP_FIND_SET_RIGHT	= 0x82,
	LCS_OP_DEREF_OF		= 0x83,
	LCS_OP_CONCAT_RES	= 0x84,
	LCS_OP_MOD		= 0x85,
	LCS_OP_NOTIFY		= 0x86,
	LCS_OP_SIZE_OF		= 0x87,
	LCS_OP_INDEX		= 0x88,
	LCS_OP_MATCH		= 0x89,
	LCS_OP_CREATE_DWORD	= 0x8a,
	LCS_OP_CREATE_WORD	= 0x8b,
	LCS_OP_CREATE_BYTE	= 0x8c,
	LCS_OP_CREATE_BIT	= 0x8d,
	LCS_OP_OBJECT_TYPE	= 0x8e,
	LCS_OP_CREATE_QWORD	= 0x8f,
	LCS_OP_LAND		= 0x90,
	LCS_OP_LOR		= 0x91,
	LCS_OP_LNOT		= 0x92,
	LCS_OP_LEQUAL		= 0x93,
	LCS_OP_LGREATER		= 0x94,
	LCS_OP_LLESS		= 0x95,
	LCS_OP_TO_BUFFER	= 0x96,
	LCS_OP_TO_DECIMAL	= 0x97,
	LCS_OP_TO_HEX		= 0x98,
	LCS_OP_TO_INTEGER	= 0x99,
	LCS_OP_TO_STRING	= 0x9c,
	LCS_OP_COPY_OBJECT	= 0x9d,
	LCS_OP_MID		= 0x9e,
	LCS_OP_IF		= 0xa0,
	LCS_OP_ELSE		= 0xa1,
	LCS_OP_WHILE		= 0xa2,
	LCS_OP_NOOP		= 0xa3,
	LCS_OP_ONES		= 0xff,
	LCS_OP_MUTEX		= 0x5b01,
	LCS_OP_EVENT		= 0x5b02,
	LCS_OP_COND_REF_OF	= 0x5b12,
	LCS_OP_CREATE_FIELD	= 0x5b13,
	LCS_OP_STALL		= 0x5b21,
	LCS_OP_SLEEP		= 0x5b22,
	LCS_OP_ACQUIRE		= 0x5b23,
	LCS_OP_SIGNAL		= 0x5b24,
	LCS_OP_WAIT		= 0x5b25,
	LCS_OP_RESET		= 0x5b26,
	LCS_OP_RELEASE		= 0x5b27,
	LCS_OP_FROM_BCD		= 0x5b28,
	LCS_OP_TO_BCD		= 0x5b29,
	LCS_OP_REVISION		= 0x5b30,
	LCS_OP_DEBUG		= 0x5b31,
	LCS_OP_TIMER		= 0x5b33,
	LCS_OP_REGION		= 0x5b80,
	LCS_OP_FIELD		= 0x5b81,
	LCS_OP_DEVICE		= 0x5b82,
	LCS_OP_PROCESSOR	= 0x5b83,
	LCS_OP_POWER_RESOURCE	= 0x5b84,
	LCS_OP_THERMAL_ZONE	= 0x5b85,
	LCS_OP_INDEX_FIELD	= 0x5b86,
	LCS_OP_BANK_FIELD	= 0x5b87,
	LCS_OP_DATA_REGION	= 0x5b88,
};

/* Where a term stands, which decides what it may be. Lists of them are strings. */
#define LCS_TERM	'T'	/* a TermArg: data, a name (a call if a method), an expression */
#define LCS_DATA	'D'	/* the data of a Name: a constant or a name, never a call */
#define LCS_SUPER	'S'	/* a SuperName: a name, a local, Debug, RefOf, DerefOf, Index */
#define LCS_TARGET	'G'	/* a SuperName, or the zero byte for none */
#define LCS_SIMPLE	'L'	/* a name, a local or an argument */
#define LCS_BYTE	'b'
#define LCS_WORD	'w'
#define LCS_DECLARED	'n'	/* the name a statement declares */
#define LCS_REFERENCE	'r'	/* a name that refers to an object, never a call */

/* Reads bytes[pos..end]; pos is never above end. */
struct lcs_reader {
	const u8 *bytes;
	u32 pos, end;
};

/* A name as written: from the root, or some parents up, then its segments. */
struct lcs_path {
	bool root;
	u8 parents;
	u8 count;
	const u8 *segs;		/* count * 4 bytes */
};

/* A table, or a container, If, Else or While in it, that is being read. */
struct lcs_frame {
	u32 end;
	u32 scope;
	bool conditional;	/* the interpreter may skip it */
	bool is_if;		/* an Else may follow */
};

struct lcs_walk {
	struct lcs_index *index;
	struct lcs_reader rd;
	bool second;		/* the tree is complete, and only compared with */
	u8 table;
	u32 declared;		/* definitions read */
	unsigned int open;	/* frames around the statement, besides the table's */
	struct lcs_frame frames[LCS_MAX_CONTAINERS + 1];
};

/* ---- bytes ---- */

static bool __init lcs_at_end(const struct lcs_reader *rd)
{
	return rd->pos >= rd->end;
}

static int __init lcs_skip(struct lcs_reader *rd, u32 count)
{
	if (count > rd->end - rd->pos)
		return -EINVAL;
	rd->pos += count;
	return 0;
}

static int __init lcs_byte(struct lcs_reader *rd, u8 *value)
{
	if (lcs_at_end(rd))
		return -EINVAL;
	*value = rd->bytes[rd->pos++];
	return 0;
}

/* The opcode here, 0x5b.. for a two-byte one; 0 at the end. */
static u16 __init lcs_opcode(const struct lcs_reader *rd)
{
	u8 first;

	if (lcs_at_end(rd))
		return 0;
	first = rd->bytes[rd->pos];
	if (first == LCS_OP_EXT && rd->end - rd->pos > 1)
		return first << 8 | rd->bytes[rd->pos + 1];
	return first;
}

static u32 __init lcs_opcode_len(u16 code)
{
	return code > 0xff ? 2 : 1;
}

/* The number a PkgLength encodes: 6 bits alone, or 4 bits and 8 more of each next byte. */
static int __init lcs_pkg_value(struct lcs_reader *rd, u32 *value)
{
	unsigned int i, follow;
	u8 lead, byte;

	if (lcs_byte(rd, &lead))
		return -EINVAL;
	follow = lead >> 6;
	if (!follow) {
		*value = lead & 0x3f;
		return 0;
	}
	if (lead & 0x30)
		return -EINVAL;
	*value = lead & 0x0f;
	for (i = 0; i < follow; i++) {
		if (lcs_byte(rd, &byte))
			return -EINVAL;
		*value |= (u32)byte << (4 + 8 * i);
	}
	return 0;
}

/* Reads @code and its PkgLength; @end is where the package ends, inside the current end. */
static int __init lcs_package(struct lcs_reader *rd, u16 code, u32 *end)
{
	u32 start, length;

	if (lcs_skip(rd, lcs_opcode_len(code)))
		return -EINVAL;
	start = rd->pos;
	if (lcs_pkg_value(rd, &length))
		return -EINVAL;
	if (length > rd->end - start || start + length < rd->pos)
		return -EINVAL;
	*end = start + length;
	return 0;
}

static int __init lcs_skip_package(struct lcs_reader *rd, u16 code)
{
	u32 end;

	if (lcs_package(rd, code, &end))
		return -EINVAL;
	rd->pos = end;
	return 0;
}

static bool __init lcs_is_lead(u8 byte)
{
	return (byte >= 'A' && byte <= 'Z') || byte == '_';
}

static bool __init lcs_is_seg(const u8 *seg)
{
	int i;

	if (!lcs_is_lead(seg[0]))
		return false;
	for (i = 1; i < 4; i++) {
		if (!lcs_is_lead(seg[i]) && !(seg[i] >= '0' && seg[i] <= '9'))
			return false;
	}
	return true;
}

#define LCS_DUAL_NAME	0x2e
#define LCS_MULTI_NAME	0x2f

static bool __init lcs_starts_name(u8 byte)
{
	return lcs_is_lead(byte) || byte == '\\' || byte == '^' ||
	       byte == LCS_DUAL_NAME || byte == LCS_MULTI_NAME;
}

/* One segment, without prefixes. */
static int __init lcs_read_seg(struct lcs_reader *rd, struct lcs_path *name)
{
	const u8 *seg = rd->bytes + rd->pos;

	if (lcs_skip(rd, 4) || !lcs_is_seg(seg))
		return -EINVAL;
	*name = (struct lcs_path){ .count = 1, .segs = seg };
	return 0;
}

/* A NameString: '\' or any number of '^', then no segment, one, two or a counted number. */
static int __init lcs_read_name(struct lcs_reader *rd, struct lcs_path *name)
{
	unsigned int i;
	u8 lead;

	*name = (struct lcs_path){ };
	if (lcs_byte(rd, &lead))
		return -EINVAL;
	if (lead == '\\') {
		name->root = true;
		if (lcs_byte(rd, &lead))
			return -EINVAL;
	} else {
		while (lead == '^') {
			if (name->parents == U8_MAX)
				return -EINVAL;
			name->parents++;
			if (lcs_byte(rd, &lead))
				return -EINVAL;
		}
	}

	switch (lead) {
	case 0:
		break;
	case LCS_DUAL_NAME:
		name->count = 2;
		break;
	case LCS_MULTI_NAME:
		if (lcs_byte(rd, &name->count) || !name->count)
			return -EINVAL;
		break;
	default:
		/* The byte is the segment's first. */
		rd->pos--;
		name->count = 1;
	}

	name->segs = rd->bytes + rd->pos;
	if (lcs_skip(rd, name->count * 4))
		return -EINVAL;
	for (i = 0; i < name->count; i++) {
		if (!lcs_is_seg(name->segs + i * 4))
			return -EINVAL;
	}
	return 0;
}

/* ---- the tree ---- */

static u32 __init lcs_bucket(const struct lcs_index *index, u32 parent, u32 seg)
{
	return hsiphash_2u32(parent, seg, &index->key) & index->mask;
}

static u32 __init lcs_child(const struct lcs_index *index, u32 parent, u32 seg)
{
	u32 at = index->buckets[lcs_bucket(index, parent, seg)];

	for (; at; at = index->nodes[at].chain) {
		if (index->nodes[at].parent == parent && index->nodes[at].seg == seg)
			return at;
	}
	return LCS_NONE;
}

static int __init lcs_add_node(struct lcs_index *index, u32 parent, u32 seg, u8 depth, u32 *added)
{
	struct lcs_node *node;

	if (index->nnodes >= index->capacity)
		return -E2BIG;
	*added = index->nnodes++;
	node = &index->nodes[*added];
	node->parent = parent;
	node->seg = seg;
	node->depth = depth;
	return 0;
}

static u32 __init lcs_seg(const struct lcs_path *name, unsigned int i)
{
	return get_unaligned_le32(name->segs + i * 4);
}

/*
 * Where @name, written in @scope, starts: the root, or the scope its '^' go up to. LCS_NONE
 * above the root, or when the path would be longer than LCS_MAX_PATH.
 */
static u32 __init lcs_start(const struct lcs_index *index, const struct lcs_path *name, u32 scope)
{
	u32 at = name->root ? LCS_ROOT : scope;
	unsigned int i;

	for (i = 0; i < name->parents; i++) {
		if (at == LCS_ROOT)
			return LCS_NONE;
		at = index->nodes[at].parent;
	}
	return index->nodes[at].depth + name->count <= LCS_MAX_PATH ? at : LCS_NONE;
}

/*
 * The node at exactly the path @name gives in @scope, or LCS_NONE. Nothing is found below an
 * Alias: for the interpreter that is below the object it stands for, at another path.
 */
static u32 __init lcs_exact(const struct lcs_index *index, const struct lcs_path *name, u32 scope)
{
	u32 at = lcs_start(index, name, scope);
	unsigned int i;

	for (i = 0; i < name->count && at != LCS_NONE; i++) {
		if (index->nodes[at].alias)
			return LCS_NONE;
		at = lcs_child(index, at, lcs_seg(name, i));
	}
	return at;
}

/* lcs_exact(), making the nodes that are not there. */
static int __init lcs_make(struct lcs_index *index, const struct lcs_path *name, u32 scope,
			   u32 *made)
{
	u32 at = lcs_start(index, name, scope);
	unsigned int i;

	for (i = 0; i < name->count && at != LCS_NONE; i++) {
		u32 seg = lcs_seg(name, i);
		u32 child = lcs_child(index, at, seg);

		if (child == LCS_NONE) {
			u32 *bucket = &index->buckets[lcs_bucket(index, at, seg)];

			if (lcs_add_node(index, at, seg, index->nodes[at].depth + 1, &child))
				return -E2BIG;
			index->nodes[child].chain = *bucket;
			*bucket = child;
		}
		at = child;
	}
	*made = at;
	return 0;
}

/* Adds a definition of the path of @node, after those already there. */
static int __init lcs_define(struct lcs_index *index, u32 node, const struct lcs_def *def)
{
	struct lcs_node *first = &index->nodes[node];
	u32 further;

	if (def->kind == LCS_ALIAS)
		first->alias = true;
	if (!first->def.kind) {
		first->def = *def;
		first->last = node;
		first->again = node;
		return 0;
	}
	if (lcs_add_node(index, first->parent, first->seg, first->depth, &further))
		return -E2BIG;
	index->nodes[further].def = *def;
	index->nodes[first->last].next = further;
	first->last = further;
	if (def->argc != first->def.argc)
		first->counts_differ = true;
	return 0;
}

/* The second walk found @def at the path of @node: it must be the next one there. */
static int __init lcs_find_again(struct lcs_index *index, u32 node, const struct lcs_def *def)
{
	struct lcs_node *first = &index->nodes[node];
	const struct lcs_def *old;

	if (!first->again)
		return -EINVAL;
	old = &index->nodes[first->again].def;
	if (old->start != def->start || old->end != def->end || old->table != def->table ||
	    old->kind != def->kind || old->argc != def->argc ||
	    old->conditional != def->conditional)
		return -EINVAL;
	first->again = index->nodes[first->again].next;
	return 0;
}

/* A single segment without a prefix is searched for upward. */
static bool __init lcs_searched(const struct lcs_path *name)
{
	return !name->root && !name->parents && name->count == 1;
}

/*
 * The nearest node that @name means in @scope and that has a definition, or with @external
 * an External; LCS_NONE if there is none.
 */
static u32 __init lcs_resolve(const struct lcs_index *index, const struct lcs_path *name,
			      u32 scope, bool external)
{
	for (;;) {
		u32 at = lcs_exact(index, name, scope);

		if (at != LCS_NONE &&
		    (external ? index->nodes[at].external : !!index->nodes[at].def.kind))
			return at;
		if (!lcs_searched(name) || scope == LCS_ROOT)
			return LCS_NONE;
		scope = index->nodes[scope].parent;
	}
}

/* The argument count of the object @seg the interpreter makes at the root; negative if none. */
static int __init lcs_root_object(u32 seg)
{
	static const char names[][5] __initconst = {
		"_GL_", "_OS_", "_REV", "_SB_", "_GPE", "_PR_", "_SI_", "_TZ_",
	};
	unsigned int i;

	if (seg == get_unaligned_le32("_OSI"))
		return 1;
	for (i = 0; i < ARRAY_SIZE(names); i++) {
		if (seg == get_unaligned_le32(names[i]))
			return 0;
	}
	return -EINVAL;
}

/* The same for what @name means in @scope. */
static int __init lcs_predefined(const struct lcs_index *index, const struct lcs_path *name,
				 u32 scope)
{
	if (name->count != 1)
		return -EINVAL;
	if (!lcs_searched(name) && lcs_start(index, name, scope) != LCS_ROOT)
		return -EINVAL;
	return lcs_root_object(lcs_seg(name, 0));
}

/* How many arguments @name takes in @scope; negative when the tables do not say. */
static int __init lcs_argc(const struct lcs_index *index, const struct lcs_path *name, u32 scope)
{
	const struct lcs_node *node;
	int argc;
	u32 at;

	if (!name->count)
		return -EINVAL;

	at = lcs_resolve(index, name, scope, false);
	if (at != LCS_NONE) {
		node = &index->nodes[at];
		return node->counts_differ ? -EINVAL : node->def.argc;
	}

	argc = lcs_predefined(index, name, scope);
	if (argc >= 0)
		return argc;

	at = lcs_resolve(index, name, scope, true);
	if (at == LCS_NONE)
		return -EINVAL;
	node = &index->nodes[at];
	if (node->ext_type != ACPI_TYPE_METHOD)
		return 0;
	return node->ext_argc <= ACPI_METHOD_NUM_ARGS ? node->ext_argc : -EINVAL;
}

/* ---- terms ---- */

/* The operands of an opcode that may stand in an expression; NULL for any other. */
static const char * __init lcs_operands(u16 code)
{
	switch (code) {
	case LCS_OP_NOOP:
	case LCS_OP_REVISION:
	case LCS_OP_TIMER:
		return "";
	case LCS_OP_REF_OF:
	case LCS_OP_INCREMENT:
	case LCS_OP_DECREMENT:
	case LCS_OP_SIZE_OF:
	case LCS_OP_OBJECT_TYPE:
	case LCS_OP_SIGNAL:
	case LCS_OP_RESET:
	case LCS_OP_RELEASE:
		return "S";
	case LCS_OP_DEREF_OF:
	case LCS_OP_LNOT:
	case LCS_OP_STALL:
	case LCS_OP_SLEEP:
		return "T";
	case LCS_OP_STORE:
		return "TS";
	case LCS_OP_NOTIFY:
	case LCS_OP_WAIT:
		return "ST";
	case LCS_OP_ACQUIRE:
		return "Sw";
	case LCS_OP_COND_REF_OF:
		return "SG";
	case LCS_OP_COPY_OBJECT:
		return "TL";
	case LCS_OP_NOT:
	case LCS_OP_FIND_SET_LEFT:
	case LCS_OP_FIND_SET_RIGHT:
	case LCS_OP_TO_BUFFER:
	case LCS_OP_TO_DECIMAL:
	case LCS_OP_TO_HEX:
	case LCS_OP_TO_INTEGER:
	case LCS_OP_FROM_BCD:
	case LCS_OP_TO_BCD:
		return "TG";
	case LCS_OP_LAND:
	case LCS_OP_LOR:
	case LCS_OP_LEQUAL:
	case LCS_OP_LGREATER:
	case LCS_OP_LLESS:
		return "TT";
	case LCS_OP_ADD:
	case LCS_OP_CONCAT:
	case LCS_OP_SUBTRACT:
	case LCS_OP_MULTIPLY:
	case LCS_OP_SHIFT_LEFT:
	case LCS_OP_SHIFT_RIGHT:
	case LCS_OP_AND:
	case LCS_OP_NAND:
	case LCS_OP_OR:
	case LCS_OP_NOR:
	case LCS_OP_XOR:
	case LCS_OP_CONCAT_RES:
	case LCS_OP_MOD:
	case LCS_OP_INDEX:
	case LCS_OP_TO_STRING:
		return "TTG";
	case LCS_OP_DIVIDE:
		return "TTGG";
	case LCS_OP_MID:
		return "TTTG";
	case LCS_OP_MATCH:
		return "TbTbTT";
	default:
		return NULL;
	}
}

/* The bytes of an integer constant with its opcode; 0 for any other opcode. */
static u32 __init lcs_integer_len(u16 code)
{
	switch (code) {
	case LCS_OP_ZERO:
	case LCS_OP_ONE:
	case LCS_OP_ONES:
		return 1;
	case LCS_OP_BYTE:
		return 2;
	case LCS_OP_WORD:
		return 3;
	case LCS_OP_DWORD:
		return 5;
	case LCS_OP_QWORD:
		return 9;
	default:
		return 0;
	}
}

static int __init lcs_skip_string(struct lcs_reader *rd)
{
	u8 byte;

	do {
		if (lcs_byte(rd, &byte))
			return -EINVAL;
	} while (byte);
	return 0;
}

/*
 * Skips what stands at @place up to its operands, and gives the places of those: the
 * operands of an opcode, or the arguments of a call.
 */
static int __init lcs_skip_head(const struct lcs_index *index, struct lcs_reader *rd, char place,
				u32 scope, bool strict, const char **operands)
{
	static const char call[] __initconst = "TTTTTTT";
	bool value = place == LCS_TERM || place == LCS_DATA;
	u16 code = lcs_opcode(rd);
	struct lcs_path name;
	int argc;

	*operands = "";
	if (lcs_at_end(rd))
		return -EINVAL;

	if (code >= LCS_OP_LOCAL0 && code <= LCS_OP_ARG6 && place != LCS_DATA)
		return lcs_skip(rd, 1);

	if (lcs_starts_name(rd->bytes[rd->pos])) {
		if (lcs_read_name(rd, &name))
			return -EINVAL;
		if (place != LCS_TERM)
			return 0;
		argc = lcs_argc(index, &name, scope);
		if (argc < 0) {
			if (strict)
				return -EINVAL;
			argc = 0;
		}
		*operands = call + ACPI_METHOD_NUM_ARGS - argc;
		return 0;
	}

	if (code == LCS_OP_ZERO && place == LCS_TARGET)
		return lcs_skip(rd, 1);
	if (value && lcs_integer_len(code))
		return lcs_skip(rd, lcs_integer_len(code));
	if (value && code == LCS_OP_STRING)
		return lcs_skip_string(rd);
	if (value && (code == LCS_OP_BUFFER || code == LCS_OP_PACKAGE ||
		      code == LCS_OP_VAR_PACKAGE))
		return lcs_skip_package(rd, code);
	if (code == LCS_OP_DEBUG && place != LCS_DATA && place != LCS_SIMPLE)
		return lcs_skip(rd, 2);

	switch (place) {
	case LCS_TERM:
		break;
	case LCS_SUPER:
	case LCS_TARGET:
		if (code == LCS_OP_REF_OF || code == LCS_OP_DEREF_OF || code == LCS_OP_INDEX)
			break;
		return -EINVAL;
	default:
		return -EINVAL;
	}
	*operands = lcs_operands(code);
	if (!*operands)
		return -EINVAL;
	return lcs_skip(rd, lcs_opcode_len(code));
}

/*
 * Skips the term at @place, which is @depth operands deep. With @strict every name must have
 * a known argument count, else an unknown one takes none.
 */
static int __init lcs_skip_term(const struct lcs_index *index, struct lcs_reader *rd, char place,
				u32 scope, unsigned int depth, bool strict)
{
	/* What is still to come of each open list; one per depth, as the check below says. */
	const char *lists[LCS_MAX_EXPRESSION + 1];
	unsigned int open = 0;
	int ret;

	for (;;) {
		cond_resched();
		if (depth + open > LCS_MAX_EXPRESSION)
			return -E2BIG;
		ret = lcs_skip_head(index, rd, place, scope, strict, &lists[open]);
		if (ret)
			return ret;
		open++;

		/* On to the next operand that is a term. */
		for (;;) {
			place = *lists[open - 1];
			if (!place) {
				if (!--open)
					return 0;
				continue;
			}
			lists[open - 1]++;
			if (place != LCS_BYTE && place != LCS_WORD)
				break;
			if (lcs_skip(rd, place == LCS_WORD ? 2 : 1))
				return -EINVAL;
		}
	}
}

/* ---- fields ---- */

struct lcs_unit {
	struct lcs_path name;
	u32 offset, bits;
	u8 access, attrib;
};

/* Reads a field list up to the end of the reader. */
struct lcs_units {
	u32 offset;
	u8 access, attrib;
};

static int __init lcs_skip_bits(struct lcs_units *units, u32 bits)
{
	return check_add_overflow(units->offset, bits, &units->offset) ? -EINVAL : 0;
}

/* The next named unit: 1, or 0 at the end of the list. */
static int __init lcs_next_unit(struct lcs_reader *rd, struct lcs_units *units,
				struct lcs_unit *unit)
{
	struct lcs_path name;
	u8 lead, access;
	u32 bits;

	while (!lcs_at_end(rd)) {
		lead = rd->bytes[rd->pos];
		if (lcs_is_lead(lead)) {
			if (lcs_read_seg(rd, &unit->name) || lcs_pkg_value(rd, &unit->bits))
				return -EINVAL;
			unit->offset = units->offset;
			unit->access = units->access;
			unit->attrib = units->attrib;
			return lcs_skip_bits(units, unit->bits) ? -EINVAL : 1;
		}

		rd->pos++;
		switch (lead) {
		case 0x00:	/* reserved bits, or Offset () */
			if (lcs_pkg_value(rd, &bits) || lcs_skip_bits(units, bits))
				return -EINVAL;
			break;
		case 0x01:	/* AccessAs () */
		case 0x03:	/* the same with a length */
			if (lcs_byte(rd, &access) || lcs_byte(rd, &units->attrib))
				return -EINVAL;
			units->access = access & 0x0f;
			if (lead == 0x03 && lcs_skip(rd, 1))
				return -EINVAL;
			break;
		case 0x02:	/* Connection () */
			if (lcs_opcode(rd) == LCS_OP_BUFFER) {
				if (lcs_skip_package(rd, LCS_OP_BUFFER))
					return -EINVAL;
			} else if (lcs_read_name(rd, &name)) {
				return -EINVAL;
			}
			break;
		default:
			return -EINVAL;
		}
	}
	return 0;
}

/* ---- the walk ---- */

/* Declares @name; @node is its path's, for the statements of a container. */
static int __init lcs_declare(struct lcs_walk *w, enum lcs_kind kind, const struct lcs_path *name,
			      u32 start, u32 end, u8 argc, u32 *node)
{
	const struct lcs_frame *frame = &w->frames[w->open];
	const struct lcs_def def = {
		.start = start,
		.end = end,
		.table = w->table,
		.kind = kind,
		.argc = argc,
		.conditional = frame->conditional,
	};
	int ret;

	if (!name->count)
		return -EINVAL;

	w->declared++;
	if (w->second) {
		*node = lcs_exact(w->index, name, frame->scope);
		if (*node == LCS_NONE)
			return -EINVAL;
		return lcs_find_again(w->index, *node, &def);
	}

	ret = lcs_make(w->index, name, frame->scope, node);
	if (ret)
		return ret;
	if (*node == LCS_NONE)
		return -EINVAL;
	return lcs_define(w->index, *node, &def);
}

static int __init lcs_external(struct lcs_walk *w, const struct lcs_path *name, u8 type, u8 argc)
{
	struct lcs_index *index = w->index;
	u32 scope = w->frames[w->open].scope;
	u32 at;
	int ret;

	if (!name->count)
		return -EINVAL;

	if (w->second) {
		/* The first walk read the same one, unless it is ignored (see below). */
		if (lcs_start(index, name, scope) == LCS_NONE)
			return 0;
		at = lcs_exact(index, name, scope);
		return at != LCS_NONE && index->nodes[at].external ? 0 : -EINVAL;
	}

	ret = lcs_make(index, name, scope, &at);
	if (ret)
		return ret;
	/* iasl writes some above the root: they name nothing. The first of a path counts. */
	if (at == LCS_NONE || index->nodes[at].external)
		return 0;
	index->nodes[at].external = true;
	index->nodes[at].ext_type = type;
	index->nodes[at].ext_argc = argc;
	return 0;
}

/* The object at @node is one the interpreter makes itself: the root, or one right below it. */
static bool __init lcs_is_made(const struct lcs_index *index, u32 node)
{
	const struct lcs_node *at = &index->nodes[node];

	return node == LCS_ROOT || (at->depth == 1 && lcs_root_object(at->seg) >= 0);
}

/* By this statement the walk has read a definition of the path of @node. */
static bool __init lcs_is_read(const struct lcs_walk *w, u32 node)
{
	const struct lcs_node *at = &w->index->nodes[node];

	/* The second walk has read the first one once it looks for a further one. */
	return at->def.kind && !(w->second && at->again == node);
}

/*
 * The Scope of @name found no object that is surely at @node, so the interpreter searches for
 * it upward, and may put what the body declares below an object there. Nothing below such a
 * one is sure then; -EINVAL where this is no mere possibility.
 */
static int __init lcs_search_scope(struct lcs_walk *w, const struct lcs_path *name, u32 scope,
				   u32 node)
{
	struct lcs_index *index = w->index;
	u32 at;

	if (lcs_predefined(index, name, scope) >= 0)
		return -EINVAL;
	while (scope != LCS_ROOT) {
		scope = index->nodes[scope].parent;
		at = lcs_exact(index, name, scope);
		if (at == LCS_NONE || !index->nodes[at].def.kind)
			continue;
		if (!lcs_is_read(w, node))
			return -EINVAL;
		index->nodes[at].doubtful = true;
	}
	return 0;
}

/*
 * Opens what @name means for a Scope. @sure: the interpreter has it by now; else it may skip
 * the body.
 */
static int __init lcs_open_scope(struct lcs_walk *w, const struct lcs_path *name, u32 *node,
				 bool *sure)
{
	struct lcs_index *index = w->index;
	u32 scope = w->frames[w->open].scope;
	int ret = 0;

	if (w->second)
		*node = lcs_exact(index, name, scope);
	else
		ret = lcs_make(index, name, scope, node);
	if (ret)
		return ret;
	if (*node == LCS_NONE)
		return -EINVAL;

	*sure = lcs_is_made(index, *node) ||
		(lcs_is_read(w, *node) && !index->nodes[*node].def.conditional);
	if (w->second && !*sure && lcs_searched(name))
		return lcs_search_scope(w, name, scope, *node);
	return 0;
}

/* From here on the statements are those up to @end. */
static int __init lcs_open_frame(struct lcs_walk *w, u32 end, u32 scope, bool conditional,
				 bool is_if)
{
	if (w->open == LCS_MAX_CONTAINERS)
		return -E2BIG;
	w->open++;
	w->frames[w->open] = (struct lcs_frame){
		.end = end,
		.scope = scope,
		.conditional = conditional,
		.is_if = is_if,
	};
	w->rd.end = end;
	return 0;
}

/* Scope, Device, Processor, PowerResource and ThermalZone: the body is read next. */
static int __init lcs_container(struct lcs_walk *w, u16 code, u32 start)
{
	struct lcs_reader *rd = &w->rd;
	enum lcs_kind kind = 0;
	struct lcs_path name;
	u32 end, node, extra = 0;
	bool sure;
	int ret;

	if (lcs_package(rd, code, &end))
		return -EINVAL;
	rd->end = end;
	if (lcs_read_name(rd, &name))
		return -EINVAL;

	switch (code) {
	case LCS_OP_DEVICE:
		kind = LCS_DEVICE;
		break;
	case LCS_OP_PROCESSOR:
		kind = LCS_PROCESSOR;
		extra = 6;
		break;
	case LCS_OP_POWER_RESOURCE:
		kind = LCS_POWER_RESOURCE;
		extra = 3;
		break;
	case LCS_OP_THERMAL_ZONE:
		kind = LCS_THERMAL_ZONE;
		break;
	}
	if (lcs_skip(rd, extra))
		return -EINVAL;

	if (kind) {
		ret = lcs_declare(w, kind, &name, start, end, 0, &node);
		/* The interpreter skips one whose path is taken, with its body. */
		sure = !ret && !lcs_is_made(w->index, node) &&
		       w->index->nodes[node].def.table == w->table &&
		       w->index->nodes[node].def.start == start;
	} else {
		ret = lcs_open_scope(w, &name, &node, &sure);
	}
	if (ret)
		return ret;
	return lcs_open_frame(w, end, node, w->frames[w->open].conditional || !sure, false);
}

/* A method is declared; its body is never read. */
static int __init lcs_method(struct lcs_walk *w, u32 start)
{
	struct lcs_reader *rd = &w->rd;
	u32 outer = rd->end;
	struct lcs_path name;
	u32 end, node;
	u8 flags;
	int ret;

	if (lcs_package(rd, LCS_OP_METHOD, &end))
		return -EINVAL;
	rd->end = end;
	if (lcs_read_name(rd, &name) || lcs_byte(rd, &flags))
		return -EINVAL;
	ret = lcs_declare(w, LCS_METHOD, &name, start, end, flags & 0x07, &node);
	rd->pos = end;
	rd->end = outer;
	return ret;
}

/* If and While: what they hold is conditional. The body is read next. */
static int __init lcs_condition(struct lcs_walk *w, u16 code)
{
	struct lcs_reader *rd = &w->rd;
	u32 scope = w->frames[w->open].scope;
	u32 end;
	int ret;

	if (lcs_package(rd, code, &end))
		return -EINVAL;
	rd->end = end;
	ret = lcs_skip_term(w->index, rd, LCS_TERM, scope, 1, w->second);
	if (ret)
		return ret;
	return lcs_open_frame(w, end, scope, true, code == LCS_OP_IF);
}

/* Field, IndexField and BankField: every unit has the span of the whole. */
static int __init lcs_field(struct lcs_walk *w, u16 code, u32 start)
{
	struct lcs_reader *rd = &w->rd;
	struct lcs_units units = { };
	u32 outer = rd->end;
	enum lcs_kind kind;
	struct lcs_path name;
	struct lcs_unit unit;
	u32 end, node;
	u8 flags;
	int ret;

	if (lcs_package(rd, code, &end))
		return -EINVAL;
	rd->end = end;
	if (lcs_read_name(rd, &name))
		return -EINVAL;
	if (code != LCS_OP_FIELD && lcs_read_name(rd, &name))
		return -EINVAL;
	if (code == LCS_OP_BANK_FIELD) {
		ret = lcs_skip_term(w->index, rd, LCS_TERM, w->frames[w->open].scope, 1,
				    w->second);
		if (ret)
			return ret;
	}
	if (lcs_byte(rd, &flags))
		return -EINVAL;

	kind = code == LCS_OP_FIELD ? LCS_FIELD :
	       code == LCS_OP_INDEX_FIELD ? LCS_INDEX_FIELD : LCS_BANK_FIELD;
	units.access = flags & 0x0f;
	while ((ret = lcs_next_unit(rd, &units, &unit)) > 0) {
		cond_resched();
		ret = lcs_declare(w, kind, &unit.name, start, end, 0, &node);
		if (ret)
			return ret;
	}
	rd->end = outer;
	return ret;
}

/* The declarations without a body: what they declare (0 for an External) and their operands. */
static const char * __init lcs_declares(u16 code, enum lcs_kind *kind)
{
	*kind = 0;
	switch (code) {
	case LCS_OP_EXTERNAL:
		return "nbb";
	case LCS_OP_ALIAS:
		*kind = LCS_ALIAS;
		return "rn";
	case LCS_OP_NAME:
		*kind = LCS_NAME;
		return "nD";
	case LCS_OP_MUTEX:
		*kind = LCS_MUTEX;
		return "nb";
	case LCS_OP_EVENT:
		*kind = LCS_EVENT;
		return "n";
	case LCS_OP_REGION:
		*kind = LCS_REGION;
		return "nbTT";
	case LCS_OP_DATA_REGION:
		*kind = LCS_DATA_REGION;
		return "nTTT";
	case LCS_OP_CREATE_BIT:
	case LCS_OP_CREATE_BYTE:
	case LCS_OP_CREATE_WORD:
	case LCS_OP_CREATE_DWORD:
	case LCS_OP_CREATE_QWORD:
		*kind = LCS_BUFFER_FIELD;
		return "TTn";
	case LCS_OP_CREATE_FIELD:
		*kind = LCS_BUFFER_FIELD;
		return "TTTn";
	default:
		return NULL;
	}
}

static int __init lcs_declaration(struct lcs_walk *w, u16 code, enum lcs_kind kind,
				  const char *operands, u32 start)
{
	struct lcs_reader *rd = &w->rd;
	struct lcs_path declared = { }, name;
	u8 bytes[2] = { };
	unsigned int nbytes = 0;
	u32 node;
	int ret;

	if (lcs_skip(rd, lcs_opcode_len(code)))
		return -EINVAL;
	for (; *operands; operands++) {
		switch (*operands) {
		case LCS_DECLARED:
			ret = lcs_read_name(rd, &declared);
			break;
		case LCS_REFERENCE:
			ret = lcs_read_name(rd, &name);
			break;
		case LCS_BYTE:
			ret = lcs_byte(rd, &bytes[nbytes++]);
			break;
		default:
			ret = lcs_skip_term(w->index, rd, *operands, w->frames[w->open].scope, 1,
					    w->second);
		}
		if (ret)
			return ret;
	}
	if (!kind)
		return lcs_external(w, &declared, bytes[0], bytes[1]);
	return lcs_declare(w, kind, &declared, start, rd->pos, 0, &node);
}

static int __init lcs_statement(struct lcs_walk *w)
{
	struct lcs_reader *rd = &w->rd;
	u16 code = lcs_opcode(rd);
	u32 start = rd->pos;
	const char *operands;
	enum lcs_kind kind;

	switch (code) {
	case LCS_OP_SCOPE:
	case LCS_OP_DEVICE:
	case LCS_OP_PROCESSOR:
	case LCS_OP_POWER_RESOURCE:
	case LCS_OP_THERMAL_ZONE:
		return lcs_container(w, code, start);
	case LCS_OP_METHOD:
		return lcs_method(w, start);
	case LCS_OP_IF:
	case LCS_OP_WHILE:
		return lcs_condition(w, code);
	case LCS_OP_FIELD:
	case LCS_OP_INDEX_FIELD:
	case LCS_OP_BANK_FIELD:
		return lcs_field(w, code, start);
	}

	operands = lcs_declares(code, &kind);
	if (operands)
		return lcs_declaration(w, code, kind, operands, start);

	/*
	 * An expression. A local or an argument alone is none; in the first walk it may be the
	 * argument of a call that is not known as one yet.
	 */
	if (w->second && code >= LCS_OP_LOCAL0 && code <= LCS_OP_ARG6)
		return -EINVAL;
	return lcs_skip_term(w->index, rd, LCS_TERM, w->frames[w->open].scope, 0, w->second);
}

/* The end of a container; an Else right after its If is opened. */
static int __init lcs_close_frame(struct lcs_walk *w)
{
	bool was_if = w->frames[w->open].is_if;
	u32 end;

	w->open--;
	w->rd.end = w->frames[w->open].end;
	if (!was_if || lcs_opcode(&w->rd) != LCS_OP_ELSE)
		return 0;
	if (lcs_package(&w->rd, LCS_OP_ELSE, &end))
		return -EINVAL;
	return lcs_open_frame(w, end, w->frames[w->open].scope, true, false);
}

static int __init lcs_walk_table(struct lcs_walk *w, const struct lcs_table *table)
{
	int ret;

	w->rd = (struct lcs_reader){
		.bytes = table->bytes,
		.pos = sizeof(struct acpi_table_header),
		.end = table->length,
	};
	w->open = 0;
	w->frames[0] = (struct lcs_frame){ .end = table->length, .scope = LCS_ROOT };

	for (;;) {
		cond_resched();
		if (!lcs_at_end(&w->rd))
			ret = lcs_statement(w);
		else if (w->open)
			ret = lcs_close_frame(w);
		else
			return 0;
		if (ret)
			return ret;
	}
}

static int __init lcs_walk_tables(struct lcs_index *index)
{
	struct lcs_walk *w __free(kfree) = kzalloc(sizeof(*w), GFP_KERNEL);
	u32 declared = 0;
	unsigned int i;
	int ret;

	if (!w)
		return -ENOMEM;

	w->index = index;
	for (;;) {
		w->declared = 0;
		for (i = 0; i < index->ntables; i++) {
			w->table = i;
			ret = lcs_walk_table(w, &index->tables[i]);
			if (ret)
				return ret;
		}
		if (w->second)
			return w->declared == declared ? 0 : -EINVAL;
		declared = w->declared;
		w->second = true;
	}
}

/* ---- the tables ---- */

/* Adds table @instance of @signature; -ENOENT when there is none. */
static int __init lcs_get_table(struct lcs_index *index, char *signature, u32 instance)
{
	struct acpi_table_header *header;
	struct lcs_table *table;
	acpi_status status;

	status = acpi_get_table(signature, instance, &header);
	if (status == AE_NOT_FOUND)
		return -ENOENT;
	if (ACPI_FAILURE(status))
		return -EINVAL;
	if (index->ntables == LCS_MAX_TABLES) {
		acpi_put_table(header);
		return -E2BIG;
	}
	table = &index->tables[index->ntables++];
	table->header = header;
	table->bytes = (const u8 *)header;
	table->length = header->length;
	return table->length < sizeof(*header) ? -EINVAL : 0;
}

/* The interpreter loads these too, and they are not read here: -EINVAL if there is one. */
static int __init lcs_no_table(char *signature)
{
	struct acpi_table_header *header;
	acpi_status status;

	status = acpi_get_table(signature, 1, &header);
	if (status == AE_NOT_FOUND)
		return 0;
	if (ACPI_SUCCESS(status))
		acpi_put_table(header);
	return -EINVAL;
}

static int __init lcs_get_tables(struct lcs_index *index)
{
	int dsdt, ret;
	u32 i;

	dsdt = lcs_get_table(index, "DSDT", 1);
	if (dsdt && dsdt != -ENOENT)
		return dsdt;
	for (i = 1; !(ret = lcs_get_table(index, "SSDT", i)); i++)
		;
	if (ret != -ENOENT)
		return ret;
	if (dsdt || lcs_no_table("PSDT") || lcs_no_table("OSDT"))
		return -EINVAL;
	return 0;
}

static int __init lcs_alloc_tree(struct lcs_index *index)
{
	u64 bytes = 0;
	unsigned int i;
	u32 buckets;

	/* Every node but the root has a segment of its own in the tables, four bytes long. */
	for (i = 0; i < index->ntables; i++)
		bytes += index->tables[i].length;
	index->capacity = min_t(u64, LCS_MAX_NODES, 1 + bytes / 4);
	buckets = roundup_pow_of_two(index->capacity);

	index->nodes = kvcalloc(index->capacity, sizeof(*index->nodes), GFP_KERNEL);
	index->buckets = kvcalloc(buckets, sizeof(*index->buckets), GFP_KERNEL);
	if (!index->nodes || !index->buckets)
		return -ENOMEM;
	index->mask = buckets - 1;
	index->nnodes = 1;
	get_random_bytes(&index->key, sizeof(index->key));
	return 0;
}

static void __init lcs_index_close(struct lcs_index *index)
{
	while (index->ntables)
		acpi_put_table(index->tables[--index->ntables].header);
	kvfree(index->buckets);
	kvfree(index->nodes);
	kfree(index);
}

/*
 * Reads every table. Tables that cannot be read still give an index, with its fault; only a
 * lack of memory gives an error. The tables stay mapped until lcs_index_close().
 */
static struct lcs_index * __init lcs_index_open(void)
{
	struct lcs_index *index = kzalloc(sizeof(*index), GFP_KERNEL);
	int ret;

	if (!index)
		return ERR_PTR(-ENOMEM);

	ret = lcs_get_tables(index);
	if (!ret)
		ret = lcs_alloc_tree(index);
	if (!ret)
		ret = lcs_walk_tables(index);
	if (ret == -ENOMEM) {
		lcs_index_close(index);
		return ERR_PTR(ret);
	}
	index->fault = ret;
	return index;
}

/* ---- the records ---- */

/*
 * The digest of an object is the first LCS_RAW_LEN bytes of SHA-256 ("lc-raw\0" and its
 * record), as raw.rs lists them.
 */
#define LCS_RAW_LEN	16

static void __init lcs_record(struct sha256_ctx *ctx, u8 tag)
{
	sha256_init(ctx);
	sha256_update(ctx, (const u8 *)"lc-raw", 7);
	sha256_update(ctx, &tag, 1);
}

static bool __init lcs_record_is(struct sha256_ctx *ctx, const u8 *raw)
{
	u8 digest[SHA256_DIGEST_SIZE];

	sha256_final(ctx, digest);
	return !memcmp(digest, raw, LCS_RAW_LEN);
}

/* Reads the bytes of a definition. */
static struct lcs_reader __init lcs_reader_of(const struct lcs_index *index,
					      const struct lcs_def *def)
{
	return (struct lcs_reader){
		.bytes = index->tables[def->table].bytes,
		.pos = def->start,
		.end = def->end,
	};
}

/* A method or a Name: its length and its bytes. */
static bool __init lcs_bytes_are(const struct lcs_index *index, const struct lcs_def *def,
				 u8 tag, const u8 *raw)
{
	u32 length = def->end - def->start;
	struct sha256_ctx ctx;
	u8 le[4];

	lcs_record(&ctx, tag);
	put_unaligned_le32(length, le);
	sha256_update(&ctx, le, sizeof(le));
	sha256_update(&ctx, index->tables[def->table].bytes + def->start, length);
	return lcs_record_is(&ctx, raw);
}

/* @one is read before @other: in an earlier table, or further up in the same one. */
static bool __init lcs_is_before(const struct lcs_def *one, const struct lcs_def *other)
{
	return one->table < other->table ||
	       (one->table == other->table && one->start < other->start);
}

/* A mutex: the low four bits of its last byte, the sync level. */
static bool __init lcs_mutex_is(const struct lcs_index *index, const struct lcs_def *def,
				const u8 *raw)
{
	u8 level = index->tables[def->table].bytes[def->end - 1] & 0x0f;
	struct sha256_ctx ctx;

	lcs_record(&ctx, 'X');
	sha256_update(&ctx, &level, 1);
	return lcs_record_is(&ctx, raw);
}

/*
 * A field unit of a region: the region's path, and where and how the unit is read. The
 * interpreter binds the unit to its region when it comes to the Field, to the nearest one there is
 * by then. The nearest one of all is that one only if it was declared before.
 */
static bool __init lcs_field_is(const struct lcs_index *index, u32 node, const u8 *raw)
{
	const struct lcs_node *field = &index->nodes[node];
	struct lcs_reader rd = lcs_reader_of(index, &field->def);
	struct lcs_path region_name;
	struct lcs_units units = { };
	struct lcs_unit unit;
	struct sha256_ctx ctx;
	__le32 path[LCS_MAX_PATH];
	u8 flags, depth, tail[12];
	unsigned int i;
	u32 end, at;

	if (lcs_package(&rd, LCS_OP_FIELD, &end) || lcs_read_name(&rd, &region_name) ||
	    lcs_byte(&rd, &flags))
		return false;
	units.access = flags & 0x0f;
	do {
		if (lcs_next_unit(&rd, &units, &unit) <= 0)
			return false;
	} while (lcs_seg(&unit.name, 0) != field->seg);

	at = lcs_resolve(index, &region_name, field->parent, false);
	if (at == LCS_NONE || !lcs_is_before(&index->nodes[at].def, &field->def))
		return false;
	depth = index->nodes[at].depth;
	for (i = depth; i; i--) {
		path[i - 1] = cpu_to_le32(index->nodes[at].seg);
		at = index->nodes[at].parent;
	}

	put_unaligned_le32(unit.offset, tail);
	put_unaligned_le32(unit.bits, tail + 4);
	tail[8] = unit.access;
	tail[9] = unit.attrib;
	tail[10] = flags >> 4 & 1;	/* lock */
	tail[11] = flags >> 5 & 3;	/* update rule */

	lcs_record(&ctx, 'F');
	sha256_update(&ctx, &depth, 1);
	sha256_update(&ctx, (const u8 *)path, depth * 4);
	sha256_update(&ctx, tail, sizeof(tail));
	return lcs_record_is(&ctx, raw);
}

/* The integer constant here; false for anything else. Ones depends on the tables' revision. */
static bool __init lcs_constant(struct lcs_reader *rd, u64 *value)
{
	u16 code = lcs_opcode(rd);
	u32 length = lcs_integer_len(code);
	const u8 *at = rd->bytes + rd->pos + 1;

	if (lcs_at_end(rd) || !length || code == LCS_OP_ONES || lcs_skip(rd, length))
		return false;
	switch (code) {
	case LCS_OP_BYTE:
		*value = *at;
		break;
	case LCS_OP_WORD:
		*value = get_unaligned_le16(at);
		break;
	case LCS_OP_DWORD:
		*value = get_unaligned_le32(at);
		break;
	case LCS_OP_QWORD:
		*value = get_unaligned_le64(at);
		break;
	default:
		*value = code;
	}
	return true;
}

/* The SystemMemory addresses that are the same on every machine: the chipset's and the EC's. */
#define LCS_FIXED_FIRST	0xfe000000ULL
#define LCS_FIXED_LAST	0xfeffffffULL

/*
 * A region: its space, offset and length. A constant is recorded with its value, but for a
 * memory address outside the fixed ones, which the firmware gives per machine.
 */
static bool __init lcs_region_is(const struct lcs_index *index, u32 node, const u8 *raw)
{
	const struct lcs_node *region = &index->nodes[node];
	struct lcs_reader rd = lcs_reader_of(index, &region->def);
	struct sha256_ctx ctx;
	struct lcs_path name;
	u8 space, extent[9];
	u64 value;
	int i;

	if (lcs_skip(&rd, 2) || lcs_read_name(&rd, &name) || lcs_byte(&rd, &space))
		return false;
	lcs_record(&ctx, 'R');
	sha256_update(&ctx, &space, 1);
	for (i = 0; i < 2; i++) {
		if (!lcs_constant(&rd, &value)) {
			if (lcs_skip_term(index, &rd, LCS_TERM, region->parent, 1, true))
				return false;
			sha256_update(&ctx, (const u8 *)"D", 1);
		} else if (!i && space == ACPI_ADR_SPACE_SYSTEM_MEMORY &&
			   (value < LCS_FIXED_FIRST || value > LCS_FIXED_LAST)) {
			sha256_update(&ctx, (const u8 *)"M", 1);
		} else {
			extent[0] = 'E';
			put_unaligned_le64(value, extent + 1);
			sha256_update(&ctx, extent, sizeof(extent));
		}
	}
	return lcs_record_is(&ctx, raw);
}

/* ---- the check ---- */

/*
 * What is below @node may be other objects than those read there (lcs_search_scope()). It is
 * enough to ask this of the _WDG and of every object of a manifest: the handler is beside the
 * _WDG, and each scope a name is searched from is the handler or has another of the objects.
 */
static bool __init lcs_is_doubtful(const struct lcs_index *index, u32 node)
{
	for (; node != LCS_ROOT; node = index->nodes[node].parent) {
		if (index->nodes[node].doubtful)
			return true;
	}
	return false;
}

/* @node has one definition, which no condition can take away. */
static bool __init lcs_is_sure(const struct lcs_index *index, u32 node)
{
	return node != LCS_NONE && index->nodes[node].def.kind && !index->nodes[node].next &&
	       !index->nodes[node].def.conditional &&
	       !lcs_is_doubtful(index, index->nodes[node].parent);
}

/* @node is surely defined, is of the kind @kind (enum lcs_ref_kind) and has the digest @raw. */
static bool __init lcs_object_is(const struct lcs_index *index, u32 node, u8 kind, const u8 *raw)
{
	const struct lcs_def *def;

	if (!lcs_is_sure(index, node))
		return false;
	def = &index->nodes[node].def;
	switch (kind) {
	case LCS_REF_METHOD:
		return def->kind == LCS_METHOD && lcs_bytes_are(index, def, 'M', raw);
	case LCS_REF_NAME:
		return def->kind == LCS_NAME && lcs_bytes_are(index, def, 'N', raw);
	case LCS_REF_MUTEX:
		return def->kind == LCS_MUTEX && lcs_mutex_is(index, def, raw);
	case LCS_REF_FIELD:
		return def->kind == LCS_FIELD && lcs_field_is(index, node, raw);
	case LCS_REF_REGION:
		return def->kind == LCS_REGION && lcs_region_is(index, node, raw);
	default:
		return false;
	}
}

/* The most segments of a name in a manifest. */
#define LCS_TEXT_SEGS	16

/* A name of a manifest, written as ASL does: '\' or '^'s, then segments with dots between. */
static bool __init lcs_parse_name(const char *text, struct lcs_path *name,
				  u8 segs[LCS_TEXT_SEGS * 4])
{
	*name = (struct lcs_path){ .segs = segs };
	if (*text == '\\') {
		name->root = true;
		text++;
	}
	for (; !name->root && *text == '^'; text++)
		name->parents++;
	for (;;) {
		if (name->count == LCS_TEXT_SEGS || strnlen(text, 4) < 4 ||
		    !lcs_is_seg((const u8 *)text))
			return false;
		memcpy(segs + 4 * name->count++, text, 4);
		text += 4;
		if (!*text)
			return true;
		if (*text++ != '.')
			return false;
	}
}

/* The node at the absolute path @text, or LCS_NONE. */
static u32 __init lcs_at_path(const struct lcs_index *index, const char *text)
{
	u8 segs[LCS_TEXT_SEGS * 4];
	struct lcs_path name;

	if (!lcs_parse_name(text, &name, segs) || !name.root)
		return LCS_NONE;
	return lcs_exact(index, &name, LCS_ROOT);
}

/* The object @seg of the device @device, or LCS_NONE. */
static u32 __init lcs_below(const struct lcs_index *index, u32 device, const char *seg)
{
	return device == LCS_NONE ? LCS_NONE :
	       lcs_child(index, device, get_unaligned_le32(seg));
}

/* How often the four bytes of @seg are in @bytes, at any offset. */
static u32 __init lcs_mentions(const u8 *bytes, u32 length, const char *seg)
{
	u32 i, count = 0;

	for (i = 0; i + 4 <= length; i++) {
		if (!(i & 0xffff))
			cond_resched();
		count += !memcmp(bytes + i, seg, 4);
	}
	return count;
}

static u32 __init lcs_mentions_in_tables(const struct lcs_index *index, const char *seg)
{
	const u32 header = sizeof(struct acpi_table_header);
	unsigned int i;
	u32 count = 0;

	for (i = 0; i < index->ntables; i++)
		count += lcs_mentions(index->tables[i].bytes + header,
				      index->tables[i].length - header, seg);
	return count;
}

/* One record of a _WDG buffer. */
struct lcs_wdg_record {
	guid_t guid;
	char objid[2];
	u8 instances;
	u8 flags;
} __packed;

/* A method GUID and nothing else: no event, no enabling call, no input as a string. */
#define LCS_WDG_METHOD_FLAGS	0x02

/*
 * The bytes of the constant buffer that the Name @node holds, if it is one of whole records.
 * The interpreter makes it as long as the larger of its size and its bytes, filled with
 * zeros. Nothing looks for the GUID of a record of zeros, so those are not given.
 */
static bool __init lcs_wdg_bytes(const struct lcs_index *index, u32 node, struct lcs_reader *rd)
{
	struct lcs_path name;
	u64 size;
	u32 end;

	*rd = lcs_reader_of(index, &index->nodes[node].def);
	if (lcs_skip(rd, 1) || lcs_read_name(rd, &name) || lcs_opcode(rd) != LCS_OP_BUFFER ||
	    lcs_package(rd, LCS_OP_BUFFER, &end))
		return false;
	rd->end = end;
	if (!lcs_constant(rd, &size))
		return false;
	size = max_t(u64, size, rd->end - rd->pos);
	return size <= LCS_MAX_WDG && !((u32)size % sizeof(struct lcs_wdg_record));
}

/* The records of one GUID. */
struct lcs_found {
	u32 count;
	bool placed;	/* all on the device, with the object id */
	bool right;	/* and they call a method, with at least one instance */
};

/* Adds to @found the records of @guid in the _WDG buffer @node of the device @owner. */
static void __init lcs_find_guid(const struct lcs_index *index, u32 node, u32 owner, u32 device,
				 const guid_t *guid, const char *objid, struct lcs_found *found)
{
	struct lcs_wdg_record record;
	struct lcs_reader rd;
	u32 length;

	if (!lcs_wdg_bytes(index, node, &rd))
		return;
	for (; !lcs_at_end(&rd); rd.pos += length) {
		length = min_t(u32, sizeof(record), rd.end - rd.pos);
		memset(&record, 0, sizeof(record));
		memcpy(&record, rd.bytes + rd.pos, length);
		if (!guid_equal(&record.guid, guid))
			continue;
		found->count++;
		if (owner != device || memcmp(record.objid, objid, sizeof(record.objid)))
			found->placed = false;
		if (!found->placed || record.flags != LCS_WDG_METHOD_FLAGS || !record.instances)
			found->right = false;
	}
}

static bool __init lcs_is_wdg(const struct lcs_index *index, u32 node)
{
	return index->nodes[node].def.kind && index->nodes[node].seg == get_unaligned_le32("_WDG");
}

/*
 * The WMI mapping can be read from the tables. Every _WDG is a constant buffer or a method,
 * defined once and unconditionally, and no code names one: the four bytes are nowhere else.
 * For LCS_WDG_STATIC none is a method. For LCS_WDG_METHOD one is, on the manifest's device
 * and with its digest, and each buffer it may return is a constant Name there that only this
 * method names.
 */
static bool __init lcs_wdg_known(const struct lcs_index *index, const struct lcs_manifest *m,
				 u32 device)
{
	u32 node, method = LCS_NONE, defined = 0, methods = 0;
	const struct lcs_def *def;
	struct lcs_reader rd;
	unsigned int i;

	for (node = 0; node < index->nnodes; node++) {
		if (!lcs_is_wdg(index, node))
			continue;
		defined++;
		if (!lcs_is_sure(index, node))
			return false;
		switch (index->nodes[node].def.kind) {
		case LCS_METHOD:
			methods++;
			method = node;
			break;
		case LCS_NAME:
			if (!lcs_wdg_bytes(index, node, &rd))
				return false;
			break;
		default:
			return false;
		}
	}
	if (lcs_mentions_in_tables(index, "_WDG") != defined)
		return false;

	if (m->wdg_kind == LCS_WDG_STATIC)
		return !methods;
	if (methods != 1 || index->nodes[method].parent != device || !m->nbuffers ||
	    !lcs_object_is(index, method, LCS_REF_METHOD, m->wdg_raw))
		return false;

	def = &index->nodes[method].def;
	for (i = 0; i < m->nbuffers; i++) {
		const char *seg = m->wdg_buffers[i];
		u32 uses = lcs_mentions(index->tables[def->table].bytes + def->start,
					def->end - def->start, seg);

		node = lcs_below(index, device, seg);
		if (!lcs_is_sure(index, node) || index->nodes[node].def.kind != LCS_NAME ||
		    !lcs_wdg_bytes(index, node, &rd) ||
		    lcs_mentions_in_tables(index, seg) != 1 + uses)
			return false;
	}
	return true;
}

/*
 * The records of a GUID in every list the kernel may have read: the static buffers, with each
 * buffer of the method in turn. @min and @max are the fewest and the most in one list.
 */
struct lcs_lists {
	u32 min, max;
	bool placed, right;
};

static struct lcs_lists __init lcs_find_lists(const struct lcs_index *index,
					      const struct lcs_manifest *m, u32 device,
					      const char *guid_text, const char *objid)
{
	struct lcs_found fixed = { .placed = true, .right = true };
	struct lcs_lists lists = { .min = U32_MAX, .placed = true, .right = true };
	unsigned int i, n = m->wdg_kind == LCS_WDG_METHOD ? m->nbuffers : 1;
	guid_t guid;
	u32 node;

	if (guid_parse(guid_text, &guid))
		return (struct lcs_lists){ };

	for (node = 0; node < index->nnodes; node++) {
		if (lcs_is_wdg(index, node) && index->nodes[node].def.kind == LCS_NAME)
			lcs_find_guid(index, node, index->nodes[node].parent, device, &guid,
				      objid, &fixed);
	}
	for (i = 0; i < n; i++) {
		struct lcs_found found = fixed;

		if (m->wdg_kind == LCS_WDG_METHOD)
			lcs_find_guid(index, lcs_below(index, device, m->wdg_buffers[i]), device,
				      device, &guid, objid, &found);
		lists.min = min(lists.min, found.count);
		lists.max = max(lists.max, found.count);
		lists.placed &= found.placed;
		lists.right &= found.right;
	}
	return lists;
}

/* The name of @ref means its path, and what is there is the reviewed object. */
static bool __init lcs_ref_is(const struct lcs_index *index, const struct lcs_ref *ref)
{
	u32 scope = lcs_at_path(index, ref->scope);
	u32 path = lcs_at_path(index, ref->path);
	u8 segs[LCS_TEXT_SEGS * 4];
	struct lcs_path name;

	if (scope == LCS_NONE || path == LCS_NONE || !lcs_parse_name(ref->name, &name, segs))
		return false;
	return lcs_resolve(index, &name, scope, false) == path &&
	       lcs_object_is(index, path, ref->kind, ref->raw);
}

/*
 * The mainline driver can show the fans of this firmware: it declares the Fan Test Data, and
 * not as the manifest says that driver cannot use it.
 */
static bool __init lcs_mainline_fans(const struct lcs_index *index, const struct lcs_manifest *m,
				     u32 device)
{
	const struct lcs_ftd *ftd = m->ftd_unusable;
	struct lcs_lists lists;
	char handler[4];

	if (m->iface != LCS_IFACE_OTHER)
		return false;
	lists = lcs_find_lists(index, m, device, LCS_FAN_TEST_GUID,
			       ftd ? ftd->objid : m->objid);
	if (!lists.max)
		return false;
	if (!ftd || !lists.placed)
		return true;
	memcpy(handler, "WQ", 2);
	memcpy(handler + 2, ftd->objid, 2);
	return !lcs_object_is(index, lcs_below(index, device, handler), LCS_REF_METHOD,
			      ftd->handler_raw) ||
	       !lcs_object_is(index, lcs_below(index, device, ftd->data), LCS_REF_NAME,
			      ftd->data_raw);
}

/*
 * Whether the tables are those of @m: the first code that holds, in the order of enum
 * lcs_code, but for LCS_NOT_LIVE, which tables cannot tell. With LCS_OK, @channels gets the
 * bits of the channels to offer, else 0.
 */
static enum lcs_code __init lcs_check(const struct lcs_index *index, const struct lcs_manifest *m,
				      u32 *channels)
{
	const struct lcs_node *handler;
	struct lcs_lists lists;
	bool drop_fans;
	u32 device, at;
	unsigned int i;

	*channels = 0;
	if (index->fault)
		return index->fault == -E2BIG ? LCS_LIMIT : LCS_INCOMPLETE;

	device = lcs_at_path(index, m->wdg_device);
	if (!lcs_wdg_known(index, m, device))
		return LCS_WDG_DYNAMIC;
	lists = lcs_find_lists(index, m, device, lcs_guids[m->iface], m->objid);
	if (!lists.min)
		return LCS_NO_GUID;
	if (lists.max > 1)
		return LCS_DUP_GUID;
	if (!lists.right)
		return LCS_WDG_MAP;

	at = lcs_at_path(index, m->handler);
	if (at == LCS_NONE || !index->nodes[at].def.kind)
		return LCS_NO_HANDLER;
	handler = &index->nodes[at];
	if (handler->next || handler->def.conditional)
		return LCS_CONDITIONAL;
	if (handler->def.kind != LCS_METHOD)
		return LCS_NO_HANDLER;
	if (!lcs_bytes_are(index, &handler->def, 'M', m->handler_raw))
		return LCS_DIGEST;

	for (i = 0; i < m->nrefs; i++) {
		if (!lcs_ref_is(index, &m->refs[i]))
			return LCS_RESOLVE;
	}

	drop_fans = lcs_mainline_fans(index, m, device);
	for (i = 0; i < m->nch; i++) {
		if (!drop_fans || m->ch[i].type != LCS_FAN)
			*channels |= BIT(i);
	}
	return *channels ? LCS_OK : LCS_FANS_MAINLINE;
}
