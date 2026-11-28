// SPDX-License-Identifier: MPL-2.0

/*
 * Slice-two corpus driver (Asterinas side).
 *
 * matrix_batch_two.c includes this file and calls two_corpus_main().  The
 * slice-zero driver is pulled in unchanged, so every op this file does not
 * implement is forwarded to zero_corpus_main(); that reuses stat, statfs,
 * readdir, readdir_small, lookup, stat_errno, pread_errno and read_empty.
 *
 * Additional driver_op forms (one op per case, see manifests/t_cases.tsv):
 *
 *   rstat:<path>              stat plus st_rdev
 *   read:<path>               read the whole file and hash it
 *   read_errno:<path>:<E>     pread one byte at offset 0, expect errno E
 *   read_errno:<path>:<off>:<E>
 *                             pread one byte at offset, expect errno E
 *   seekdir:<path>:<pos>      lseek the directory to pos, then getdents
 *
 * Every read prints the SHA-256 of the bytes returned; the host verifier
 * compares those lines against corpus/manifests/expectations_two.json.
 */

#define main zero_corpus_main
#include "zero_corpus_impl.c"
#undef main

int zero_corpus_main(int argc, char **argv);

#define TWO_PARTS 4

static int two_rich_stat(const char *path)
{
	struct stat st;

	if (stat(path, &st) != 0) {
		printf("rstat path=%s rc=-1 errno=%d\n", path, errno);
		return 1;
	}
	printf("rstat path=%s rc=0 ino=%llu mode=0%o size=%lld nlink=%lu "
	       "blocks=%lld rdev=%llu uid=%u gid=%u atime=%lld mtime=%lld "
	       "ctime=%lld atime_nsec=%ld mtime_nsec=%ld ctime_nsec=%ld\n",
	       path, (unsigned long long)st.st_ino, (unsigned)st.st_mode,
	       (long long)st.st_size, (unsigned long)st.st_nlink,
	       (long long)st.st_blocks, (unsigned long long)st.st_rdev,
	       (unsigned)st.st_uid, (unsigned)st.st_gid,
	       (long long)st.st_atim.tv_sec, (long long)st.st_mtim.tv_sec,
	       (long long)st.st_ctim.tv_sec, (long)st.st_atim.tv_nsec,
	       (long)st.st_mtim.tv_nsec, (long)st.st_ctim.tv_nsec);
	return 0;
}

static int two_read_all(const char *path)
{
	struct stat st;
	char hex[65];
	char *buf;
	ssize_t total = 0;
	int fd;

	fd = open(path, O_RDONLY);
	if (fd < 0) {
		printf("read path=%s rc=-1 errno=%d\n", path, errno);
		return 1;
	}
	if (fstat(fd, &st) != 0) {
		printf("read path=%s rc=-1 errno=%d\n", path, errno);
		close(fd);
		return 1;
	}
	buf = malloc(st.st_size > 0 ? (size_t)st.st_size : 1);
	if (buf == NULL) {
		close(fd);
		return 1;
	}
	while (total < st.st_size) {
		ssize_t nread =
			read(fd, buf + total, (size_t)(st.st_size - total));

		if (nread < 0) {
			printf("read path=%s rc=-1 errno=%d\n", path, errno);
			close(fd);
			free(buf);
			return 1;
		}
		if (nread == 0)
			break;
		total += nread;
	}
	close(fd);
	if (total != st.st_size) {
		printf("read path=%s short=%lld of %lld\n", path,
		       (long long)total, (long long)st.st_size);
		free(buf);
		return 1;
	}
	sha256_hex(buf, (size_t)total, hex);
	printf("read path=%s size=%lld sha256=%s\n", path, (long long)total,
	       hex);
	free(buf);
	return 0;
}

