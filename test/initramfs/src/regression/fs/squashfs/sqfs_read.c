// SPDX-License-Identifier: MPL-2.0

/*
 * Squashfs happy-path behaviour: mount and superblock, directory walking,
 * compressed and uncompressed data, fragments, sparse files, special inodes,
 * xattrs and the LZ4 corpus. Every expected value comes from the checked-in
 * corpus recipes (gen/recipes.py).
 */

#define _GNU_SOURCE

#include <sys/mman.h>
#include <time.h>

#include "sqfs_test.h"

#define ZERO_4K_SHA256 \
	"ad7facb2586fc6e966c004d7d1d16b024f5805ff7cb47c7a85dabd8b48892ca7"

/*
 * Asserts that the file ends at offset: a one-byte pread there must report
 * end-of-file (zero bytes) without an error.
 */
static int sqfs_check_eof(const char *relative, long long offset)
{
	char path[SQFS_PATH_LEN];
	unsigned char byte;
	ssize_t got;
	int fd;
	int error;

	if (sqfs_path(path, sizeof(path), relative) != 0)
		return -1;
	fd = open(path, O_RDONLY);
	if (fd < 0)
		return -1;
	errno = 0;
	got = pread(fd, &byte, 1, offset);
	error = errno;
	close(fd);
	if (got < 0 || (got == 0 && error != 0)) {
		errno = error;
		return -1;
	}
	if (got != 0) {
		errno = 0;
		return 1;
	}
	return 0;
}

/*
 * Asserts that length bytes from offset are all value. A short read or a
 * differing byte is a plain failure with errno cleared; only a syscall error
 * leaves errno set.
 */
static int sqfs_check_fill(const char *relative, long long offset,
			   size_t length, unsigned char value)
{
	char path[SQFS_PATH_LEN];
	unsigned char buffer[4096];
	size_t total = 0;
	long long position = offset;
	int mismatch = 0;
	int fd;

	if (sqfs_path(path, sizeof(path), relative) != 0)
		return -1;
	fd = open(path, O_RDONLY);
	if (fd < 0)
		return -1;
	while (total < length) {
		size_t step = length - total;
		ssize_t got;
		size_t index;

		if (step > sizeof(buffer))
			step = sizeof(buffer);
		got = pread(fd, buffer, step, position);
		if (got < 0) {
			if (errno == EINTR)
				continue;
			close(fd);
			return -1;
		}
		if (got == 0)
			break;
		for (index = 0; index < (size_t)got; index++) {
			if (buffer[index] != value)
				mismatch = 1;
		}
		total += (size_t)got;
		position += got;
	}
	close(fd);
	errno = 0;
	if (total != length)
		return 1;
	return mismatch;
}

/* Asserts that the first length bytes of a file equal want. */
static int sqfs_check_text(const char *relative, const char *want,
			   size_t length)
{
	char path[SQFS_PATH_LEN];
	char buffer[64];
	size_t total = 0;
	int equal;
	int fd;

	if (length > sizeof(buffer)) {
		errno = EINVAL;
		return -1;
	}
	if (sqfs_path(path, sizeof(path), relative) != 0)
		return -1;
	fd = open(path, O_RDONLY);
	if (fd < 0)
		return -1;
	while (total < length) {
		ssize_t got = read(fd, buffer + total, length - total);

		if (got < 0) {
			if (errno == EINTR)
				continue;
			close(fd);
			return -1;
		}
		if (got == 0)
			break;
		total += (size_t)got;
	}
	close(fd);
	errno = 0;
	if (total != length)
		return 1;
	equal = memcmp(buffer, want, length) == 0;
	return equal ? 0 : 1;
}

