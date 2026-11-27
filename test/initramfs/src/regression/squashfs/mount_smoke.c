// SPDX-License-Identifier: MPL-2.0

/*
 * Slice-zero squashfs mount smoke test.
 *
 * The QEMU harness attaches corpus/images/base_gzip_nofrag.sqfs as a
 * virtio-blk device (serial=vsqfs).  This test locates that device by the
 * squashfs magic, mounts it read-only, and checks the root inode, the root
 * directory listing, and the contents of /f_root.txt against
 * corpus/manifests/expectations_zero.json and
 * corpus/manifests/reference/inode_types.txt.
 *
 * The test skips without an attached image, so a plain regression run stays
 * green; the host-side run_smoke.sh still requires the PASS lines below.
 *
 * Every check prints one PASS line.  The first failing check prints one FAIL
 * line naming its case id and exits non-zero, so the first failure point is
 * preserved verbatim.
 */

#define _GNU_SOURCE

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <unistd.h>

#define MOUNT_POINT "/squashfs"
#define ROOT_INO 8u
#define ROOT_MODE 16877u /* 0o40755: directory, 0755 */
#define ROOT_NLINK 3u
#define ROOT_SIZE 120

#define ROOT_FILE "root file\n"
#define ROOT_FILE_SIZE 10

struct linux_dirent64 {
	uint64_t d_ino;
	int64_t d_off;
	unsigned short d_reclen;
	unsigned char d_type;
	char d_name[];
};

struct expected_entry {
	const char *name;
	uint64_t ino;
	unsigned char type;
};

static const struct expected_entry ROOT_ENTRIES[] = {
	{ ".", 8, DT_DIR },
	{ "..", 9, DT_DIR },
	{ "f_4k.bin", 1, DT_REG },
	{ "f_empty.bin", 2, DT_REG },
	{ "f_oneblock.bin", 3, DT_REG },
	{ "f_root.txt", 4, DT_REG },
	{ "f_small.txt", 5, DT_REG },
	{ "sub", 6, DT_DIR },
};

#define NR_ROOT_ENTRIES (sizeof(ROOT_ENTRIES) / sizeof(ROOT_ENTRIES[0]))

static void fail(const char *case_id, const char *check, const char *fmt, ...)
	__attribute__((noreturn));
static void pass(const char *case_id, const char *check, const char *fmt, ...);

static void fail(const char *case_id, const char *check, const char *fmt, ...)
{
	va_list ap;

	fprintf(stderr, "FAIL %s %s: ", case_id, check);
	va_start(ap, fmt);
	vfprintf(stderr, fmt, ap);
	va_end(ap);
	fputc('\n', stderr);
	exit(1);
}

static void pass(const char *case_id, const char *check, const char *fmt, ...)
{
	va_list ap;

	printf("PASS %s %s: ", case_id, check);
	va_start(ap, fmt);
	vprintf(fmt, ap);
	va_end(ap);
	fputc('\n', stdout);
	fflush(stdout);
}

/* Locates the attached image by its on-disk magic ("hsqs"), not by QEMU order. */
static int find_squashfs_device(char *path, size_t path_len)
{
	int letter;

	for (letter = 'a'; letter <= 'z'; letter++) {
		char magic[4];
		ssize_t nread;
		int fd;

		snprintf(path, path_len, "/dev/vd%c", letter);
		fd = open(path, O_RDONLY);
		if (fd < 0)
			continue;
		nread = pread(fd, magic, sizeof(magic), 0);
		close(fd);
		if (nread == (ssize_t)sizeof(magic) &&
		    memcmp(magic, "hsqs", sizeof(magic)) == 0)
			return 0;
	}

	return -1;
}

