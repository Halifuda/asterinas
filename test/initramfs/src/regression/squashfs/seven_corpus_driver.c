// SPDX-License-Identifier: MPL-2.0

/*
 * Slice-seven (malformed image) corpus driver (Asterinas side).
 *
 * matrix_batch_seven.c includes this file and calls seven_corpus_main().
 * The slice-four driver is pulled in unchanged for its mount helpers,
 * SHA-256, errno table, list/get/stat4/names ops and the 10 s alarm handler,
 * so this file only adds the three operations the slice-seven matrix needs:
 *
 *   pread_errno_at:<path>:<offset>:<E>
 *       pread(2) one byte at offset must fail with E.  Used for the sparse
 *       page plus corrupted later block-list metadata combination (M-10).
 *   readdir_errno:<path>:<bufsize>:<E>
 *       getdents64(2) with a small buffer emits the entries before the
 *       damaged one and then fails with E.  The small buffer is what makes
 *       "the entries before the bad one are unaffected" observable, because
 *       a syscall that returns EIO discards its own partial buffer.  Used
 *       for the non-UTF-8 name (M-06) and the out-of-range inode number
 *       (M-07).
 *   special_read:<path>
 *       open(2) with O_RDONLY|O_NONBLOCK, then read(2) with a non-zero
 *       length, a zero length and a non-zero length again.  Used for the
 *       FIFO/block/character inodes (M-20): no panic, three zero results, no
 *       errno.  A socket open fails with ENXIO before Inode::open (M-21);
 *       the driver prints open=-1 and -1 for the unreachable reads, and
 *       returns success for ENXIO so the verifier can compare that
 *       expectation.  The whole operation is under the 10 s alarm; a hang
 *       is a failure (the handler exits 124).
 *
 * The other ops (mount_errno, stat, stat_errno, stat4, pread, pread_errno,
 * readdir, lookup, lookup_errno, list, list_errno, get_errno, names) come
 * from four_corpus_driver.c and zero_corpus_impl.c unchanged.
 */

#define _GNU_SOURCE

#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "four_corpus_driver.c"

#define SEVEN_OP_COPY 512

static int s7_pread_errno_at(int argc, char **argv)
{
	char *parts[MAX_PARTS];
	char op_copy[SEVEN_OP_COPY];
	char path[MAX_PATH_LEN];
	char byte;
	long long offset;
	int nparts;
	int want;
	int fd;
	int err;

	if (argc != 4)
		return 2;
	if (strlen(argv[3]) >= sizeof(op_copy))
		return 2;
	strcpy(op_copy, argv[3]);
	nparts = split_parts(op_copy, parts);
	if (nparts != 4)
		return 2;
	if (path_join(path, argv[2], parts[1]) != 0)
		return 2;
	offset = strtoll(parts[2], NULL, 0);
	want = errno_by_name(parts[3]);

	if (mount_image(argv[1], argv[2]) != 0) {
		printf("mount rc=-1 errno=%d\n", errno);
		return 2;
	}
	printf("mount rc=0\n");

	fd = open(path, O_RDONLY);
	if (fd < 0) {
		err = errno;
		printf("pread_at path=%s offset=%lld errno=%d want=%d\n", path,
		       offset, err, want);
		unmount_image(argv[2]);
		return err == want ? 0 : 1;
	}
	f4_arm_alarm();
	if (pread(fd, &byte, 1, (off_t)offset) < 0) {
		err = errno;
		disf4_arm_alarm();
		printf("pread_at path=%s offset=%lld errno=%d want=%d\n", path,
		       offset, err, want);
		close(fd);
		unmount_image(argv[2]);
		return err == want ? 0 : 1;
	}
	disf4_arm_alarm();
	printf("pread_at path=%s offset=%lld errno=0 want=%d\n", path, offset,
	       want);
	close(fd);
	unmount_image(argv[2]);
	return 1;
}