FN_TEST(mount_and_superblock)
{
	struct stat status;
	struct statfs fs;

	SKIP_TEST_IF(!image_present);
	TEST_SUCC(sqfs_mount("base_noI_noD.sqfs"));

	TEST_SUCC(statfs(SQFS_MOUNT_POINT, &fs));
	TEST_RES(fs.f_type, _ret == SQFS_MAGIC);
	TEST_RES(fs.f_bsize, _ret == SQFS_BLOCK_SIZE);
	TEST_RES(fs.f_blocks, _ret == 1);
	TEST_RES(fs.f_bfree, _ret == 0);
	TEST_RES(fs.f_bavail, _ret == 0);
	TEST_RES(fs.f_files, _ret == 8);
	TEST_RES(fs.f_ffree, _ret == 0);
	TEST_RES(fs.f_namelen, _ret == 256);

	TEST_SUCC(sqfs_lstat("/", &status));
	TEST_RES(status.st_mode, _ret == (S_IFDIR | 0755));
	TEST_RES(status.st_size, _ret == 120);
	TEST_RES(status.st_nlink, _ret == 3);
	TEST_RES(status.st_blocks, _ret == 0);
	TEST_RES(status.st_uid, _ret == 0);
	TEST_RES(status.st_gid, _ret == 0);
	TEST_RES(status.st_atime, _ret == SQFS_EPOCH);
	TEST_RES(status.st_mtime, _ret == SQFS_EPOCH);
	TEST_RES(status.st_ctime, _ret == SQFS_EPOCH);
	TEST_RES(status.st_atim.tv_nsec, _ret == 0);
	TEST_RES(status.st_mtim.tv_nsec, _ret == 0);
	TEST_RES(status.st_ctim.tv_nsec, _ret == 0);

	TEST_ERRNO(open(SQFS_MOUNT_POINT "/f_root.txt", O_WRONLY), EROFS);
	TEST_ERRNO(open(SQFS_MOUNT_POINT "/f_new.txt", O_CREAT | O_WRONLY,
			0644),
		   EROFS);
	TEST_ERRNO(mkdir(SQFS_MOUNT_POINT "/d_new", 0755), EROFS);
	TEST_ERRNO(unlink(SQFS_MOUNT_POINT "/f_root.txt"), EROFS);
	TEST_ERRNO(rename(SQFS_MOUNT_POINT "/f_root.txt",
			  SQFS_MOUNT_POINT "/f_renamed.txt"),
		   EROFS);
	TEST_ERRNO(truncate(SQFS_MOUNT_POINT "/f_root.txt", 0), EROFS);

	sqfs_umount();
}
END_TEST()

FN_TEST(readdir_and_lookup)
{
	static const char *const names[] = { ".",
					     "..",
					     "f_4k.bin",
					     "f_empty.bin",
					     "f_oneblock.bin",
					     "f_root.txt",
					     "f_small.txt",
					     "sub" };
	static const unsigned char types[] = { 4, 4, 8, 8, 8, 8, 8, 4 };
	struct sqfs_dirent entries[16];
	struct stat root;
	struct stat status;
	size_t count = 0;
	size_t index;
	int fd;

	SKIP_TEST_IF(!image_present);
	TEST_SUCC(sqfs_mount("base_noI_noD.sqfs"));

	TEST_SUCC(sqfs_readdir("/", entries, 16, &count));
	TEST_RES(count, _ret == 8);
	for (index = 0; index < 8 && index < count; index++) {
		char path[SQFS_PATH_LEN];

		TEST_RES(strcmp(entries[index].name, names[index]), _ret == 0);
		TEST_RES(entries[index].type, _ret == types[index]);
		if (index == 1)
			continue;
		snprintf(path, sizeof(path), "/%.*s",
			 (int)sizeof(entries[index].name) - 1,
			 entries[index].name);
		TEST_SUCC(sqfs_lstat(path, &status));
		TEST_RES(entries[index].ino,
			 _ret == (unsigned long long)status.st_ino);
	}
	TEST_SUCC(sqfs_lstat("/", &root));
	TEST_RES(entries[0].ino, _ret == (unsigned long long)root.st_ino);
	TEST_RES(sqfs_stat_is("/sub", (S_IFDIR | 0750), 35, 2, 0, 0),
		 _ret == 0);
	TEST_RES(sqfs_owner_is("/sub", 1000, 1001), _ret == 0);

	fd = TEST_SUCC(open(SQFS_MOUNT_POINT "/f_4k.bin", O_RDONLY));
	TEST_SUCC(fstat(fd, &status));
	TEST_RES(S_ISREG(status.st_mode), _ret == 1);
	close(fd);
	TEST_ERRNO(sqfs_lstat("/absent.txt", &status), ENOENT);

	sqfs_umount();
}
END_TEST()

