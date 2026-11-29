// SPDX-License-Identifier: MPL-2.0

/*
 * Shared squashfs corpus machinery: TSV and manifest loading, two-step device
 * matching, one mount per image, and per-case observation comparison.
 *
 * stdout is reserved for the group translation unit. This file reports a
 * configuration failure with a negative return value and leaves the message to
 * the caller's CHECK(); a case failure is described in runner->detail.
 */

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#include "sqfs_common.h"

/* ---------------------------------------------------------------- sha-256 */

struct sha256_ctx {
	uint32_t state[8];
	uint64_t bits;
	unsigned char buf[64];
	size_t used;
};

static const uint32_t SHA256_K[64] = {
	0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1,
	0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
	0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
	0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
	0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
	0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
	0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
	0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
	0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
	0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
	0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
};

static uint32_t ror32(uint32_t value, unsigned int shift)
{
	return (value >> shift) | (value << (32 - shift));
}

static void sha256_block(struct sha256_ctx *ctx, const unsigned char *block)
{
	uint32_t words[64];
	uint32_t a, b, c, d, e, f, g, h;
	int i;

	for (i = 0; i < 16; i++)
		words[i] = ((uint32_t)block[i * 4] << 24) |
			   ((uint32_t)block[i * 4 + 1] << 16) |
			   ((uint32_t)block[i * 4 + 2] << 8) |
			   (uint32_t)block[i * 4 + 3];
	for (i = 16; i < 64; i++) {
		uint32_t s0 = ror32(words[i - 15], 7) ^
			      ror32(words[i - 15], 18) ^ (words[i - 15] >> 3);
		uint32_t s1 = ror32(words[i - 2], 17) ^
			      ror32(words[i - 2], 19) ^ (words[i - 2] >> 10);

		words[i] = words[i - 16] + s0 + words[i - 7] + s1;
	}

	a = ctx->state[0];
	b = ctx->state[1];
	c = ctx->state[2];
	d = ctx->state[3];
	e = ctx->state[4];
	f = ctx->state[5];
	g = ctx->state[6];
	h = ctx->state[7];
	for (i = 0; i < 64; i++) {
		uint32_t s1 = ror32(e, 6) ^ ror32(e, 11) ^ ror32(e, 25);
		uint32_t ch = (e & f) ^ (~e & g);
		uint32_t t1 = h + s1 + ch + SHA256_K[i] + words[i];
		uint32_t s0 = ror32(a, 2) ^ ror32(a, 13) ^ ror32(a, 22);
		uint32_t maj = (a & b) ^ (a & c) ^ (b & c);
		uint32_t t2 = s0 + maj;

		h = g;
		g = f;
		f = e;
		e = d + t1;
		d = c;
		c = b;
		b = a;
		a = t1 + t2;
	}
	ctx->state[0] += a;
	ctx->state[1] += b;
	ctx->state[2] += c;
	ctx->state[3] += d;
	ctx->state[4] += e;
	ctx->state[5] += f;
	ctx->state[6] += g;
	ctx->state[7] += h;
}

static void sha256_init(struct sha256_ctx *ctx)
{
	static const uint32_t init[8] = {
		0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
		0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
	};

	memcpy(ctx->state, init, sizeof(init));
	ctx->bits = 0;
	ctx->used = 0;
}

static void sha256_update(struct sha256_ctx *ctx, const void *data, size_t len)
{
	const unsigned char *cursor = data;

	ctx->bits += (uint64_t)len * 8;
	while (len > 0) {
		size_t take = sizeof(ctx->buf) - ctx->used;

		if (take > len)
			take = len;
		memcpy(ctx->buf + ctx->used, cursor, take);
		ctx->used += take;
		cursor += take;
		len -= take;
		if (ctx->used == sizeof(ctx->buf)) {
			sha256_block(ctx, ctx->buf);
			ctx->used = 0;
		}
	}
}