static void check_root_stat(void)
{
	struct stat st;

	if (stat(MOUNT_POINT, &st) != 0)
		fail("cz01-005", "root stat", "stat(%s): %s", MOUNT_POINT,
		     strerror(errno));
	if (!S_ISDIR(st.st_mode))
		fail("cz01-005", "root stat", "st_mode 0%o is not a directory",
		     (unsigned int)st.st_mode);
	if ((unsigned long long)st.st_ino != ROOT_INO)
		fail("cz01-005", "root stat", "st_ino=%llu, expected %u",
		     (unsigned long long)st.st_ino, ROOT_INO);
	if ((unsigned int)st.st_mode != ROOT_MODE)
		fail("cz01-005", "root stat", "st_mode=0%o, expected 0%o",
		     (unsigned int)st.st_mode, ROOT_MODE);
	if ((unsigned long long)st.st_nlink != ROOT_NLINK)
		fail("cz01-005", "root stat", "st_nlink=%llu, expected %u",
		     (unsigned long long)st.st_nlink, ROOT_NLINK);
	if ((long long)st.st_size != ROOT_SIZE)
		fail("cz01-005", "root stat", "st_size=%lld, expected %d",
		     (long long)st.st_size, ROOT_SIZE);

	pass("cz01-005", "root stat", "ino=%llu mode=0%o nlink=%llu size=%lld",
	     (unsigned long long)st.st_ino, (unsigned int)st.st_mode,
	     (unsigned long long)st.st_nlink, (long long)st.st_size);
}

static void check_root_readdir(void)
{
	char buf[4096];
	unsigned int index = 0;
	int fd;

	fd = open(MOUNT_POINT, O_RDONLY | O_DIRECTORY);
	if (fd < 0)
		fail("cz01-009", "root readdir", "open(%s): %s", MOUNT_POINT,
		     strerror(errno));

	for (;;) {
		int nread;
		int pos;

		nread = syscall(SYS_getdents64, fd, buf, sizeof(buf));
		if (nread < 0)
			fail("cz01-009", "root readdir", "getdents64: %s",
			     strerror(errno));
		if (nread == 0)
			break;

		for (pos = 0; pos < nread;) {
			struct linux_dirent64 *entry =
				(struct linux_dirent64 *)(buf + pos);
			const struct expected_entry *expected;
			const char *case_id;
			size_t name_len;

			if (entry->d_reclen <
				    offsetof(struct linux_dirent64, d_name) +
					    1 ||
			    pos + entry->d_reclen > nread)
				fail("cz01-014", "root readdir",
				     "malformed dirent at index %u", index);
			name_len = entry->d_reclen -
				   offsetof(struct linux_dirent64, d_name);
			if (memchr(entry->d_name, '\0', name_len) == NULL)
				fail("cz01-014", "root readdir",
				     "dirent at index %u is not NUL-terminated",
				     index);
			if (index >= NR_ROOT_ENTRIES)
				fail("cz01-014", "root readdir",
				     "unexpected extra entry '%s'",
				     entry->d_name);

			case_id = index < 2 ? "cz01-009" : "cz01-011";
			expected = &ROOT_ENTRIES[index];
			if (strcmp(entry->d_name, expected->name) != 0)
				fail(case_id, "root readdir",
				     "entry %u is '%s', expected '%s'", index,
				     entry->d_name, expected->name);
			if (entry->d_ino != expected->ino)
				fail(case_id, "root readdir",
				     "entry '%s' d_ino=%llu, expected %llu",
				     expected->name,
				     (unsigned long long)entry->d_ino,
				     (unsigned long long)expected->ino);
			if ((unsigned int)entry->d_type !=
			    (unsigned int)expected->type)
				fail(case_id, "root readdir",
				     "entry '%s' d_type=%u, expected %u",
				     expected->name,
				     (unsigned int)entry->d_type,
				     (unsigned int)expected->type);

			index++;
			pos += entry->d_reclen;
		}
	}

	close(fd);

	if (index < 2)
		fail("cz01-009", "root readdir",
		     "only %u entries; '.' and '..' are not both present",
		     index);
	if (index != NR_ROOT_ENTRIES)
		fail("cz01-014", "root readdir", "%u entries, expected %zu",
		     index, NR_ROOT_ENTRIES);

	pass("cz01-009", "root readdir dot entries",
	     "'.' ino=%llu type=%u; '..' ino=%llu type=%u",
	     (unsigned long long)ROOT_ENTRIES[0].ino,
	     (unsigned int)ROOT_ENTRIES[0].type,
	     (unsigned long long)ROOT_ENTRIES[1].ino,
	     (unsigned int)ROOT_ENTRIES[1].type);
	pass("cz01-011", "root readdir stored entries",
	     "%zu entries in disk order with manifest d_type/d_ino",
	     NR_ROOT_ENTRIES - 2);
	pass("cz01-014", "root readdir entry set",
	     "%zu entries match expectations_zero.json and inode_types.txt",
	     NR_ROOT_ENTRIES);
}