FN_TEST(file_reads)
{
	struct stat status;

	SKIP_TEST_IF(!image_present);
	TEST_SUCC(sqfs_mount("base_noI_noD.sqfs"));

	TEST_SUCC(sqfs_lstat("/f_empty.bin", &status));
	TEST_RES(status.st_size, _ret == 0);
	TEST_RES(status.st_blocks, _ret == 0);
	TEST_RES(sqfs_check_eof("/f_empty.bin", 0), _ret == 0);

	TEST_RES(sqfs_stat_is("/f_small.txt", (S_IFREG | 0600), 27, 1, 1, 0),
		 _ret == 0);
	TEST_RES(sqfs_owner_is("/f_small.txt", 1234, 5678), _ret == 0);
	TEST_RES(
		sqfs_check_digest(
			"/f_small.txt", 0, 27,
			"1ca2470998498e74f92f44062f9f9fc9b49fe8f9f0c205dbc1be1dd79552ec69"),
		_ret == 0);

	TEST_RES(sqfs_stat_is("/f_4k.bin", (S_IFREG | 0644), 4096, 1, 8, 0),
		 _ret == 0);
	TEST_RES(
		sqfs_check_digest(
			"/f_4k.bin", 0, 4096,
			"4e441a3533bb2c10cd5649981d395744213e09a336746b5a3458fee4057205ec"),
		_ret == 0);

	TEST_RES(sqfs_stat_is("/f_oneblock.bin", (S_IFREG | 0644), 100000, 1,
			      196, 0),
		 _ret == 0);
	TEST_RES(
		sqfs_check_digest(
			"/f_oneblock.bin", 0, 100000,
			"5e36f5cea4f178344affaa2b166010422f54e15171b43f374816075d477ee60e"),
		_ret == 0);
	TEST_RES(
		sqfs_check_digest(
			"/f_oneblock.bin", 99990, 10,
			"73f674c3a487160dd40470785ecf4907b4f1da46f941a6c58e4c133a6cc27eaa"),
		_ret == 0);
	TEST_RES(sqfs_check_eof("/f_oneblock.bin", 100000), _ret == 0);

	sqfs_umount();
}
END_TEST()

FN_TEST(fragment_reads)
{
	static const struct {
		const char *path;
		size_t size;
		const char *sha;
	} shared[] = {
		{ "/t_shared_a.txt", 100,
		  "c87efd8ee1c6706fea28a51e83eb504b3c950ffba15a853d33b7dbf2a0e54432" },
		{ "/t_shared_b.txt", 200,
		  "617f34e3ced5f6a9d7f715b7c3edfdce49b9b9f3e8419cb25c7160a06c1a22e6" },
		{ "/t_shared_c.txt", 300,
		  "04773f8726c81cafcfa1a09a82664b98b00d2021031a1715bca1154f2dad3472" },
	};
	size_t index;

	SKIP_TEST_IF(!image_present);
	TEST_SUCC(sqfs_mount("one_frag.sqfs"));

	for (index = 0; index < 3; index++)
		TEST_RES(sqfs_check_digest(shared[index].path, 0,
					   shared[index].size,
					   shared[index].sha),
			 _ret == 0);

	TEST_RES(sqfs_stat_is("/t_exact128k.bin", (S_IFREG | 0644),
			      SQFS_BLOCK_SIZE, 1, 256, 0),
		 _ret == 0);
	TEST_RES(
		sqfs_check_digest(
			"/t_exact128k.bin", 0, 131072,
			"3dd06684587124500e7b6998e9a6d1208a0543847fef5a5b429a87ee83423556"),
		_ret == 0);

	TEST_RES(sqfs_stat_is("/t_multi.bin", (S_IFREG | 0644), 267144, 1, 522,
			      0),
		 _ret == 0);
	TEST_RES(sqfs_check_digest("/t_multi.bin", 0, 267144,
				   SQFS_T_MULTI_SHA256),
		 _ret == 0);
	TEST_RES(
		sqfs_check_digest(
			"/t_multi.bin", 262144, 5000,
			"a6edd52356a8331c3175a419707e78abcd0fed3c5fd3e9755b2e16c65ee9204a"),
		_ret == 0);

	sqfs_umount();
}
END_TEST()