static void sha256_final(struct sha256_ctx *ctx, unsigned char out[32])
{
	uint64_t bits = ctx->bits;
	unsigned char pad = 0x80;
	unsigned char zero = 0;
	unsigned char length[8];
	int i;

	sha256_update(ctx, &pad, 1);
	while (ctx->used != 56)
		sha256_update(ctx, &zero, 1);
	for (i = 0; i < 8; i++)
		length[i] = (unsigned char)(bits >> (56 - i * 8));
	sha256_update(ctx, length, 8);
	for (i = 0; i < 8; i++) {
		out[i * 4] = (unsigned char)(ctx->state[i] >> 24);
		out[i * 4 + 1] = (unsigned char)(ctx->state[i] >> 16);
		out[i * 4 + 2] = (unsigned char)(ctx->state[i] >> 8);
		out[i * 4 + 3] = (unsigned char)ctx->state[i];
	}
}

void sqfs_sha256_hex(const void *data, size_t length,
		     char out[SQFS_SHA256_HEX_LEN])
{
	struct sha256_ctx ctx;
	unsigned char digest[32];
	int i;

	sha256_init(&ctx);
	sha256_update(&ctx, data, length);
	sha256_final(&ctx, digest);
	for (i = 0; i < 32; i++)
		snprintf(out + i * 2, 3, "%02x", digest[i]);
}

/* ------------------------------------------------------------- errno names */

static const struct {
	const char *name;
	int value;
} SQFS_ERRNOS[] = {
	{ "0", 0 },
	{ "EPERM", EPERM },
	{ "ENOENT", ENOENT },
	{ "EIO", EIO },
	{ "EACCES", EACCES },
	{ "EEXIST", EEXIST },
	{ "ENOTDIR", ENOTDIR },
	{ "EINVAL", EINVAL },
	{ "ENAMETOOLONG", ENAMETOOLONG },
	{ "ENOTEMPTY", ENOTEMPTY },
	{ "EROFS", EROFS },
	{ "ENXIO", ENXIO },
	{ "EOVERFLOW", EOVERFLOW },
};

const char *sqfs_errno_name(int error)
{
	size_t i;

	for (i = 0; i < sizeof(SQFS_ERRNOS) / sizeof(SQFS_ERRNOS[0]); i++) {
		if (SQFS_ERRNOS[i].value == error)
			return SQFS_ERRNOS[i].name;
	}
	return NULL;
}

int sqfs_errno_value(const char *name)
{
	size_t i;

	for (i = 0; i < sizeof(SQFS_ERRNOS) / sizeof(SQFS_ERRNOS[0]); i++) {
		if (strcmp(SQFS_ERRNOS[i].name, name) == 0)
			return SQFS_ERRNOS[i].value;
	}
	return -1;
}

/* -------------------------------------------------------------- utilities */

static int split_tabs(char *line, char **fields, size_t max_fields)
{
	size_t count = 0;
	char *cursor = line;

	while (count < max_fields) {
		fields[count++] = cursor;
		cursor = strchr(cursor, '\t');
		if (cursor == NULL)
			break;
		*cursor++ = '\0';
	}
	return (int)count;
}

static int copy_field(char *out, size_t length, const char *value)
{
	int written = snprintf(out, length, "%s", value);

	return written < 0 || (size_t)written >= length ? -1 : 0;
}

static int sqfs_join_child(char *out, size_t length, const char *dir,
			   const char *name)
{
	size_t used = strlen(dir);
	const char *separator = used > 0 && dir[used - 1] == '/' ? "" : "/";
	int written = snprintf(out, length, "%s%s%s", dir, separator, name);

	return written < 0 || (size_t)written >= length ? -1 : 0;
}

/*
 * A table error is fatal: it must never be reported as a kernel failure or a
 * case failure. The group translation unit's CHECK() uses the same convention.
 */
static void sqfs_fatal(const char *case_id, const char *reason)
	__attribute__((noreturn));
static void sqfs_fatal(const char *case_id, const char *reason)
{
	fprintf(stderr, "FATAL %s %s\n", case_id, reason);
	exit(EXIT_FAILURE);
}

/*
 * detail is a diagnostic string. The longest message pairs a 63-byte key with
 * two 127-byte observation values, so SQFS_DETAIL_LEN (512) is sufficient and
 * a truncated message would still name the case and the first difference.
 */