static int s7_readdir_errno(int argc, char **argv)
{
	char *parts[MAX_PARTS];
	char op_copy[SEVEN_OP_COPY];
	char path[MAX_PATH_LEN];
	char buf[512];
	size_t bufsize;
	unsigned long entries = 0;
	int nparts;
	int want;
	int fd;

	if (argc != 4)
		return 2;
	if (strlen(argv[3]) >= sizeof(op_copy))
		return 2;
	strcpy(op_copy, argv[3]);
	nparts = split_parts(op_copy, parts);
	if (nparts != 4)
		return 2;
	if (path_join(path, argv[2], parts[1]) != 0)
		return 2;
	bufsize = (size_t)strtoul(parts[2], NULL, 0);
	if (bufsize == 0 || bufsize > sizeof(buf))
		return 2;
	want = errno_by_name(parts[3]);

	if (mount_image(argv[1], argv[2]) != 0) {
		printf("mount rc=-1 errno=%d\n", errno);
		return 2;
	}
	printf("mount rc=0\n");

	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		printf("readdir path=%s rc=-1 errno=%d want=%d entries=0\n",
		       path, errno, want);
		unmount_image(argv[2]);
		return 1;
	}
	f4_arm_alarm();
	for (;;) {
		long n = syscall(SYS_getdents64, fd, buf, bufsize);
		long pos = 0;

		if (n < 0) {
			int err = errno;

			disf4_arm_alarm();
			printf("readdir path=%s rc=-1 errno=%d want=%d "
			       "entries=%lu\n",
			       path, err, want, entries);
			close(fd);
			unmount_image(argv[2]);
			return err == want ? 0 : 1;
		}
		if (n == 0)
			break;
		while (pos < n) {
			struct linux_dirent64 *de =
				(struct linux_dirent64 *)(buf + pos);

			printf("ent name=%s ino=%llu type=%u\n", de->d_name,
			       (unsigned long long)de->d_ino,
			       (unsigned)de->d_type);
			entries++;
			pos += de->d_reclen;
		}
	}
	disf4_arm_alarm();
	printf("readdir path=%s rc=0 eof=1 entries=%lu\n", path, entries);
	close(fd);
	unmount_image(argv[2]);
	return 1;
}

static int s7_special_read(int argc, char **argv)
{
	char *parts[MAX_PARTS];
	char op_copy[SEVEN_OP_COPY];
	char path[MAX_PATH_LEN];
	char buf[4096];
	ssize_t read1;
	ssize_t read2;
	ssize_t read3;
	int nparts;
	int err = 0;
	int fd;

	if (argc != 4)
		return 2;
	if (strlen(argv[3]) >= sizeof(op_copy))
		return 2;
	strcpy(op_copy, argv[3]);
	nparts = split_parts(op_copy, parts);
	if (nparts != 2)
		return 2;
	if (path_join(path, argv[2], parts[1]) != 0)
		return 2;

	if (mount_image(argv[1], argv[2]) != 0) {
		printf("mount rc=-1 errno=%d\n", errno);
		return 2;
	}
	printf("mount rc=0\n");

	f4_arm_alarm();
	fd = open(path, O_RDONLY | O_NONBLOCK);
	if (fd < 0) {
		err = errno;
		disf4_arm_alarm();
		printf("special path=%s open=-1 read1=-1 read2=-1 read3=-1 "
		       "errno=%d\n",
		       path, err);
		unmount_image(argv[2]);
		// M-21: a socket open fails with ENXIO before Inode::open.  The
		// verifier owns the errno comparison, so ENXIO is not a driver
		// failure; any other open error still is.
		return err == ENXIO ? 0 : 1;
	}
	read1 = read(fd, buf, sizeof(buf));
	if (read1 < 0)
		err = errno;
	read2 = read(fd, buf, 0);
	if (read2 < 0)
		err = errno;
	read3 = read(fd, buf, sizeof(buf));
	if (read3 < 0)
		err = errno;
	disf4_arm_alarm();

	printf("special path=%s open=0 read1=%zd read2=%zd read3=%zd "
	       "errno=%d\n",
	       path, read1, read2, read3, err);
	close(fd);
	unmount_image(argv[2]);
	return (read1 == 0 && read2 == 0 && read3 == 0 && err == 0) ? 0 : 1;
}

int seven_corpus_main(int argc, char **argv)
{
	if (argc != 4)
		return four_corpus_main(argc, argv);
	if (strncmp(argv[3], "pread_errno_at:", 15) == 0)
		return s7_pread_errno_at(argc, argv);
	if (strncmp(argv[3], "readdir_errno:", 14) == 0)
		return s7_readdir_errno(argc, argv);
	if (strncmp(argv[3], "special_read:", 13) == 0)
		return s7_special_read(argc, argv);
	return four_corpus_main(argc, argv);
}