FN_TEST(sparse_reads)
{
	SKIP_TEST_IF(!image_present);

	TEST_SUCC(sqfs_mount("three_b4k_nofrag.sqfs"));
	TEST_RES(sqfs_stat_is("/f_hole100", (S_IFREG | 0644), 100, 1, 1, 0),
		 _ret == 0);
	TEST_RES(
		sqfs_check_digest(
			"/f_hole100", 0, 100,
			"cd00e292c5970d3c5e2f0ffa5171e555bc46bfc4faddfb4a418b6840b86e79a3"),
		_ret == 0);
	TEST_RES(sqfs_stat_is("/f_hole5000", (S_IFREG | 0644), 5000, 1, 1, 0),
		 _ret == 0);
	TEST_RES(sqfs_stat_is("/f_hole10000", (S_IFREG | 0644), 10000, 1, 1, 0),
		 _ret == 0);
	TEST_RES(sqfs_stat_is("/f_hole64k", (S_IFREG | 0644), 65536, 1, 1, 0),
		 _ret == 0);
	TEST_RES(
		sqfs_check_digest(
			"/f_hole64k", 0, 65536,
			"de2f256064a0af797747c2b97505dc0b9f3df0de4f489eac731c23ae9ca9cc31"),
		_ret == 0);
	TEST_RES(sqfs_stat_is("/f_hole100001", (S_IFREG | 0644), 100001, 1, 1,
			      0),
		 _ret == 0);
	TEST_RES(
		sqfs_check_digest(
			"/f_midhole16k", 0, 16384,
			"89a66fba3343a1b3bf1fc3f9e1ce594d6e84e7cab249db98a9d4b3ad18e81af3"),
		_ret == 0);
	TEST_RES(
		sqfs_check_digest(
			"/f_midhole16k", 4096, 8192,
			"9f1dcbc35c350d6027f98be0f5c8b43b42ca52b7604459c0c42be3aa88913d47"),
		_ret == 0);
	TEST_RES(
		sqfs_check_digest(
			"/f_tailhole16000", 12288, 3712,
			"70a7834e098e8d81833e84c7e1cdc0f45a075d86a919542beea3f9503a2ee6d1"),
		_ret == 0);
	TEST_RES(sqfs_check_digest("/f_bighole12m", 8388608, 4096,
				   ZERO_4K_SHA256),
		 _ret == 0);
	TEST_RES(sqfs_check_digest("/f_bighole12m", 12578816, 4096,
				   ZERO_4K_SHA256),
		 _ret == 0);
	sqfs_umount();

	TEST_SUCC(sqfs_mount("three_b1m_nofrag_hole5g.sqfs"));
	TEST_RES(sqfs_stat_is("/f_hole5g", (S_IFREG | 0644), 5368709120, 1, 1,
			      0),
		 _ret == 0);
	TEST_RES(sqfs_check_digest("/f_hole5g", 1073745920, 4096,
				   ZERO_4K_SHA256),
		 _ret == 0);
	sqfs_umount();
}
END_TEST()

FN_TEST(special_inodes)
{
	struct stat status;
	char target[32];
	ssize_t got;

	SKIP_TEST_IF(!image_present);
	TEST_SUCC(sqfs_mount("four_mixed.sqfs"));

	TEST_RES(sqfs_stat_is("/link", (S_IFLNK | 0777), 9, 1, 0, 0),
		 _ret == 0);
	got = TEST_SUCC(
		readlink(SQFS_MOUNT_POINT "/link", target, sizeof(target)));
	TEST_RES(got, _ret == 9);
	TEST_RES(strcmp(target, "plain.txt"), _ret == 0);
	memset(target, 0, sizeof(target));
	got = TEST_SUCC(readlink(SQFS_MOUNT_POINT "/link", target, 4));
	TEST_RES(got, _ret == 4);
	TEST_RES(memcmp(target, "plai", 4), _ret == 0);

	TEST_RES(sqfs_stat_is("/dev", 8612, 0, 1, 0, 1281), _ret == 0);
	TEST_RES(sqfs_stat_is("/ldev", 8612, 0, 1, 0, 1282), _ret == 0);
	TEST_RES(sqfs_stat_is("/fifo", 4516, 0, 1, 0, 0), _ret == 0);
	TEST_RES(sqfs_stat_is("/sock", 49645, 0, 1, 0, 0), _ret == 0);

	TEST_RES(sqfs_stat_is("/hard1.txt", (S_IFREG | 0644), 5, 2, 1, 0),
		 _ret == 0);
	{
		struct stat other;

		TEST_SUCC(sqfs_lstat("/hard1.txt", &status));
		TEST_SUCC(sqfs_lstat("/hard2.txt", &other));
		TEST_RES(status.st_ino, _ret == other.st_ino);
	}
	TEST_RES(sqfs_stat_is("/sparse.bin", (S_IFREG | 0644), 100, 1, 1, 0),
		 _ret == 0);

	sqfs_umount();
}
END_TEST()

