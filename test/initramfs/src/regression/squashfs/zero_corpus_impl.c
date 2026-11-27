// SPDX-License-Identifier: MPL-2.0
//
// Slice-zero corpus driver (Asterinas side).
//
// The program mounts one image from the corpus and performs exactly one
// operation named by the driver_op column of manifests/cases.tsv.  It prints
// stable key=value lines; semantic comparison against
// manifests/expectations_zero.json is done by the caller of the full gate.
// Expected-failure operations carry the errno name as the last argument and
// return 0 only when the syscall fails with that errno.
//
// Usage:
//   zero_corpus <image> <mountpoint> <driver_op>
//   driver_op := op[:arg[:arg...]]
//
// The image may be a regular file or a block device, depending on how the
// Asterinas test harness publishes corpus images.

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/vfs.h>
#include <unistd.h>

#define MAX_PARTS 5
#define MAX_PATH_LEN 4096

struct linux_dirent64 {
	uint64_t d_ino;
	int64_t d_off;
	unsigned short d_reclen;
	unsigned char d_type;
	char d_name[];
};

/* ------------------------------------------------------------- sha-256 */
struct sha256_ctx {
	uint32_t state[8];
	uint64_t bits;
	unsigned char buf[64];
	size_t used;
};

static const uint32_t K256[64] = {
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

static uint32_t ror32(uint32_t x, unsigned n)
{
	return (x >> n) | (x << (32 - n));
}

static void sha256_block(struct sha256_ctx *ctx, const unsigned char *p)
{
	uint32_t w[64], a, b, c, d, e, f, g, h;
	int i;

	for (i = 0; i < 16; i++)
		w[i] = ((uint32_t)p[i * 4] << 24) |
		       ((uint32_t)p[i * 4 + 1] << 16) |
		       ((uint32_t)p[i * 4 + 2] << 8) | (uint32_t)p[i * 4 + 3];
	for (i = 16; i < 64; i++) {
		uint32_t s0 = ror32(w[i - 15], 7) ^ ror32(w[i - 15], 18) ^
			      (w[i - 15] >> 3);
		uint32_t s1 = ror32(w[i - 2], 17) ^ ror32(w[i - 2], 19) ^
			      (w[i - 2] >> 10);
		w[i] = w[i - 16] + s0 + w[i - 7] + s1;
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
		uint32_t t1 = h + s1 + ch + K256[i] + w[i];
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
	const unsigned char *p = data;
	ctx->bits += (uint64_t)len * 8;
	while (len) {
		size_t take = 64 - ctx->used;
		if (take > len)
			take = len;
		memcpy(ctx->buf + ctx->used, p, take);
		ctx->used += take;
		p += take;
		len -= take;
		if (ctx->used == 64) {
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

/* --------------------------------------------------------------- utils */
static void sha256_hex(const void *data, size_t len, char out[65])
{
	struct sha256_ctx ctx;
	unsigned char digest[32];
	int i;

	sha256_init(&ctx);
	sha256_update(&ctx, data, len);
	sha256_final(&ctx, digest);
	for (i = 0; i < 32; i++)
		snprintf(out + i * 2, 3, "%02x", digest[i]);
}

static const struct {
	const char *name;
	int value;
} errno_names[] = {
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
};

static int errno_by_name(const char *name)
{
	size_t i;
	for (i = 0; i < sizeof(errno_names) / sizeof(errno_names[0]); i++)
		if (strcmp(name, errno_names[i].name) == 0)
			return errno_names[i].value;
	fprintf(stderr, "zero_corpus: unknown errno name %s\n", name);
	exit(2);
}

static int mount_image(const char *image, const char *mnt)
{
	if (mount(image, mnt, "squashfs", MS_RDONLY, "") != 0)
		return -1;
	return 0;
}

static void unmount_image(const char *mnt)
{
	if (umount2(mnt, MNT_DETACH) != 0)
		fprintf(stderr, "zero_corpus: umount %s: %s\n", mnt,
			strerror(errno));
}

static int split_parts(char *op, char *parts[MAX_PARTS])
{
	int count = 0;
	char *cursor = op;

	while (count < MAX_PARTS) {
		parts[count++] = cursor;
		cursor = strchr(cursor, ':');
		if (cursor == NULL)
			break;
		*cursor++ = '\0';
	}
	return count;
}

static int path_join(char out[MAX_PATH_LEN], const char *mnt, const char *rel)
{
	int n = snprintf(out, MAX_PATH_LEN, "%s%s", mnt, rel);
	return n > 0 && n < MAX_PATH_LEN ? 0 : -1;
}

/* ---------------------------------------------------------- operations */
static int op_stat(const char *path)
{
	struct stat st;
	if (stat(path, &st) != 0) {
		printf("stat path=%s rc=-1 errno=%d\n", path, errno);
		return 1;
	}
	printf("stat path=%s rc=0 ino=%" PRIu64 " mode=0%o size=%" PRIi64
	       " nlink=%lu blocks=%" PRIi64 " uid=%u gid=%u"
	       " atime=%" PRIi64 " mtime=%" PRIi64 " ctime=%" PRIi64
	       " atime_nsec=%ld mtime_nsec=%ld ctime_nsec=%ld\n",
	       path, (uint64_t)st.st_ino, (unsigned)st.st_mode,
	       (int64_t)st.st_size, (unsigned long)st.st_nlink,
	       (int64_t)st.st_blocks, (unsigned)st.st_uid, (unsigned)st.st_gid,
	       (int64_t)st.st_atim.tv_sec, (int64_t)st.st_mtim.tv_sec,
	       (int64_t)st.st_ctim.tv_sec, (long)st.st_atim.tv_nsec,
	       (long)st.st_mtim.tv_nsec, (long)st.st_ctim.tv_nsec);
	return 0;
}

static int op_stat_errno(const char *path, int want)
{
	struct stat st;
	int rc = stat(path, &st);
	int err = rc == 0 ? 0 : errno;
	printf("stat path=%s rc=%d errno=%d want=%d\n", path, rc, err, want);
	return err == want ? 0 : 1;
}

static int op_lookup(const char *path)
{
	int fd = open(path, O_RDONLY);
	if (fd < 0) {
		printf("lookup path=%s rc=-1 errno=%d\n", path, errno);
		return 1;
	}
	struct stat st;
	int rc = fstat(fd, &st);
	printf("lookup path=%s rc=%d errno=%d ino=%" PRIu64 "\n", path, rc,
	       rc == 0 ? 0 : errno, rc == 0 ? (uint64_t)st.st_ino : 0);
	close(fd);
	return rc == 0 ? 0 : 1;
}

static int op_lookup_errno(const char *path, int want)
{
	int fd = open(path, O_RDONLY);
	int err = fd < 0 ? errno : 0;
	if (fd >= 0)
		close(fd);
	printf("lookup path=%s errno=%d want=%d\n", path, err, want);
	return err == want ? 0 : 1;
}

static int op_pread(const char *path, off_t offset, size_t count)
{
	char *buf = malloc(count ? count : 1);
	char hex[65];
	int fd, rc = 0;

	if (buf == NULL)
		return 1;
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		printf("pread path=%s rc=-1 errno=%d\n", path, errno);
		free(buf);
		return 1;
	}
	ssize_t got = pread(fd, buf, count, offset);
	if (got < 0) {
		printf("pread path=%s rc=-1 errno=%d\n", path, errno);
		rc = 1;
	} else {
		sha256_hex(buf, (size_t)got, hex);
		printf("pread path=%s offset=%" PRIi64 " count=%zu read=%zd"
		       " sha256=%s\n",
		       path, (int64_t)offset, count, got, hex);
	}
	close(fd);
	free(buf);
	return rc;
}

static int op_pread_errno(const char *path, int want)
{
	char byte;
	int fd = open(path, O_RDONLY);
	int err = 0;
	if (fd < 0) {
		err = errno;
	} else {
		ssize_t got = pread(fd, &byte, 1, 0);
		if (got < 0)
			err = errno;
		close(fd);
	}
	printf("pread path=%s errno=%d want=%d\n", path, err, want);
	return err == want ? 0 : 1;
}

static int op_readdir(const char *path, int small)
{
	int fd = open(path, O_RDONLY | O_DIRECTORY);
	size_t bufsz = small ? 64 : 8192;
	char *buf = malloc(bufsz);
	unsigned long entries = 0;
	int eof = 0, rc = 0;

	if (buf == NULL)
		return 1;
	if (fd < 0) {
		printf("readdir path=%s rc=-1 errno=%d\n", path, errno);
		free(buf);
		return 1;
	}
	for (;;) {
		long n = syscall(SYS_getdents64, fd, buf, bufsz);
		long pos = 0;
		if (n < 0) {
			printf("readdir path=%s rc=-1 errno=%d\n", path, errno);
			rc = 1;
			break;
		}
		if (n == 0) {
			eof = 1;
			break;
		}
		while (pos < n) {
			struct linux_dirent64 *de =
				(struct linux_dirent64 *)(buf + pos);
			printf("ent name=%s ino=%" PRIu64 " type=%u\n",
			       de->d_name, (uint64_t)de->d_ino,
			       (unsigned)de->d_type);
			entries++;
			pos += de->d_reclen;
		}
	}
	close(fd);
	free(buf);
	printf("readdir path=%s entries=%lu eof=%d\n", path, entries, eof);
	return rc || !eof;
}

static int op_readdir_dot(const char *path)
{
	int fd = open(path, O_RDONLY | O_DIRECTORY);
	char buf[8192];

	if (fd < 0) {
		printf("readdir_dot path=%s rc=-1 errno=%d\n", path, errno);
		return 1;
	}
	long n = syscall(SYS_getdents64, fd, buf, sizeof(buf));
	close(fd);
	if (n < 0) {
		printf("readdir_dot path=%s rc=-1 errno=%d\n", path, errno);
		return 1;
	}
	long pos = 0;
	int index = 0;
	while (pos < n && index < 2) {
		struct linux_dirent64 *de =
			(struct linux_dirent64 *)(buf + pos);
		printf("dot index=%d name=%s ino=%" PRIu64 " type=%u\n", index,
		       de->d_name, (uint64_t)de->d_ino, (unsigned)de->d_type);
		index++;
		pos += de->d_reclen;
	}
	return index == 2 ? 0 : 1;
}

static int op_readdir_ino(const char *mnt, const char *path)
{
	int fd = open(path, O_RDONLY | O_DIRECTORY);
	char buf[8192];
	long n;
	long pos = 0;
	unsigned long checked = 0, mismatch = 0;

	(void)mnt;
	if (fd < 0) {
		printf("readdir_ino path=%s rc=-1 errno=%d\n", path, errno);
		return 1;
	}
	while ((n = syscall(SYS_getdents64, fd, buf, sizeof(buf))) > 0) {
		pos = 0;
		while (pos < n) {
			struct linux_dirent64 *de =
				(struct linux_dirent64 *)(buf + pos);
			char child[MAX_PATH_LEN];
			struct stat st;

			/* "." and ".." are invented by the fs (Z-30), not stored
             * entries; their inode numbers follow a separate rule. */
			if (strcmp(de->d_name, ".") == 0 ||
			    strcmp(de->d_name, "..") == 0) {
				pos += de->d_reclen;
				continue;
			}
			if (path_join(child, path, "/") != 0)
				return 1;
			size_t used = strlen(child);
			snprintf(child + used, MAX_PATH_LEN - used, "%s",
				 de->d_name);
			if (stat(child, &st) == 0) {
				checked++;
				if ((uint64_t)st.st_ino !=
				    (uint64_t)de->d_ino) {
					printf("mismatch name=%s d_ino=%" PRIu64
					       " st_ino=%" PRIu64 "\n",
					       de->d_name, (uint64_t)de->d_ino,
					       (uint64_t)st.st_ino);
					mismatch++;
				}
			} else {
				printf("mismatch name=%s stat_errno=%d\n",
				       de->d_name, errno);
				mismatch++;
			}
			pos += de->d_reclen;
		}
	}
	close(fd);
	printf("readdir_ino path=%s checked=%lu mismatch=%lu\n", path, checked,
	       mismatch);
	return mismatch == 0 ? 0 : 1;
}

static int op_statfs(const char *path)
{
	struct statfs st;
	if (statfs(path, &st) != 0) {
		printf("statfs path=%s rc=-1 errno=%d\n", path, errno);
		return 1;
	}
	printf("statfs rc=0 f_type=%#lx f_bsize=%ld f_blocks=%llu f_bfree=%llu"
	       " f_bavail=%llu f_files=%llu f_ffree=%llu f_namelen=%ld\n",
	       (unsigned long)st.f_type, (long)st.f_bsize,
	       (unsigned long long)st.f_blocks, (unsigned long long)st.f_bfree,
	       (unsigned long long)st.f_bavail, (unsigned long long)st.f_files,
	       (unsigned long long)st.f_ffree, (long)st.f_namelen);
	return 0;
}

static int op_erofs(const char *mnt)
{
	char existing[MAX_PATH_LEN], created[MAX_PATH_LEN], dir[MAX_PATH_LEN];
	char renamed[MAX_PATH_LEN];
	int failed = 0;

	path_join(existing, mnt, "/f_root.txt");
	path_join(created, mnt, "/f_new.txt");
	path_join(dir, mnt, "/d_new");
	path_join(renamed, mnt, "/f_renamed.txt");

	int fd = open(existing, O_WRONLY);
	printf("erofs op=open_for_write rc=%d errno=%d\n", fd,
	       fd < 0 ? errno : 0);
	failed += !(fd < 0 && errno == EROFS);
	if (fd >= 0)
		close(fd);

	fd = open(created, O_CREAT | O_WRONLY, 0644);
	printf("erofs op=create rc=%d errno=%d\n", fd, fd < 0 ? errno : 0);
	failed += !(fd < 0 && errno == EROFS);
	if (fd >= 0)
		close(fd);

	int rc = mkdir(dir, 0755);
	printf("erofs op=mkdir rc=%d errno=%d\n", rc, rc < 0 ? errno : 0);
	failed += !(rc < 0 && errno == EROFS);

	rc = unlink(existing);
	printf("erofs op=unlink rc=%d errno=%d\n", rc, rc < 0 ? errno : 0);
	failed += !(rc < 0 && errno == EROFS);

	rc = rename(existing, renamed);
	printf("erofs op=rename rc=%d errno=%d\n", rc, rc < 0 ? errno : 0);
	failed += !(rc < 0 && errno == EROFS);

	rc = truncate(existing, 0);
	printf("erofs op=truncate rc=%d errno=%d\n", rc, rc < 0 ? errno : 0);
	failed += !(rc < 0 && errno == EROFS);

	printf("erofs failed=%d\n", failed);
	return failed == 0 ? 0 : 1;
}

static int op_name_too_long(const char *mnt)
{
	static char name[258];
	char path[MAX_PATH_LEN];
	memset(name, 'n', 257);
	name[257] = '\0';
	if (snprintf(path, sizeof(path), "%s/%s", mnt, name) >=
	    (int)sizeof(path))
		return 2;
	int rc = open(path, O_RDONLY);
	int err = rc < 0 ? errno : 0;
	if (rc >= 0)
		close(rc);
	printf("name_too_long len=257 errno=%d want=%d\n", err, ENAMETOOLONG);
	return err == ENAMETOOLONG ? 0 : 1;
}

/* ----------------------------------------------------------------- main */
int main(int argc, char **argv)
{
	char *parts[MAX_PARTS];
	char op_copy[512];
	const char *image, *mnt;
	int nparts;

	if (argc != 4) {
		fprintf(stderr, "usage: %s <image> <mountpoint> <driver_op>\n",
			argv[0]);
		return 2;
	}
	image = argv[1];
	mnt = argv[2];
	if (strlen(argv[3]) >= sizeof(op_copy)) {
		fprintf(stderr, "zero_corpus: driver_op too long\n");
		return 2;
	}
	strcpy(op_copy, argv[3]);
	nparts = split_parts(op_copy, parts);

	if (strcmp(parts[0], "mount_errno") == 0) {
		if (nparts != 2)
			return 2;
		if (mount_image(image, mnt) == 0) {
			printf("mount rc=0 want_errno=%d\n",
			       errno_by_name(parts[1]));
			unmount_image(mnt);
			return 1;
		}
		int err = errno;
		printf("mount rc=-1 errno=%d want=%d\n", err,
		       errno_by_name(parts[1]));
		return err == errno_by_name(parts[1]) ? 0 : 1;
	}

	if (strcmp(parts[0], "manual") == 0)
		return 2; /* run_corpus.sh skips these before invoking. */

	if (mount_image(image, mnt) != 0) {
		printf("mount rc=-1 errno=%d\n", errno);
		return 2;
	}

	int rc;
	char child[MAX_PATH_LEN];

	if (strcmp(parts[0], "mount_ok") == 0 ||
	    strcmp(parts[0], "mount_smoke") == 0) {
		printf("mount rc=0\n");
		rc = 0;
		if (strcmp(parts[0], "mount_smoke") == 0) {
			rc |= op_statfs(mnt);
			path_join(child, mnt, "/");
			rc |= op_stat(child);
			rc |= op_readdir(child, 0);
			path_join(child, mnt, "/f_root.txt");
			rc |= op_pread(child, 0, 10);
		}
	} else if (strcmp(parts[0], "stat") == 0 && nparts == 2) {
		path_join(child, mnt, parts[1]);
		rc = op_stat(child);
	} else if (strcmp(parts[0], "stat_errno") == 0 && nparts == 3) {
		path_join(child, mnt, parts[1]);
		rc = op_stat_errno(child, errno_by_name(parts[2]));
	} else if (strcmp(parts[0], "statfs") == 0) {
		path_join(child, mnt, nparts == 2 ? parts[1] : "/");
		rc = op_statfs(child);
	} else if (strcmp(parts[0], "readdir") == 0 && nparts == 2) {
		path_join(child, mnt, parts[1]);
		rc = op_readdir(child, 0);
	} else if (strcmp(parts[0], "readdir_small") == 0 && nparts == 2) {
		path_join(child, mnt, parts[1]);
		rc = op_readdir(child, 1);
	} else if (strcmp(parts[0], "readdir_dot") == 0 && nparts == 2) {
		path_join(child, mnt, parts[1]);
		rc = op_readdir_dot(child);
	} else if (strcmp(parts[0], "readdir_ino") == 0 && nparts == 2) {
		path_join(child, mnt, parts[1]);
		rc = op_readdir_ino(mnt, child);
	} else if (strcmp(parts[0], "lookup") == 0 && nparts == 2) {
		path_join(child, mnt, parts[1]);
		rc = op_lookup(child);
	} else if (strcmp(parts[0], "lookup_errno") == 0 && nparts == 3) {
		path_join(child, mnt, parts[1]);
		rc = op_lookup_errno(child, errno_by_name(parts[2]));
	} else if (strcmp(parts[0], "pread") == 0 && nparts == 4) {
		path_join(child, mnt, parts[1]);
		rc = op_pread(child, (off_t)strtoll(parts[2], NULL, 0),
			      (size_t)strtoull(parts[3], NULL, 0));
	} else if (strcmp(parts[0], "pread_errno") == 0 && nparts == 3) {
		path_join(child, mnt, parts[1]);
		rc = op_pread_errno(child, errno_by_name(parts[2]));
	} else if (strcmp(parts[0], "read_empty") == 0 && nparts == 2) {
		path_join(child, mnt, parts[1]);
		rc = op_stat(child);
		rc |= op_pread(child, 0, 1);
	} else if (strcmp(parts[0], "erofs") == 0) {
		rc = op_erofs(mnt);
	} else if (strcmp(parts[0], "name_too_long") == 0) {
		rc = op_name_too_long(mnt);
	} else {
		fprintf(stderr, "zero_corpus: unknown driver_op %s\n", argv[3]);
		rc = 2;
	}

	unmount_image(mnt);
	return rc ? 1 : 0;
}