static void set_detail(struct sqfs_runner *runner, const char *format, ...)
{
	va_list ap;

	va_start(ap, format);
	vsnprintf(runner->detail, sizeof(runner->detail), format, ap);
	va_end(ap);
}

static int op_word_is(const char *op, const char *word)
{
	size_t length = strlen(word);

	return strncmp(op, word, length) == 0 &&
	       (op[length] == '\0' || op[length] == ':');
}

static void sqfs_free_tables(struct sqfs_runner *runner)
{
	free(runner->plan);
	free(runner->cases);
	free(runner->images);
	free(runner->expects);
	runner->plan = NULL;
	runner->cases = NULL;
	runner->images = NULL;
	runner->expects = NULL;
	runner->case_count = 0;
	runner->image_count = 0;
	runner->plan_count = 0;
	runner->expect_count = 0;
}

/* ----------------------------------------------------------------- loading */

static int sqfs_load_cases(struct sqfs_runner *runner, const char *path)
{
	struct sqfs_case *cases;
	FILE *file;
	char line[SQFS_MAX_LINE];
	size_t count = 0;

	file = fopen(path, "r");
	if (file == NULL)
		return -1;
	cases = calloc(SQFS_MAX_CASES, sizeof(*cases));
	if (cases == NULL) {
		fclose(file);
		errno = ENOMEM;
		return -1;
	}

	while (fgets(line, sizeof(line), file) != NULL) {
		char *fields[8];
		struct sqfs_case *entry;
		int nfields;

		line[strcspn(line, "\r\n")] = '\0';
		if (line[0] == '\0' || line[0] == '#')
			continue;
		if (count >= SQFS_MAX_CASES) {
			errno = EINVAL;
			goto fail;
		}
		nfields = split_tabs(line, fields, 8);
		if (nfields < 8) {
			errno = EINVAL;
			goto fail;
		}
		entry = &cases[count];
		if (copy_field(entry->id, sizeof(entry->id), fields[0]) != 0 ||
		    copy_field(entry->rows, sizeof(entry->rows), fields[1]) !=
			    0 ||
		    copy_field(entry->image_name, sizeof(entry->image_name),
			       fields[2]) != 0 ||
		    copy_field(entry->op, sizeof(entry->op), fields[3]) != 0 ||
		    copy_field(entry->expected_errno,
			       sizeof(entry->expected_errno), fields[4]) != 0 ||
		    copy_field(entry->expected_result,
			       sizeof(entry->expected_result),
			       fields[5]) != 0 ||
		    copy_field(entry->anchor, sizeof(entry->anchor),
			       fields[6]) != 0 ||
		    copy_field(entry->basis, sizeof(entry->basis), fields[7]) !=
			    0) {
			errno = EINVAL;
			goto fail;
		}
		count++;
	}

	fclose(file);
	runner->cases = cases;
	runner->case_count = count;
	return 0;

fail:
	fclose(file);
	free(cases);
	return -1;
}

static int sqfs_load_expects(struct sqfs_runner *runner, const char *path)
{
	struct sqfs_expect *expects;
	FILE *file;
	char line[SQFS_MAX_LINE];
	size_t count = 0;

	file = fopen(path, "r");
	if (file == NULL)
		return -1;
	expects = calloc(SQFS_MAX_EXPECTS, sizeof(*expects));
	if (expects == NULL) {
		fclose(file);
		errno = ENOMEM;
		return -1;
	}

	while (fgets(line, sizeof(line), file) != NULL) {
		char *fields[5];
		struct sqfs_expect *entry;
		int nfields;

		line[strcspn(line, "\r\n")] = '\0';
		if (line[0] == '\0' || line[0] == '#')
			continue;
		if (count >= SQFS_MAX_EXPECTS) {
			errno = EINVAL;
			goto fail;
		}
		nfields = split_tabs(line, fields, 5);
		if (nfields < 4) {
			errno = EINVAL;
			goto fail;
		}
		entry = &expects[count];
		if (copy_field(entry->case_id, sizeof(entry->case_id),
			       fields[0]) != 0 ||
		    copy_field(entry->key, sizeof(entry->key), fields[1]) !=
			    0 ||
		    copy_field(entry->cmp, sizeof(entry->cmp), fields[2]) !=
			    0 ||
		    copy_field(entry->value, sizeof(entry->value), fields[3]) !=
			    0 ||
		    (nfields >= 5 &&
		     copy_field(entry->note, sizeof(entry->note), fields[4]) !=
			     0)) {
			errno = EINVAL;
			goto fail;
		}
		count++;
	}

	fclose(file);
	runner->expects = expects;
	runner->expect_count = count;
	return 0;

fail:
	fclose(file);
	free(expects);
	return -1;
}