static int two_seekdir(const char *path, off_t pos)
{
	char *buf = malloc(8192);
	unsigned long entries = 0;
	int eof = 0;
	int rc = 0;
	int fd;

	if (buf == NULL)
		return 1;
	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		printf("seekdir path=%s rc=-1 errno=%d\n", path, errno);
		free(buf);
		return 1;
	}
	if (lseek(fd, pos, SEEK_SET) < 0) {
		printf("seekdir path=%s pos=%lld rc=-1 errno=%d\n", path,
		       (long long)pos, errno);
		close(fd);
		free(buf);
		return 1;
	}
	for (;;) {
		long n = syscall(SYS_getdents64, fd, buf, 8192);
		long offset = 0;

		if (n < 0) {
			printf("seekdir path=%s rc=-1 errno=%d\n", path, errno);
			rc = 1;
			break;
		}
		if (n == 0) {
			eof = 1;
			break;
		}
		while (offset < n) {
			struct linux_dirent64 *de =
				(struct linux_dirent64 *)(buf + offset);

			printf("ent name=%s ino=%llu type=%u\n", de->d_name,
			       (unsigned long long)de->d_ino,
			       (unsigned)de->d_type);
			entries++;
			offset += de->d_reclen;
		}
	}
	close(fd);
	free(buf);
	printf("seekdir path=%s pos=%lld entries=%lu eof=%d\n", path,
	       (long long)pos, entries, eof);
	return rc || !eof;
}

static int two_pread_errno_at(const char *path, off_t offset, int want)
{
	char byte;
	int err = 0;
	int fd = open(path, O_RDONLY);

	if (fd < 0) {
		err = errno;
	} else {
		ssize_t got = pread(fd, &byte, 1, offset);

		if (got < 0)
			err = errno;
		close(fd);
	}
	printf("pread path=%s offset=%lld errno=%d want=%d\n", path,
	       (long long)offset, err, want);
	return err == want ? 0 : 1;
}

static int two_split(char *op, char *parts[TWO_PARTS])
{
	int count = 0;
	char *cursor = op;

	while (count < TWO_PARTS) {
		parts[count++] = cursor;
		cursor = strchr(cursor, ':');
		if (cursor == NULL)
			break;
		*cursor++ = '\0';
	}
	return count;
}

int two_corpus_main(int argc, char **argv)
{
	char *parts[TWO_PARTS];
	char op_copy[512];
	char child[MAX_PATH_LEN];
	const char *image, *mnt;
	int two_op;
	int nparts;
	int rc;

	if (argc != 4)
		return zero_corpus_main(argc, argv);
	image = argv[1];
	mnt = argv[2];
	if (strlen(argv[3]) >= sizeof(op_copy)) {
		fprintf(stderr, "two_corpus: driver_op too long\n");
		return 2;
	}
	strcpy(op_copy, argv[3]);
	nparts = two_split(op_copy, parts);
	two_op = strcmp(parts[0], "rstat") == 0 ||
		 strcmp(parts[0], "read") == 0 ||
		 strcmp(parts[0], "read_errno") == 0 ||
		 strcmp(parts[0], "seekdir") == 0;
	if (!two_op)
		return zero_corpus_main(argc, argv);

	if (mount_image(image, mnt) != 0) {
		printf("mount rc=-1 errno=%d\n", errno);
		return 2;
	}
	printf("mount rc=0\n");

	rc = 0;
	if (strcmp(parts[0], "seekdir") == 0) {
		if (nparts != 3) {
			unmount_image(mnt);
			return 2;
		}
		path_join(child, mnt, parts[1]);
		rc = two_seekdir(child, (off_t)strtoll(parts[2], NULL, 0));
	} else {
		if (nparts < 2) {
			unmount_image(mnt);
			return 2;
		}
		path_join(child, mnt, parts[1]);
		if (strcmp(parts[0], "rstat") == 0) {
			rc = two_rich_stat(child);
		} else if (strcmp(parts[0], "read") == 0) {
			rc = two_read_all(child);
		} else if (nparts == 3) {
			rc = op_pread_errno(child, errno_by_name(parts[2]));
		} else if (nparts == 4) {
			rc = two_pread_errno_at(
				child, (off_t)strtoll(parts[2], NULL, 0),
				errno_by_name(parts[3]));
		} else {
			rc = 2;
		}
	}

	unmount_image(mnt);
	return rc ? 1 : 0;
}