FN_TEST(xattrs)
{
	char list[128];
	char hex[SQFS_SHA256_HEX_LEN];
	char value[1024];
	ssize_t got;
	size_t index;
	int entries;

	SKIP_TEST_IF(!image_present);
	TEST_SUCC(sqfs_mount("four_mixed.sqfs"));

	got = TEST_SUCC(llistxattr(SQFS_MOUNT_POINT "/a.txt", NULL, 0));
	TEST_RES(got, _ret == 72);
	got = TEST_SUCC(
		llistxattr(SQFS_MOUNT_POINT "/a.txt", list, sizeof(list)));
	TEST_RES(got, _ret == 72);
	sqfs_sha256_hex(list, 72, hex);
	TEST_RES(
		strcmp(hex,
		       "938179d41fd863cdef701c9cb7674543d2b4ae811c5ff952f1c84567f3466db5"),
		_ret == 0);
	entries = 0;
	for (index = 0; index < 72; index++)
		entries += list[index] == '\0';
	TEST_RES(entries, _ret == 5);

	got = TEST_SUCC(sqfs_listxattr_as_nobody("/a.txt", NULL, 0));
	TEST_RES(got, _ret == 49);
	got = TEST_SUCC(sqfs_listxattr_as_nobody("/a.txt", list, sizeof(list)));
	TEST_RES(got, _ret == 49);
	sqfs_sha256_hex(list, 49, hex);
	TEST_RES(
		strcmp(hex,
		       "44bb70e4a49b856faf151f43362d5a6572fe5536275997da3bb96d3b1c26824a"),
		_ret == 0);
	TEST_RES(memmem(list, 49, "trusted.", 8), _ret == NULL);

	got = TEST_SUCC(lgetxattr(SQFS_MOUNT_POINT "/a.txt", "user.short",
				  value, sizeof(value)));
	TEST_RES(got, _ret == 5);
	TEST_RES(memcmp(value, "hello", 5), _ret == 0);
	got = TEST_SUCC(lgetxattr(SQFS_MOUNT_POINT "/a.txt", "user.empty",
				  value, sizeof(value)));
	TEST_RES(got, _ret == 0);
	got = TEST_SUCC(lgetxattr(SQFS_MOUNT_POINT "/a.txt", "user.long", value,
				  sizeof(value)));
	TEST_RES(got, _ret == 900);
	sqfs_sha256_hex(value, 900, hex);
	TEST_RES(
		strcmp(hex,
		       "2520d335c1c4d8218536509da5f898a0c55090b45dbab8f234f24b008434cd9a"),
		_ret == 0);
	TEST_ERRNO(lgetxattr(SQFS_MOUNT_POINT "/a.txt", "user.nope", value,
			     sizeof(value)),
		   ENODATA);

	TEST_RES(sqfs_stat_is("/a.txt", (S_IFREG | 0644), 6, 1, 3, 0),
		 _ret == 0);
	TEST_RES(sqfs_stat_is("/longselinux.txt", (S_IFREG | 0644), 2, 1, 2, 0),
		 _ret == 0);

	TEST_ERRNO(lsetxattr(SQFS_MOUNT_POINT "/a.txt", "user.new", "hello", 5,
			     0),
		   EROFS);
	TEST_ERRNO(lremovexattr(SQFS_MOUNT_POINT "/a.txt", "user.short"),
		   EROFS);

	sqfs_umount();
}
END_TEST()

/*
 * LZ4 corpus: the same content read through the LZ4-typed images. The 128 KiB
 * fragment image checks content and EOF at the corpus block size, the 4 KiB and
 * 1 MiB images check compressed data blocks whose decoded output must reach the
 * full block size, the lz4hc image checks the options-flags variant, and the
 * mixed image checks a multi-metadata-block directory tree plus uncompressed
 * inode metadata (-noI).
 */