static int sqfs_load_images(struct sqfs_runner *runner, const char *path)
{
	struct sqfs_image *images;
	FILE *file;
	char line[SQFS_MAX_LINE];
	size_t count = 0;

	file = fopen(path, "r");
	if (file == NULL)
		return -1;
	images = calloc(SQFS_MAX_IMAGES, sizeof(*images));
	if (images == NULL) {
		fclose(file);
		errno = ENOMEM;
		return -1;
	}

	while (fgets(line, sizeof(line), file) != NULL) {
		char hash[SQFS_SHA256_HEX_LEN];
		char name[SQFS_IMAGE_NAME_LEN];
		struct sqfs_image *entry;
		long long size;
		size_t i;

		line[strcspn(line, "\r\n")] = '\0';
		if (line[0] == '\0' || line[0] == '#')
			continue;
		if (sscanf(line, "%64s %lld %127s", hash, &size, name) != 3 ||
		    strlen(hash) != 64 || size <= 0) {
			errno = EINVAL;
			goto fail;
		}
		if (count >= SQFS_MAX_IMAGES) {
			errno = EINVAL;
			goto fail;
		}
		for (i = 0; i < count; i++) {
			if (strcmp(images[i].name, name) == 0) {
				errno = EINVAL;
				goto fail;
			}
		}
		entry = &images[count];
		if (copy_field(entry->name, sizeof(entry->name), name) != 0 ||
		    copy_field(entry->sha256, sizeof(entry->sha256), hash) !=
			    0) {
			errno = EINVAL;
			goto fail;
		}
		entry->size = size;
		count++;
	}

	fclose(file);
	runner->images = images;
	runner->image_count = count;
	return 0;

fail:
	fclose(file);
	free(images);
	return -1;
}

static int sqfs_link_cases(struct sqfs_runner *runner)
{
	size_t i;
	size_t j;

	if (runner->case_count == 0) {
		errno = EINVAL;
		return -1;
	}
	for (i = 0; i < runner->case_count; i++) {
		struct sqfs_case *entry = &runner->cases[i];
		int has_expect = 0;

		for (j = 0; j < runner->image_count; j++) {
			if (strcmp(entry->image_name, runner->images[j].name) ==
			    0) {
				entry->image = &runner->images[j];
				runner->images[j].case_count++;
				break;
			}
		}
		if (entry->image == NULL) {
			errno = EINVAL;
			return -1;
		}
		for (j = 0; j < runner->expect_count; j++) {
			if (strcmp(runner->expects[j].case_id, entry->id) ==
			    0) {
				has_expect = 1;
				break;
			}
		}
		if (!has_expect) {
			errno = EINVAL;
			return -1;
		}
	}
	for (j = 0; j < runner->expect_count; j++) {
		int known = 0;

		for (i = 0; i < runner->case_count; i++) {
			if (strcmp(runner->expects[j].case_id,
				   runner->cases[i].id) == 0) {
				known = 1;
				break;
			}
		}
		if (!known) {
			errno = EINVAL;
			return -1;
		}
	}
	return 0;
}