static void check_entry_inodes(void)
{
	unsigned int i;

	for (i = 2; i < NR_ROOT_ENTRIES; i++) {
		const struct expected_entry *expected = &ROOT_ENTRIES[i];
		char path[512];
		struct stat st;

		snprintf(path, sizeof(path), "%s/%s", MOUNT_POINT,
			 expected->name);
		if (stat(path, &st) != 0)
			fail("cz01-012", "readdir/stat inode match",
			     "stat(%s): %s", path, strerror(errno));
		if ((unsigned long long)st.st_ino != expected->ino)
			fail("cz01-012", "readdir/stat inode match",
			     "'%s' d_ino=%llu but st_ino=%llu", expected->name,
			     (unsigned long long)expected->ino,
			     (unsigned long long)st.st_ino);
		if (expected->type == DT_DIR && !S_ISDIR(st.st_mode))
			fail("cz01-012", "readdir/stat inode match",
			     "'%s' is DT_DIR but mode 0%o is not a directory",
			     expected->name, (unsigned int)st.st_mode);
		if (expected->type == DT_REG && !S_ISREG(st.st_mode))
			fail("cz01-012", "readdir/stat inode match",
			     "'%s' is DT_REG but mode 0%o is not a regular file",
			     expected->name, (unsigned int)st.st_mode);
	}

	pass("cz01-012", "readdir/stat inode match",
	     "%zu stored entries have d_ino == st_ino and matching type",
	     NR_ROOT_ENTRIES - 2);
}

static void check_root_file_read(void)
{
	char buf[32];
	ssize_t nread;
	int fd;

	fd = open(MOUNT_POINT "/f_root.txt", O_RDONLY);
	if (fd < 0)
		fail("cz01-001", "read /f_root.txt", "open: %s",
		     strerror(errno));
	nread = read(fd, buf, sizeof(buf));
	if (nread != ROOT_FILE_SIZE)
		fail("cz01-001", "read /f_root.txt",
		     "read returned %lld bytes, expected %d", (long long)nread,
		     ROOT_FILE_SIZE);
	if (memcmp(buf, ROOT_FILE, ROOT_FILE_SIZE) != 0)
		fail("cz01-001", "read /f_root.txt",
		     "content differs from the manifest-backed 10 bytes");
	nread = read(fd, buf, sizeof(buf));
	if (nread != 0)
		fail("cz01-001", "read /f_root.txt",
		     "second read returned %lld bytes, expected EOF",
		     (long long)nread);
	close(fd);

	pass("cz01-001", "read /f_root.txt",
	     "%d bytes match sha256 in expectations_zero.json", ROOT_FILE_SIZE);
}

int main(void)
{
	char device[32];

	if (find_squashfs_device(device, sizeof(device)) != 0) {
		printf("SKIP cz01-001 locate device: no squashfs image attached\n");
		return 0;
	}
	pass("cz01-001", "locate device", "%s has squashfs magic", device);

	if (mkdir(MOUNT_POINT, 0755) != 0 && errno != EEXIST)
		fail("cz01-001", "mount", "mkdir(%s): %s", MOUNT_POINT,
		     strerror(errno));
	if (mount(device, MOUNT_POINT, "squashfs", MS_RDONLY, NULL) != 0)
		fail("cz01-001", "mount", "mount(%s, %s, squashfs): %s", device,
		     MOUNT_POINT, strerror(errno));
	pass("cz01-001", "mount", "%s mounted on %s read-only", device,
	     MOUNT_POINT);

	check_root_stat();
	check_root_readdir();
	check_entry_inodes();
	check_root_file_read();

	if (umount(MOUNT_POINT) != 0)
		fail("cz01-001", "umount", "umount(%s): %s", MOUNT_POINT,
		     strerror(errno));
	pass("cz01-001", "umount", "%s unmounted", MOUNT_POINT);

	printf("All squashfs smoke tests passed.\n");
	return 0;
}