FN_TEST(lz4_reads)
{
	static const struct {
		const char *path;
		size_t size;
		const char *sha;
	} shared[] = {
		{ "/t_shared_a.txt", 100,
		  "c87efd8ee1c6706fea28a51e83eb504b3c950ffba15a853d33b7dbf2a0e54432" },
		{ "/t_shared_b.txt", 200,
		  "617f34e3ced5f6a9d7f715b7c3edfdce49b9b9f3e8419cb25c7160a06c1a22e6" },
		{ "/t_shared_c.txt", 300,
		  "04773f8726c81cafcfa1a09a82664b98b00d2021031a1715bca1154f2dad3472" },
	};
	static struct sqfs_dirent entries[512];
	struct statfs fs;
	struct stat status;
	size_t count;
	size_t index;
	size_t visible;

	SKIP_TEST_IF(!image_present);

	/* L-01..L-03: 128 KiB blocks with one fragment block. */
	TEST_SUCC(sqfs_mount("lz4_one_frag.sqfs"));
	TEST_SUCC(statfs(SQFS_MOUNT_POINT, &fs));
	TEST_RES(fs.f_bsize, _ret == SQFS_BLOCK_SIZE);
	TEST_RES(sqfs_stat_is("/t_multi.bin", (S_IFREG | 0644), 267144, 1, 522,
			      0),
		 _ret == 0);
	TEST_RES(sqfs_check_digest("/t_multi.bin", 0, 267144,
				   SQFS_T_MULTI_SHA256),
		 _ret == 0);
	TEST_RES(
		sqfs_check_digest(
			"/t_multi.bin", 262144, 5000,
			"a6edd52356a8331c3175a419707e78abcd0fed3c5fd3e9755b2e16c65ee9204a"),
		_ret == 0);
	TEST_RES(sqfs_check_eof("/t_multi.bin", 267144), _ret == 0);
	for (index = 0; index < 3; index++)
		TEST_RES(sqfs_check_digest(shared[index].path, 0,
					   shared[index].size,
					   shared[index].sha),
			 _ret == 0);
	TEST_RES(sqfs_stat_is("/t_empty.bin", (S_IFREG | 0644), 0, 1, 0, 0),
		 _ret == 0);
	TEST_RES(sqfs_check_eof("/t_empty.bin", 0), _ret == 0);
	TEST_SUCC(sqfs_readdir("/", entries, 512, &count));
	TEST_RES(count, _ret == 8);
	sqfs_umount();

	/* L-06: the lz4hc options flags change only the options word. */
	TEST_SUCC(sqfs_mount("lz4_hc_one_frag.sqfs"));
	TEST_RES(sqfs_check_digest("/t_multi.bin", 0, 267144,
				   SQFS_T_MULTI_SHA256),
		 _ret == 0);
	TEST_RES(sqfs_check_digest("/t_shared_c.txt", 0, 300, shared[2].sha),
		 _ret == 0);
	sqfs_umount();

	/* L-04: 4 KiB compressed data blocks, no fragments. */
	TEST_SUCC(sqfs_mount("lz4_b4k_holes.sqfs"));
	TEST_SUCC(statfs(SQFS_MOUNT_POINT, &fs));
	TEST_RES(fs.f_bsize, _ret == 4096);
	TEST_RES(sqfs_check_fill("/f_eof5000", 0, 5000, 'E'), _ret == 0);
	TEST_RES(sqfs_check_eof("/f_eof5000", 5000), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_midhole16k", 0, 4096, 'M'), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_midhole16k", 4096, 8192, 0), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_midhole16k", 12288, 4096, 'N'), _ret == 0);
	sqfs_umount();

	/* L-05: 1 MiB compressed data blocks; the decode must span 1 MiB. */
	TEST_SUCC(sqfs_mount("lz4_b1m_holes.sqfs"));
	TEST_SUCC(statfs(SQFS_MOUNT_POINT, &fs));
	TEST_RES(fs.f_bsize, _ret == 1048576);
	TEST_RES(sqfs_check_fill("/f_bighole12m", 0, 4096, 'G'), _ret == 0);
	TEST_RES(sqfs_check_fill("/f_bighole12m", 1048576, 4096, 0), _ret == 0);
	TEST_RES(sqfs_check_eof("/f_bighole12m", 12582912), _ret == 0);
	sqfs_umount();

	/*
	 * L-07 and the metadata half of L-08: the inode metadata is stored
	 * uncompressed (-noI), while the directory metadata and the data blocks
	 * are LZ4. The 400-entry directory therefore crosses metadata blocks.
	 */
	TEST_SUCC(sqfs_mount("lz4_mixed.sqfs"));
	TEST_SUCC(statfs(SQFS_MOUNT_POINT, &fs));
	TEST_RES(fs.f_bsize, _ret == 4096);
	TEST_SUCC(sqfs_readdir("/bigdir", entries, 512, &count));
	visible = 0;
	for (index = 0; index < count; index++) {
		if (strcmp(entries[index].name, ".") != 0 &&
		    strcmp(entries[index].name, "..") != 0)
			visible++;
	}
	TEST_RES(visible, _ret == 400);
	TEST_RES(sqfs_check_text("/bigdir/d399", "e\n", 2), _ret == 0);
	TEST_RES(sqfs_check_text("/a.txt", "alpha\n", 6), _ret == 0);
	TEST_RES(lstat(SQFS_MOUNT_POINT "/a.txt", &status), _ret == 0);
	TEST_RES(status.st_size, _ret == 6);
	TEST_RES((unsigned int)status.st_mode, _ret == (S_IFREG | 0644));
	sqfs_umount();
}
END_TEST()