static int sqfs_build_plan(struct sqfs_runner *runner)
{
	struct sqfs_case **plan;
	size_t *order;
	size_t order_count = 0;
	size_t written = 0;
	size_t i;
	size_t j;

	order = calloc(runner->image_count, sizeof(*order));
	if (order == NULL) {
		errno = ENOMEM;
		return -1;
	}
	for (i = 0; i < runner->case_count; i++) {
		struct sqfs_image *image = runner->cases[i].image;
		size_t index = (size_t)(image - runner->images);

		if (!image->queued) {
			image->queued = 1;
			order[order_count++] = index;
		}
	}

	plan = calloc(runner->case_count, sizeof(*plan));
	if (plan == NULL) {
		free(order);
		errno = ENOMEM;
		return -1;
	}
	for (i = 0; i < order_count; i++) {
		for (j = 0; j < runner->case_count; j++) {
			if (runner->cases[j].image == &runner->images[order[i]])
				plan[written++] = &runner->cases[j];
		}
	}
	free(order);
	if (written != runner->case_count) {
		free(plan);
		errno = EINVAL;
		return -1;
	}
	runner->plan = plan;
	runner->plan_count = written;
	return 0;
}

int sqfs_runner_init(struct sqfs_runner *runner, const char *cases_path,
		     const char *expect_path, const char *manifest_path,
		     const char *mount_point)
{
	memset(runner, 0, sizeof(*runner));
	if (copy_field(runner->mount_point, sizeof(runner->mount_point),
		       mount_point) != 0) {
		errno = EINVAL;
		return -1;
	}
	if (sqfs_load_cases(runner, cases_path) != 0)
		goto fail;
	if (sqfs_load_images(runner, manifest_path) != 0)
		goto fail;
	if (sqfs_load_expects(runner, expect_path) != 0)
		goto fail;
	if (sqfs_link_cases(runner) != 0)
		goto fail;
	if (sqfs_build_plan(runner) != 0)
		goto fail;
	if (mkdir(runner->mount_point, 0755) != 0 && errno != EEXIST)
		goto fail;
	errno = 0;
	return 0;

fail:
	sqfs_free_tables(runner);
	return -1;
}

/* --------------------------------------------------------------- devices */

static int read_device(const char *path, char *buffer, size_t limit,
		       size_t *total)
{
	size_t used = 0;
	int fd;

	fd = open(path, O_RDONLY);
	if (fd < 0)
		return -1;
	while (used < limit) {
		ssize_t nread = read(fd, buffer + used, limit - used);

		if (nread < 0) {
			if (errno == EINTR)
				continue;
			close(fd);
			return -1;
		}
		if (nread == 0)
			break;
		used += (size_t)nread;
	}
	close(fd);
	*total = used;
	return 0;
}

int sqfs_runner_scan_devices(struct sqfs_runner *runner)
{
	long long max_size = 0;
	char hash[SQFS_SHA256_HEX_LEN];
	size_t limit;
	char *buffer;
	int letter;
	size_t i;

	if (runner->image_count == 0) {
		errno = EINVAL;
		return -1;
	}
	for (i = 0; i < runner->image_count; i++) {
		if (runner->images[i].size > max_size)
			max_size = runner->images[i].size;
	}
	if (max_size <= 0 || max_size > (1 << 26)) {
		errno = EINVAL;
		return -1;
	}
	limit = (size_t)max_size + 1;
	buffer = malloc(limit);
	if (buffer == NULL) {
		errno = ENOMEM;
		return -1;
	}

	for (letter = 'a'; letter <= 'z'; letter++) {
		char path[32];
		size_t total = 0;
		int candidate;
		int known = 0;

		if (snprintf(path, sizeof(path), "/dev/vd%c", letter) >=
		    (int)sizeof(path))
			continue;
		if (read_device(path, buffer, limit, &total) != 0)
			continue;
		if (total == 0)
			continue;
		candidate = total >= 4 && memcmp(buffer, "hsqs", 4) == 0;
		if (!candidate && total > (size_t)max_size)
			continue;
		sqfs_sha256_hex(buffer, total, hash);

		for (i = 0; i < runner->image_count; i++) {
			struct sqfs_image *image = &runner->images[i];

			if (image->size != (long long)total)
				continue;
			if (strcmp(image->sha256, hash) != 0)
				continue;
			known = 1;
			/*
			 * A manifest image without cases belongs to another
			 * group; ignore it instead of failing this group.
			 */
			if (image->case_count == 0)
				continue;
			if (image->device[0] == '\0' &&
			    copy_field(image->device, sizeof(image->device),
				       path) != 0) {
				free(buffer);
				errno = EINVAL;
				return -1;
			}
			break;
		}
		if (!known && candidate) {
			free(buffer);
			errno = EINVAL;
			return -1;
		}
	}
	free(buffer);

	for (i = 0; i < runner->case_count; i++) {
		struct sqfs_case *entry = &runner->cases[i];

		entry->device = entry->image->device[0] != '\0' ?
					entry->image->device :
					NULL;
	}
	errno = 0;
	return 0;
}

