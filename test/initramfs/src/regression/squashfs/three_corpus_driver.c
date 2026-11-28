// SPDX-License-Identifier: MPL-2.0

/*
 * Slice-three (sparse block) corpus driver (Asterinas side).
 *
 * matrix_batch_three.c includes this file and calls three_corpus_main().
 * The slice-zero driver is pulled in unchanged, so stat and pread keep their
 * existing output format and code path.
 *
 * Additional driver_op forms (one op per case, see manifests/three_cases.tsv):
 *
 *   pread_errno3:<path>:<offset>:<count>:<E>
 *       pread(2) at <offset> must fail with errno E.  P-09 uses this to read
 *       the page covering a 0x01000000 zero-length data block.
 *   mmap_tail:<path>:<offset>:<len>
 *       mmap(2) [offset, offset+len) of the last file page and hash the bytes
 *       in [file_size, offset+len).  This is the only user-space observation
 *       of the page tail beyond EOF (P-06); pread(2) stops at file_size.
 *
 * The host verifier compares the lines against
 * corpus/manifests/expectations_three.json.
 */

#define _GNU_SOURCE

#include <sys/mman.h>

#define main zero_corpus_main
#include "zero_corpus_impl.c"
#undef main

int zero_corpus_main(int argc, char **argv);

#define THREE_PARTS 6

static int sl_pread_errno(const char *path, off_t offset, size_t count,
			  int want)
{
	char *buf = malloc(count ? count : 1);
	ssize_t got;
	int fd;
	int err = 0;

	if (buf == NULL)
		return 1;
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		printf("pread path=%s offset=%lld count=%zu rc=-1 errno=%d "
		       "want=%d\n",
		       path, (long long)offset, count, errno, want);
		free(buf);
		return errno == want ? 0 : 1;
	}
	got = pread(fd, buf, count, offset);
	if (got < 0)
		err = errno;
	printf("pread path=%s offset=%lld count=%zu rc=%d errno=%d want=%d\n",
	       path, (long long)offset, count, got < 0 ? -1 : 0, err, want);
	close(fd);
	free(buf);
	return err == want ? 0 : 1;
}

static int sl_mmap_tail(const char *path, off_t offset, size_t map_len)
{
	struct stat st;
	char hex[65];
	size_t tail_off;
	size_t tail_len;
	char *map;
	int fd;

	fd = open(path, O_RDONLY);
	if (fd < 0) {
		printf("mmap path=%s rc=-1 errno=%d\n", path, errno);
		return 1;
	}
	if (fstat(fd, &st) != 0) {
		printf("mmap path=%s rc=-1 errno=%d\n", path, errno);
		close(fd);
		return 1;
	}
	if (offset % 4096 != 0 || st.st_size <= offset ||
	    st.st_size >= offset + (off_t)map_len) {
		fprintf(stderr, "three_corpus: bad mmap_tail window for %s\n",
			path);
		close(fd);
		return 2;
	}
	map = mmap(NULL, map_len, PROT_READ, MAP_PRIVATE, fd, offset);
	if (map == MAP_FAILED) {
		printf("mmap path=%s offset=%lld len=%zu rc=-1 errno=%d\n",
		       path, (long long)offset, map_len, errno);
		close(fd);
		return 1;
	}
	tail_off = (size_t)(st.st_size - offset);
	tail_len = map_len - tail_off;
	/* Reading this range faults in the last page; past EOF it must be zero. */
	sha256_hex(map + tail_off, tail_len, hex);
	printf("mmap path=%s offset=%lld len=%zu file_size=%lld read=%zu "
	       "sha256=%s\n",
	       path, (long long)offset, map_len, (long long)st.st_size,
	       tail_len, hex);
	munmap(map, map_len);
	close(fd);
	return 0;
}

int three_corpus_main(int argc, char **argv)
{
	char *parts[THREE_PARTS];
	char op_copy[1024];
	char child[MAX_PATH_LEN];
	const char *image, *mnt, *op;
	int nparts;
	int rc;

	if (argc != 4)
		return zero_corpus_main(argc, argv);
	image = argv[1];
	mnt = argv[2];
	if (strlen(argv[3]) >= sizeof(op_copy)) {
		fprintf(stderr, "three_corpus: driver_op too long\n");
		return 2;
	}
	strcpy(op_copy, argv[3]);
	nparts = split_parts(op_copy, parts);
	op = parts[0];
	if (strcmp(op, "stat") == 0 || strcmp(op, "pread") == 0)
		return zero_corpus_main(argc, argv);
	if (strcmp(op, "pread_errno3") != 0 && strcmp(op, "mmap_tail") != 0)
		return zero_corpus_main(argc, argv);

	if (mount_image(image, mnt) != 0) {
		printf("mount rc=-1 errno=%d\n", errno);
		return 2;
	}
	printf("mount rc=0\n");

	if (strcmp(op, "pread_errno3") == 0) {
		if (nparts != 5) {
			unmount_image(mnt);
			return 2;
		}
		path_join(child, mnt, parts[1]);
		rc = sl_pread_errno(child, (off_t)strtoll(parts[2], NULL, 0),
				    (size_t)strtoull(parts[3], NULL, 0),
				    errno_by_name(parts[4]));
	} else {
		if (nparts != 4) {
			unmount_image(mnt);
			return 2;
		}
		path_join(child, mnt, parts[1]);
		rc = sl_mmap_tail(child, (off_t)strtoll(parts[2], NULL, 0),
				  (size_t)strtoull(parts[3], NULL, 0));
	}

	unmount_image(mnt);
	return rc ? 1 : 0;
}