static int sqfs_build_large_entry_path(char *out, size_t capacity,
				       const char *dir, unsigned int index)
{
	int prefix_len = snprintf(out, capacity, "%s/e%04u_", dir, index);

	if (prefix_len < 0 || (size_t)prefix_len + 234 + 1 > capacity) {
		errno = ENAMETOOLONG;
		return -1;
	}
	memset(out + prefix_len, 'x', 234);
	out[prefix_len + 234] = '\0';
	return 0;
}

/*
 * Walks an open directory stream to EOF, counting non-dot entries and
 * capturing the telldir() position immediately before the 100th and 250th
 * non-dot entries so a subsequent seekdir() lands on those exact names.
 */
static int sqfs_scan_large_dir(DIR *dir, long *off100, char *name100,
			       long *off250, char *name250, size_t cap,
			       size_t *total_out)
{
	struct dirent *entry;
	size_t total = 0;

	*off100 = -1;
	*off250 = -1;
	name100[0] = '\0';
	name250[0] = '\0';
	for (;;) {
		long pos = telldir(dir);

		if (pos < 0)
			return -1;
		errno = 0;
		entry = readdir(dir);
		if (entry == NULL)
			break;
		if (strcmp(entry->d_name, ".") == 0 ||
		    strcmp(entry->d_name, "..") == 0)
			continue;
		total++;
		if (total == 100) {
			*off100 = pos;
			snprintf(name100, cap, "%.*s", (int)cap - 1,
				 entry->d_name);
		} else if (total == 250) {
			*off250 = pos;
			snprintf(name250, cap, "%.*s", (int)cap - 1,
				 entry->d_name);
		}
	}
	if (errno != 0)
		return -1;
	*total_out = total;
	errno = 0;
	return 0;
}

static int sqfs_read_from_seek(DIR *dir, long offset, char *first_name,
			       size_t cap, size_t *remaining_out)
{
	struct dirent *entry;
	size_t remaining = 0;

	seekdir(dir, offset);
	first_name[0] = '\0';
	for (;;) {
		errno = 0;
		entry = readdir(dir);
		if (entry == NULL)
			break;
		if (strcmp(entry->d_name, ".") == 0 ||
		    strcmp(entry->d_name, "..") == 0)
			continue;
		if (remaining == 0)
			snprintf(first_name, cap, "%.*s", (int)cap - 1,
				 entry->d_name);
		remaining++;
	}
	if (errno != 0)
		return -1;
	*remaining_out = remaining;
	errno = 0;
	return 0;
}

static int sqfs_count_non_dot(const char *relative, size_t *count_out)
{
	char path[SQFS_PATH_LEN];
	struct dirent *entry;
	size_t count = 0;
	DIR *dir;

	if (sqfs_path(path, sizeof(path), relative) != 0)
		return -1;
	dir = opendir(path);
	if (dir == NULL)
		return -1;
	for (;;) {
		errno = 0;
		entry = readdir(dir);
		if (entry == NULL)
			break;
		if (strcmp(entry->d_name, ".") != 0 &&
		    strcmp(entry->d_name, "..") != 0)
			count++;
	}
	if (errno != 0) {
		int saved = errno;

		closedir(dir);
		errno = saved;
		return -1;
	}
	if (closedir(dir) != 0)
		return -1;
	*count_out = count;
	errno = 0;
	return 0;
}

static long long sqfs_elapsed_us(const struct timespec *start,
				 const struct timespec *end)
{
	return (long long)(end->tv_sec - start->tv_sec) * 1000000LL +
	       (long long)(end->tv_nsec - start->tv_nsec) / 1000LL;
}