/* --------------------------------------------------------------- running */

static void unmount_current(struct sqfs_runner *runner)
{
	if (runner->mounted != NULL) {
		umount2(runner->mount_point, MNT_DETACH);
		runner->mounted = NULL;
	}
}

static int mount_image(struct sqfs_runner *runner, struct sqfs_image *image)
{
	if (runner->mounted == image)
		return 0;
	unmount_current(runner);
	if (image->mount_errno != 0)
		return -1;
	if (mount(image->device, runner->mount_point, "squashfs", MS_RDONLY,
		  "") != 0) {
		image->mount_errno = errno;
		return -1;
	}
	runner->mounted = image;
	return 0;
}

/* ---------------------------------------------------------------- timeout */

#define SQFS_TIMEOUT_DEFAULT 10
#define SQFS_TIMEOUT_CONCURRENCY 30
#define SQFS_TIMEOUT_LINE_LEN 64
#define SQFS_TIMEOUT_STATUS 124

static char sqfs_timeout_line[SQFS_TIMEOUT_LINE_LEN];
static size_t sqfs_timeout_length;
static struct sigaction sqfs_previous_alarm;
static int sqfs_alarm_armed;

/*
 * The handler only writes the line formatted before alarm() and exits, so it
 * stays async-signal-safe. The FAIL line goes to stdout, which is the
 * protocol channel; run_test.sh merges both streams into one log.
 */
static void sqfs_timeout_handler(int signal_number)
{
	size_t written = 0;

	(void)signal_number;
	while (written < sqfs_timeout_length) {
		ssize_t n = write(1, sqfs_timeout_line + written,
				  sqfs_timeout_length - written);

		if (n <= 0)
			break;
		written += (size_t)n;
	}
	_exit(SQFS_TIMEOUT_STATUS);
}

static unsigned int op_timeout(const char *op)
{
	if (op_word_is(op, "concurrency"))
		return SQFS_TIMEOUT_CONCURRENCY;
	return SQFS_TIMEOUT_DEFAULT;
}

static int arm_timeout(const struct sqfs_case *case_row)
{
	struct sigaction action;
	int written;

	written = snprintf(sqfs_timeout_line, sizeof(sqfs_timeout_line),
			   "FAIL %s timeout\n", case_row->id);
	if (written < 0 || (size_t)written >= sizeof(sqfs_timeout_line))
		return -1;
	sqfs_timeout_length = (size_t)written;

	memset(&action, 0, sizeof(action));
	action.sa_handler = sqfs_timeout_handler;
	sigemptyset(&action.sa_mask);
	action.sa_flags = 0;
	if (sigaction(SIGALRM, &action, &sqfs_previous_alarm) != 0)
		return -1;
	alarm(op_timeout(case_row->op));
	sqfs_alarm_armed = 1;
	return 0;
}

static void disarm_timeout(void)
{
	if (!sqfs_alarm_armed)
		return;
	alarm(0);
	sigaction(SIGALRM, &sqfs_previous_alarm, NULL);
	sqfs_alarm_armed = 0;
}

/*
 * detail is at least SQFS_MAX_PATH + 64 bytes at the call site; every message
 * below fits that bound (a path is at most SQFS_MAX_PATH bytes and the numbers
 * are at most 20 digits each).
 */
