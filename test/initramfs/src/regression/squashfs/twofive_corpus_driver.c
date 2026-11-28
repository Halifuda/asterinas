// SPDX-License-Identifier: MPL-2.0

/*
 * Slice-2.5 corpus driver (Asterinas side).
 *
 * matrix_batch_twofive.c includes this file and calls twofive_corpus_main().
 * The slice-zero driver is pulled in unchanged, so readdir, readdir_dot,
 * lookup, stat_errno and the other slice-zero ops keep working.
 *
 * Additional driver_op forms (one op per case, see manifests/n_cases.tsv):
 *
 *   rstat:<path>                    stat plus st_rdev
 *   rstat:<path>:nofollow           lstat plus st_rdev (the link itself)
 *   readlink:<path>:<buflen>        readlink with a bounded buffer
 *   readlink:<path>:<buflen>:<E>    readlink expected to fail with errno E
 *   readlink_errno_many:<p1>:<p2>.. readlink each path (buflen 4096) and
 *                                   print its return value or errno
 *   lookup_nofollow:<path>          lstat the path (does not follow a link)
 *
 * readlink output is the number of bytes copied and the SHA-256 of exactly
 * those bytes; a non-UTF-8 target is expected to fail with EILSEQ (PROTOCOL
 * section 5.25).  The host verifier compares the lines against
 * corpus/manifests/expectations_twofive.json.
 */

#define main zero_corpus_main
#include "zero_corpus_impl.c"
#undef main

int zero_corpus_main(int argc, char **argv);

#define TWO_FIVE_PARTS 12

static int sl_rich_stat(const char *path, int follow)
{
	struct stat st;

	if ((follow ? stat(path, &st) : lstat(path, &st)) != 0) {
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

static int sl_lookup_nofollow(const char *path)
{
	struct stat st;

	if (lstat(path, &st) != 0) {
		printf("lookup path=%s rc=-1 errno=%d ino=0\n", path, errno);
		return 1;
	}
	printf("lookup path=%s rc=0 errno=0 ino=%llu\n", path,
	       (unsigned long long)st.st_ino);
	return 0;
}

static int twofive_errno(const char *name)
{
	/* The shared zero-driver table predates the 2.5 ruling; add EILSEQ here. */
	if (strcmp(name, "EILSEQ") == 0)
		return EILSEQ;
	return errno_by_name(name);
}

static int sl_readlink(const char *path, size_t buflen, int want)
{
	char hex[65];
	char *buf;
	ssize_t got;

	if (buflen == 0)
		buflen = 1;
	buf = malloc(buflen);
	if (buf == NULL)
		return 1;
	got = readlink(path, buf, buflen);
	if (got < 0) {
		if (want >= 0)
			printf("readlink path=%s buflen=%zu rc=-1 errno=%d want=%d\n",
			       path, buflen, errno, want);
		else
			printf("readlink path=%s buflen=%zu rc=-1 errno=%d\n",
			       path, buflen, errno);
		free(buf);
		return 0;
	}
	sha256_hex(buf, (size_t)got, hex);
	printf("readlink path=%s buflen=%zu read=%zd sha256=%s\n", path, buflen,
	       got, hex);
	free(buf);
	return 0;
}

static int sl_readlink_errno_many(const char *path)
{
	char hex[65];
	char *buf = malloc(4096);
	ssize_t got;

	if (buf == NULL)
		return 1;
	got = readlink(path, buf, 4096);
	if (got < 0) {
		printf("readlink path=%s rc=-1 errno=%d\n", path, errno);
	} else {
		sha256_hex(buf, (size_t)got, hex);
		printf("readlink path=%s read=%zd sha256=%s\n", path, got, hex);
	}
	free(buf);
	return 0;
}

static int twofive_split(char *op, char *parts[TWO_FIVE_PARTS])
{
	int count = 0;
	char *cursor = op;

	while (count < TWO_FIVE_PARTS) {
		parts[count++] = cursor;
		cursor = strchr(cursor, ':');
		if (cursor == NULL)
			break;
		*cursor++ = '\0';
	}
	return count;
}

int twofive_corpus_main(int argc, char **argv)
{
	char *parts[TWO_FIVE_PARTS];
	char op_copy[1024];
	char child[MAX_PATH_LEN];
	const char *image, *mnt;
	int special_op;
	int nparts;
	int rc;
	int index;

	if (argc != 4)
		return zero_corpus_main(argc, argv);
	image = argv[1];
	mnt = argv[2];
	if (strlen(argv[3]) >= sizeof(op_copy)) {
		fprintf(stderr, "twofive_corpus: driver_op too long\n");
		return 2;
	}
	strcpy(op_copy, argv[3]);
	nparts = twofive_split(op_copy, parts);
	special_op = strcmp(parts[0], "rstat") == 0 ||
		     strcmp(parts[0], "readlink") == 0 ||
		     strcmp(parts[0], "lookup_nofollow") == 0 ||
		     strcmp(parts[0], "readlink_errno_many") == 0;
	if (!special_op)
		return zero_corpus_main(argc, argv);

	if (mount_image(image, mnt) != 0) {
		printf("mount rc=-1 errno=%d\n", errno);
		return 2;
	}
	printf("mount rc=0\n");

	rc = 0;
	if (strcmp(parts[0], "readlink_errno_many") == 0) {
		if (nparts < 2) {
			unmount_image(mnt);
			return 2;
		}
		for (index = 1; index < nparts; index++) {
			path_join(child, mnt, parts[index]);
			rc |= sl_readlink_errno_many(child);
		}
	} else if (strcmp(parts[0], "readlink") == 0) {
		if (nparts != 3 && nparts != 4) {
			unmount_image(mnt);
			return 2;
		}
		path_join(child, mnt, parts[1]);
		rc = sl_readlink(child, (size_t)strtoull(parts[2], NULL, 0),
				 nparts == 4 ? twofive_errno(parts[3]) : -1);
	} else if (strcmp(parts[0], "rstat") == 0) {
		int follow = 1;

		if (nparts == 3) {
			if (strcmp(parts[2], "nofollow") != 0) {
				unmount_image(mnt);
				return 2;
			}
			follow = 0;
		} else if (nparts != 2) {
			unmount_image(mnt);
			return 2;
		}
		path_join(child, mnt, parts[1]);
		rc = sl_rich_stat(child, follow);
	} else {
		if (nparts != 2) {
			unmount_image(mnt);
			return 2;
		}
		path_join(child, mnt, parts[1]);
		rc = sl_lookup_nofollow(child);
	}

	unmount_image(mnt);
	return rc ? 1 : 0;
}