FN_TEST(large_dir_and_mmap)
{
	static const char *const mmap_dirs[] = { "/", "/medium", "/large" };
	static const struct {
		const char *dir;
		unsigned int indices[3];
		unsigned int missing;
	} lookup_cases[] = {
		{ "/large", { 0, 150, 299 }, 300 },
		{ "/medium", { 0, 100, 199 }, 200 },
	};
	char path[SQFS_PATH_LEN];
	struct stat status;
	long long cold_us = 0;
	long long warm_total_us = 0;
	size_t index;
	size_t round;
	DIR *dir;

	SKIP_TEST_IF(!image_present);
	TEST_SUCC(sqfs_mount("large_dir.sqfs"));

	TEST_SUCC(sqfs_lstat("/large", &status));
	TEST_RES(status.st_size - 3, _ret > 65536);
	TEST_SUCC(sqfs_lstat("/medium", &status));
	TEST_RES(status.st_size - 3, _ret <= 65536 && _ret > 40000);

	for (index = 0; index < 3; index++) {
		int fd;

		TEST_SUCC(sqfs_path(path, sizeof(path), mmap_dirs[index]));
		fd = TEST_SUCC(open(path, O_RDONLY | O_DIRECTORY));
		if (fd >= 0) {
			TEST(mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, fd, 0),
			     ENODEV, _ret == MAP_FAILED);
			TEST_SUCC(close(fd));
		}
	}

	for (index = 0; index < 2; index++) {
		size_t k;

		for (k = 0; k < 3; k++) {
			TEST_SUCC(sqfs_build_large_entry_path(
				path, sizeof(path), lookup_cases[index].dir,
				lookup_cases[index].indices[k]));
			TEST_SUCC(sqfs_lstat(path, &status));
			TEST_RES(S_ISREG(status.st_mode), _ret == 1);
		}
		TEST_SUCC(sqfs_build_large_entry_path(
			path, sizeof(path), lookup_cases[index].dir,
			lookup_cases[index].missing));
		TEST_ERRNO(sqfs_lstat(path, &status), ENOENT);
		snprintf(path, sizeof(path), "%s/e0000",
			 lookup_cases[index].dir);
		TEST_ERRNO(sqfs_lstat(path, &status), ENOENT);
		snprintf(path, sizeof(path), "%s/z_missing",
			 lookup_cases[index].dir);
		TEST_ERRNO(sqfs_lstat(path, &status), ENOENT);
	}

	TEST_SUCC(sqfs_path(path, sizeof(path), "/large"));
	dir = TEST_RES(opendir(path), _ret != NULL);
	if (dir != NULL) {
		long off100 = -1;
		long off250 = -1;
		char name100[SQFS_DIRENT_NAME_LEN];
		char name250[SQFS_DIRENT_NAME_LEN];
		char resumed[SQFS_DIRENT_NAME_LEN];
		size_t total = 0;
		size_t remaining = 0;

		TEST_SUCC(sqfs_scan_large_dir(dir, &off100, name100, &off250,
					      name250, sizeof(name100),
					      &total));
		TEST_RES(total, _ret == 300);
		TEST_RES(off100, _ret >= 0);
		TEST_RES(off250, _ret >= 0);

		TEST_SUCC(sqfs_read_from_seek(dir, off100, resumed,
					      sizeof(resumed), &remaining));
		TEST_RES(strcmp(resumed, name100), _ret == 0);
		TEST_RES(remaining, _ret == 201);

		TEST_SUCC(sqfs_read_from_seek(dir, off250, resumed,
					      sizeof(resumed), &remaining));
		TEST_RES(strcmp(resumed, name250), _ret == 0);
		TEST_RES(remaining, _ret == 51);

		TEST_SUCC(closedir(dir));
	}

	/* Remount so round 0 measures a cold cache before the 19 warm rounds. */
	sqfs_umount();
	TEST_SUCC(sqfs_mount("large_dir.sqfs"));

	for (round = 0; round < 20; round++) {
		struct timespec t0;
		struct timespec t1;
		size_t count = 0;
		long long us;
		int rc_t0;
		int rc;
		int rc_t1;

		rc_t0 = clock_gettime(CLOCK_MONOTONIC, &t0);
		rc = sqfs_count_non_dot("/large", &count);
		rc_t1 = clock_gettime(CLOCK_MONOTONIC, &t1);
		TEST_RES(rc_t0, _ret == 0);
		TEST_RES(rc, _ret == 0);
		TEST_RES(rc_t1, _ret == 0);
		TEST_RES(count, _ret == 300);
		us = sqfs_elapsed_us(&t0, &t1);
		if (round == 0)
			cold_us = us;
		else
			warm_total_us += us;
	}
	fprintf(stderr,
		"SQUASHFS PERF large_dir_readdir cold_us=%lld warm_rounds=19 warm_total_us=%lld warm_avg_us=%lld\n",
		cold_us, warm_total_us, warm_total_us / 19);

	sqfs_umount();
}
END_TEST()