static int rel_check(const char *mount, const struct sqfs_obs_set *obs,
		     const char *key, const char *relation, char *detail,
		     size_t detail_len)
{
	struct stat status;
	char path[SQFS_MAX_PATH];
	unsigned int index;
	size_t i;

	if (strcmp(relation, "dirent_ino_eq_stat") == 0) {
		unsigned long long stat_ino;

		if (sscanf(key, "ent%u.ino", &index) != 1 ||
		    index >= obs->ent_count) {
			snprintf(detail, detail_len, "no entry for %s", key);
			return -1;
		}
		if (sqfs_join_child(path, sizeof(path), obs->dir_path,
				    obs->ents[index].name) != 0) {
			snprintf(detail, detail_len, "path too long for %s",
				 key);
			return -1;
		}
		if (stat(path, &status) != 0) {
			snprintf(detail, detail_len, "stat failed for %s",
				 path);
			return -1;
		}
		stat_ino = (unsigned long long)status.st_ino;
		if (stat_ino != obs->ents[index].ino) {
			snprintf(detail, detail_len,
				 "dirent_ino=%llu stat_ino=%llu",
				 obs->ents[index].ino, stat_ino);
			return 1;
		}
		return 0;
	}
	if (strcmp(relation, "dot_ino_eq_root_stat") == 0) {
		unsigned long long stat_ino;

		if (obs->ent_count < 1) {
			snprintf(detail, detail_len, "no dot entry");
			return -1;
		}
		if (stat(mount, &status) != 0) {
			snprintf(detail, detail_len, "stat failed for %s",
				 mount);
			return -1;
		}
		stat_ino = (unsigned long long)status.st_ino;
		if (stat_ino != obs->ents[0].ino) {
			snprintf(detail, detail_len,
				 "dot_ino=%llu root_stat_ino=%llu",
				 obs->ents[0].ino, stat_ino);
			return 1;
		}
		return 0;
	}
	if (strcmp(relation, "d_off_increasing") == 0) {
		for (i = 1; i < obs->ent_count; i++) {
			if (obs->ents[i].d_off <= obs->ents[i - 1].d_off) {
				snprintf(
					detail, detail_len,
					"ent%zu.d_off=%lld after ent%zu.d_off=%lld",
					i, obs->ents[i].d_off, i - 1,
					obs->ents[i - 1].d_off);
				return 1;
			}
		}
		return 0;
	}
	snprintf(detail, detail_len, "unknown relation %s", relation);
	return -1;
}

static int check_expects(struct sqfs_runner *runner,
			 const struct sqfs_case *case_row,
			 const struct sqfs_obs_set *obs)
{
	char rel_detail[SQFS_MAX_PATH + 64];
	size_t matched = 0;
	size_t i;

	for (i = 0; i < runner->expect_count; i++) {
		const struct sqfs_expect *expect = &runner->expects[i];
		const char *got;

		if (strcmp(expect->case_id, case_row->id) != 0)
			continue;
		matched++;
		got = sqfs_obs_get(obs, expect->key);
		if (got == NULL) {
			set_detail(runner, "missing observation %s",
				   expect->key);
			return 1;
		}
		if (strcmp(expect->cmp, "eq") == 0) {
			if (strcmp(got, expect->value) != 0) {
				set_detail(runner, "%s: expected %s, got %s",
					   expect->key, expect->value, got);
				return 1;
			}
		} else if (strcmp(expect->cmp, "rel") == 0) {
			int rel = rel_check(runner->mount_point, obs,
					    expect->key, expect->value,
					    rel_detail, sizeof(rel_detail));

			if (rel < 0) {
				set_detail(runner, "%s: rel-error: %s",
					   expect->key, rel_detail);
				return 1;
			}
			if (rel > 0) {
				set_detail(runner, "%s: expected %s, got %s",
					   expect->key, expect->value,
					   rel_detail);
				return 1;
			}
		} else {
			set_detail(runner, "%s: unknown comparison %s",
				   expect->key, expect->cmp);
			return 1;
		}
	}
	if (matched == 0) {
		set_detail(runner, "no expectation rows");
		return 1;
	}
	return 0;
}

static int run_mount_errno(struct sqfs_runner *runner,
			   struct sqfs_case *case_row, struct sqfs_obs_set *obs)
{
	const char *colon;
	const char *actual_name;
	int actual;
	int wanted;

