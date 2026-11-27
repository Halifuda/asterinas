// SPDX-License-Identifier: MPL-2.0

/*
 * Slice-one corpus driver (Asterinas side).
 *
 * matrix_batch_frag.c includes this file and calls frag_corpus_main().  The
 * slice-zero driver is pulled in unchanged, so every op this file does not
 * implement is forwarded to zero_corpus_main(); no-fragment images therefore
 * reuse the slice-zero actions (facts/behavior-one.md F-05).
 *
 * Additional driver_op forms (one op per case, see manifests/f_cases.tsv):
 *
 *   frag_smoke:<path>[:<path>...]      mount, stat /, readdir /, read each path
 *   frag_read:<path>[:<path>...]       read each path whole, in order
 *   frag_tail:<path>:<offset>:<count>  read a byte window and hash it
 *
 * Every read prints the SHA-256 of the bytes returned; the host verifier
 * compares those lines against corpus/manifests/expectations_one.json.
 */

#define main zero_corpus_main
#include "zero_corpus_impl.c"
#undef main

int zero_corpus_main(int argc, char **argv);

#define FRAG_PATHS 4
#define FRAG_PARTS 6

static int frag_split(char *op, char *parts[FRAG_PARTS])
{
	int count = 0;
	char *cursor = op;

	while (count < FRAG_PARTS) {
		parts[count++] = cursor;
		cursor = strchr(cursor, ':');
		if (cursor == NULL)
			break;
		*cursor++ = '\0';
	}
	return count;
}

static int frag_read_one(const char *path, int pass)
{
	struct stat st;
	char hex[65];
	char *buf;
	ssize_t total = 0;
	int fd;

	fd = open(path, O_RDONLY);
	if (fd < 0) {
		printf("frag_read path=%s rc=-1 errno=%d\n", path, errno);
		return 1;
	}
	if (fstat(fd, &st) != 0) {
		printf("frag_read path=%s rc=-1 errno=%d\n", path, errno);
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
			printf("frag_read path=%s rc=-1 errno=%d\n", path,
			       errno);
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
		printf("frag_read path=%s short=%lld of %lld\n", path,
		       (long long)total, (long long)st.st_size);
		free(buf);
		return 1;
	}
	sha256_hex(buf, (size_t)total, hex);
	printf("frag_read path=%s size=%lld sha256=%s pass=%d\n", path,
	       (long long)total, hex, pass);
	free(buf);
	return 0;
}

static int frag_tail_window(const char *path, off_t offset, size_t count)
{
	char hex[65];
	char *buf;
	ssize_t got;
	int fd;

	buf = malloc(count ? count : 1);
	if (buf == NULL)
		return 1;
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		printf("frag_tail path=%s rc=-1 errno=%d\n", path, errno);
		free(buf);
		return 1;
	}
	got = pread(fd, buf, count, offset);
	close(fd);
	if (got < 0) {
		printf("frag_tail path=%s rc=-1 errno=%d\n", path, errno);
		free(buf);
		return 1;
	}
	sha256_hex(buf, (size_t)got, hex);
	printf("frag_tail path=%s offset=%lld count=%zu read=%zd sha256=%s\n",
	       path, (long long)offset, count, got, hex);
	free(buf);
	return 0;
}

int frag_corpus_main(int argc, char **argv)
{
	char *parts[FRAG_PARTS];
	char op_copy[512];
	char child[MAX_PATH_LEN];
	const char *image, *mnt;
	int fragment_op;
	int nparts;
	int index;
	int rc;

	if (argc != 4)
		return zero_corpus_main(argc, argv);
	image = argv[1];
	mnt = argv[2];
	if (strlen(argv[3]) >= sizeof(op_copy)) {
		fprintf(stderr, "frag_corpus: driver_op too long\n");
		return 2;
	}
	strcpy(op_copy, argv[3]);
	nparts = frag_split(op_copy, parts);
	fragment_op = strcmp(parts[0], "frag_smoke") == 0 ||
		      strcmp(parts[0], "frag_read") == 0 ||
		      strcmp(parts[0], "frag_tail") == 0;
	if (!fragment_op)
		return zero_corpus_main(argc, argv);

	if (mount_image(image, mnt) != 0) {
		printf("mount rc=-1 errno=%d\n", errno);
		return 2;
	}
	printf("mount rc=0\n");

	rc = 0;
	if (strcmp(parts[0], "frag_tail") == 0) {
		if (nparts != 4) {
			unmount_image(mnt);
			return 2;
		}
		path_join(child, mnt, parts[1]);
		rc = frag_tail_window(child, (off_t)strtoll(parts[2], NULL, 0),
				      (size_t)strtoull(parts[3], NULL, 0));
	} else {
		if (nparts < 2 || nparts > FRAG_PATHS + 1) {
			unmount_image(mnt);
			return 2;
		}
		if (strcmp(parts[0], "frag_smoke") == 0) {
			path_join(child, mnt, "/");
			rc |= op_stat(child);
			rc |= op_readdir(child, 0);
		}
		for (index = 1; index < nparts; index++) {
			path_join(child, mnt, parts[index]);
			rc |= frag_read_one(child, index);
		}
	}

	unmount_image(mnt);
	return rc ? 1 : 0;
}