	unmount_current(runner);
	wanted = sqfs_errno_value(case_row->expected_errno);
	if (wanted <= 0)
		sqfs_fatal(case_row->id, "bad-expected-errno");

	colon = strchr(case_row->op, ':');
	if (colon != NULL) {
		if (colon[1] == '\0' || strchr(colon + 1, ':') != NULL)
			sqfs_fatal(case_row->id, "bad-op-arity");
		if (strcmp(colon + 1, case_row->expected_errno) != 0)
			sqfs_fatal(case_row->id, "mount-errno-arg-mismatch");
	}

	errno = 0;
	if (mount(case_row->device, runner->mount_point, "squashfs", MS_RDONLY,
		  "") == 0) {
		umount2(runner->mount_point, MNT_DETACH);
		runner->mounted = NULL;
		sqfs_obs_add(obs, "mount_errno.errno", "0");
		set_detail(runner, "mount unexpectedly succeeded");
		return 1;
	}
	actual = errno;
	actual_name = sqfs_errno_name(actual);
	if (actual_name != NULL)
		sqfs_obs_add(obs, "mount_errno.errno", "%s", actual_name);
	else
		sqfs_obs_add(obs, "mount_errno.errno", "%d", actual);
	if (actual != wanted) {
		set_detail(runner, "mount errno=%d expected %s", actual,
			   case_row->expected_errno);
		return 1;
	}
	return 0;
}

int sqfs_run_case(struct sqfs_runner *runner, struct sqfs_case *case_row)
{
	struct sqfs_obs_set *obs;
	int rc;

	runner->detail[0] = '\0';
	if (case_row->image == NULL || case_row->device == NULL) {
		set_detail(runner, "image-not-attached");
		errno = 0;
		return 1;
	}

	obs = calloc(1, sizeof(*obs));
	if (obs == NULL) {
		set_detail(runner, "observation-alloc-failed");
		errno = 0;
		return 1;
	}
	sqfs_obs_reset(obs);

	if (arm_timeout(case_row) != 0) {
		free(obs);
		set_detail(runner, "timeout-setup-failed");
		errno = 0;
		return 1;
	}

	if (op_word_is(case_row->op, "mount_errno")) {
		rc = run_mount_errno(runner, case_row, obs);
		disarm_timeout();
		if (rc == 0 && obs->overflow) {
			free(obs);
			set_detail(runner, "observation-overflow");
			errno = 0;
			return 1;
		}
		if (rc == 0)
			rc = check_expects(runner, case_row, obs);
		free(obs);
		errno = 0;
		return rc == 0 ? 0 : 1;
	}

	if (mount_image(runner, case_row->image) != 0) {
		disarm_timeout();
		free(obs);
		set_detail(runner, "mount_errno=%d",
			   case_row->image->mount_errno);
		errno = 0;
		return 1;
	}

	rc = sqfs_ops_run(runner->mount_point, case_row->op, obs);
	disarm_timeout();
	if (rc == SQFS_OPS_UNKNOWN) {
		unmount_current(runner);
		free(obs);
		sqfs_fatal(case_row->id, "unknown-op");
	}
	if (rc == SQFS_OPS_BAD_ARITY) {
		unmount_current(runner);
		free(obs);
		sqfs_fatal(case_row->id, "bad-op-arity");
	}
	if (rc != SQFS_OPS_OK) {
		free(obs);
		set_detail(runner, "op-failed");
		errno = 0;
		return 1;
	}
	if (obs->overflow) {
		free(obs);
		set_detail(runner, "observation-overflow");
		errno = 0;
		return 1;
	}
	if (check_expects(runner, case_row, obs) != 0) {
		free(obs);
		errno = 0;
		return 1;
	}
	free(obs);
	errno = 0;
	return 0;
}

const char *sqfs_case_detail(const struct sqfs_runner *runner)
{
	return runner->detail;
}

void sqfs_runner_fini(struct sqfs_runner *runner)
{
	unmount_current(runner);
	sqfs_free_tables(runner);
}
