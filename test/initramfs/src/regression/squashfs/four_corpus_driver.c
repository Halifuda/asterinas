// SPDX-License-Identifier: MPL-2.0

/*
 * Slice-four (xattr) corpus driver (Asterinas side).
 *
 * matrix_batch_four.c includes this file and calls four_corpus_main().
 * The slice-zero driver is pulled in unchanged for its mount helpers,
 * SHA-256, errno table and path join, so the driver stays self-contained.
 *
 * Driver ops (one per case, see manifests/four_cases.tsv):
 *
 *   list:<path>:<len>:<root|user>
 *       llistxattr(2), so the symlink inode itself is observed.  len 0
 *       passes NULL, i.e. a size query.  With len > 0
 *       the returned bytes are hashed and split into one "ent" line per
 *       prefix+name.
 *   get:<path>:<name>:<len>:<root|user>
 *       lgetxattr(2).  len 0 is a size query.  A value is hashed, not printed.
 *   stat4:<path>
 *       stat(2) with st_rdev (the slice-zero stat line lacks rdev).
 *   names:<path>
 *       readdir(2) names, sorted; used for the E-18 parent-listing case.
 *   set:<path>:<name>:<value>:<root|user>
 *       lsetxattr(2) with flags 0.
 *   remove:<path>:<name>:<root|user>
 *       lremovexattr(2).
 *   lookup_errno:<path>:<E>
 *       open(2) must fail with E (the E-18 inode-read failure).
 *
 * "user" runs the operation in a forked child that drops to uid/gid 65534,
 * so the E-03/E-20/E-29 observations are made without CAP_SYS_ADMIN and
 * without write permission.  Every operation arms a 10 s alarm: a stalled
 * negative-count loop (E-19) is reported as "timeout" instead of hanging
 * the batch.
 *
 * The host verifier compares these lines against
 * corpus/manifests/expectations_four.json.
 */

#define _GNU_SOURCE

#include <dirent.h>
#include <signal.h>
#include <sys/wait.h>
#include <sys/xattr.h>

#define main zero_corpus_main
#include "zero_corpus_impl.c"
#undef main

int zero_corpus_main(int argc, char **argv);

#define FOUR_PARTS 6
#define FOUR_ALARM_SECONDS 10

static void f4_on_alarm(int signo)
{
	static const char message[] = "timeout\n";

	(void)signo;
	if (write(1, message, sizeof(message) - 1) < 0) {
		/* Nothing useful can be done from the handler. */
	}
	_exit(124);
}

static void f4_arm_alarm(void)
{
	signal(SIGALRM, f4_on_alarm);
	alarm(FOUR_ALARM_SECONDS);
}

static void disf4_arm_alarm(void)
{
	alarm(0);
}

static int f4_list(const char *path, size_t req, const char *mode, uid_t uid)
{
	char *buf = NULL;
	char hex[65] = "-";
	ssize_t rc;
	size_t pos;

	if (req > 0) {
		buf = malloc(req);
		if (buf == NULL)
			return 2;
	}
	f4_arm_alarm();
	rc = llistxattr(path, req > 0 ? buf : NULL, req);
	disf4_arm_alarm();
	if (rc < 0) {
		printf("list path=%s req=%zu mode=%s rc=-1 errno=%d\n", path,
		       req, mode, errno);
		free(buf);
		return 0;
	}
	if (req > 0)
		sha256_hex(buf, (size_t)rc, hex);
	printf("list path=%s req=%zu mode=%s rc=%zd total=%zd sha256=%s\n",
	       path, req, mode, rc, rc, hex);
	if (req > 0) {
		size_t index = 0;

		pos = 0;
		while (pos < (size_t)rc) {
			size_t end = pos;

			while (end < (size_t)rc && buf[end] != '\0')
				end++;
			printf("ent pos=%zu name=%.*s\n", index,
			       (int)(end - pos), buf + pos);
			index++;
			pos = end + 1;
		}
	}
	free(buf);
	(void)uid;
	return 0;
}

static int f4_get(const char *path, const char *name, size_t req,
		  const char *mode)
{
	char *buf = NULL;
	char hex[65] = "-";
	ssize_t rc;

	if (req > 0) {
		buf = malloc(req);
		if (buf == NULL)
			return 2;
	}
	f4_arm_alarm();
	rc = lgetxattr(path, name, req > 0 ? buf : NULL, req);
	disf4_arm_alarm();
	if (rc < 0) {
		printf("get path=%s name=%s req=%zu mode=%s rc=-1 errno=%d\n",
		       path, name, req, mode, errno);
		free(buf);
		return 0;
	}
	if (req > 0)
		sha256_hex(buf, (size_t)rc, hex);
	printf("get path=%s name=%s req=%zu mode=%s rc=%zd sha256=%s\n", path,
	       name, req, mode, rc, hex);
	free(buf);
	return 0;
}

static int f4_stat4(const char *path)
{
	struct stat st;

	if (lstat(path, &st) != 0) {
		printf("stat4 path=%s rc=-1 errno=%d\n", path, errno);
		return 0;
	}
	printf("stat4 path=%s rc=0 ino=%" PRIu64 " mode=0%o size=%" PRIi64
	       " nlink=%lu blocks=%" PRIi64 " uid=%u gid=%u rdev=%" PRIu64
	       " mtime=%" PRIi64 "\n",
	       path, (uint64_t)st.st_ino, (unsigned)st.st_mode,
	       (int64_t)st.st_size, (unsigned long)st.st_nlink,
	       (int64_t)st.st_blocks, (unsigned)st.st_uid, (unsigned)st.st_gid,
	       (uint64_t)st.st_rdev, (int64_t)st.st_mtim.tv_sec);
	return 0;
}

static int f4_compare_names(const void *left, const void *right)
{
	const char *const *a = left;
	const char *const *b = right;

	return strcmp(*a, *b);
}

static int f4_names(const char *path)
{
	DIR *dir;
	struct dirent *entry;
	char **names = NULL;
	size_t count = 0;
	size_t capacity = 0;
	size_t index;

	dir = opendir(path);
	if (dir == NULL) {
		printf("names path=%s rc=-1 errno=%d\n", path, errno);
		return 0;
	}
	while ((entry = readdir(dir)) != NULL) {
		if (strcmp(entry->d_name, ".") == 0 ||
		    strcmp(entry->d_name, "..") == 0)
			continue;
		if (count == capacity) {
			size_t next = capacity ? capacity * 2 : 32;
			char **grown = realloc(names, next * sizeof(*names));

			if (grown == NULL) {
				closedir(dir);
				free(names);
				return 2;
			}
			names = grown;
			capacity = next;
		}
		names[count] = strdup(entry->d_name);
		if (names[count] == NULL) {
			closedir(dir);
			free(names);
			return 2;
		}
		count++;
	}
	closedir(dir);
	qsort(names, count, sizeof(*names), f4_compare_names);
	for (index = 0; index < count; index++)
		printf("name=%s\n", names[index]);
	printf("names path=%s count=%zu\n", path, count);
	for (index = 0; index < count; index++)
		free(names[index]);
	free(names);
	return 0;
}

static int f4_set(const char *path, const char *name, const char *value,
		  const char *mode)
{
	int rc;

	f4_arm_alarm();
	rc = lsetxattr(path, name, value, strlen(value), 0);
	disf4_arm_alarm();
	printf("set path=%s name=%s mode=%s rc=%d errno=%d\n", path, name, mode,
	       rc, rc < 0 ? errno : 0);
	return 0;
}

static int f4_remove(const char *path, const char *name, const char *mode)
{
	int rc;

	f4_arm_alarm();
	rc = lremovexattr(path, name);
	disf4_arm_alarm();
	printf("remove path=%s name=%s mode=%s rc=%d errno=%d\n", path, name,
	       mode, rc, rc < 0 ? errno : 0);
	return 0;
}

static int f4_lookup_errno(const char *path, int want)
{
	int fd = open(path, O_RDONLY);
	int err = fd < 0 ? errno : 0;

	if (fd >= 0)
		close(fd);
	printf("lookup path=%s rc=%d errno=%d want=%d\n", path, fd < 0 ? -1 : 0,
	       err, want);
	return 0;
}

static int run_operation(int argc, char **argv, char *parts[FOUR_PARTS],
			 int nparts, const char *mode)
{
	char child_path[MAX_PATH_LEN];
	const char *op = parts[0];
	const char *mnt = argv[2];

	if (strcmp(op, "list") == 0) {
		if (nparts != 4)
			return 2;
		if (path_join(child_path, mnt, parts[1]) != 0)
			return 2;
		return f4_list(child_path, (size_t)strtoull(parts[2], NULL, 0),
			       mode, 0);
	}
	if (strcmp(op, "get") == 0) {
		if (nparts != 5)
			return 2;
		if (path_join(child_path, mnt, parts[1]) != 0)
			return 2;
		return f4_get(child_path, parts[2],
			      (size_t)strtoull(parts[3], NULL, 0), mode);
	}
	if (strcmp(op, "stat4") == 0) {
		if (nparts != 2)
			return 2;
		if (path_join(child_path, mnt, parts[1]) != 0)
			return 2;
		return f4_stat4(child_path);
	}
	if (strcmp(op, "names") == 0) {
		if (nparts != 2)
			return 2;
		if (path_join(child_path, mnt, parts[1]) != 0)
			return 2;
		return f4_names(child_path);
	}
	if (strcmp(op, "set") == 0) {
		if (nparts != 5)
			return 2;
		if (path_join(child_path, mnt, parts[1]) != 0)
			return 2;
		return f4_set(child_path, parts[2], parts[3], mode);
	}
	if (strcmp(op, "remove") == 0) {
		if (nparts != 4)
			return 2;
		if (path_join(child_path, mnt, parts[1]) != 0)
			return 2;
		return f4_remove(child_path, parts[2], mode);
	}
	if (strcmp(op, "lookup_errno") == 0) {
		if (nparts != 3)
			return 2;
		if (path_join(child_path, mnt, parts[1]) != 0)
			return 2;
		return f4_lookup_errno(child_path, errno_by_name(parts[2]));
	}
	return -1;
}

static int run_as_user(int argc, char **argv, char *parts[FOUR_PARTS],
		       int nparts, const char *mode)
{
	pid_t pid;
	int status;
	int rc;

	fflush(NULL);
	pid = fork();
	if (pid < 0) {
		printf("fork rc=-1 errno=%d\n", errno);
		return 2;
	}
	if (pid == 0) {
		if (setgid(65534) != 0 || setuid(65534) != 0) {
			printf("setuid rc=-1 errno=%d\n", errno);
			fflush(NULL);
			_exit(2);
		}
		rc = run_operation(argc, argv, parts, nparts, mode);
		fflush(NULL);
		_exit(rc);
	}
	if (waitpid(pid, &status, 0) < 0) {
		printf("waitpid rc=-1 errno=%d\n", errno);
		return 2;
	}
	if (WIFSIGNALED(status)) {
		printf("child signal=%d\n", WTERMSIG(status));
		return 3;
	}
	return WEXITSTATUS(status);
}

int four_corpus_main(int argc, char **argv)
{
	char *parts[FOUR_PARTS];
	char op_copy[1024];
	const char *image, *mnt, *op, *mode;
	int nparts;
	int is_user = 0;
	int rc;

	if (argc != 4)
		return zero_corpus_main(argc, argv);
	image = argv[1];
	mnt = argv[2];
	if (strlen(argv[3]) >= sizeof(op_copy)) {
		fprintf(stderr, "four_corpus: driver_op too long\n");
		return 2;
	}
	strcpy(op_copy, argv[3]);
	nparts = split_parts(op_copy, parts);
	op = parts[0];
	if (strcmp(op, "list") == 0 || strcmp(op, "get") == 0 ||
	    strcmp(op, "stat4") == 0 || strcmp(op, "names") == 0 ||
	    strcmp(op, "set") == 0 || strcmp(op, "remove") == 0 ||
	    strcmp(op, "lookup_errno") == 0) {
		/* ours */
	} else {
		return zero_corpus_main(argc, argv);
	}

	if (strcmp(op, "list") == 0 || strcmp(op, "get") == 0 ||
	    strcmp(op, "set") == 0 || strcmp(op, "remove") == 0) {
		if (nparts < 2)
			return 2;
		mode = parts[nparts - 1];
		if (strcmp(mode, "root") != 0 && strcmp(mode, "user") != 0) {
			fprintf(stderr, "four_corpus: bad mode %s\n", mode);
			return 2;
		}
		is_user = strcmp(mode, "user") == 0;
	} else {
		mode = "root";
	}

	if (mount_image(image, mnt) != 0) {
		printf("mount rc=-1 errno=%d\n", errno);
		return 2;
	}
	printf("mount rc=0\n");

	if (is_user)
		rc = run_as_user(argc, argv, parts, nparts, mode);
	else
		rc = run_operation(argc, argv, parts, nparts, mode);

	unmount_image(mnt);
	return rc == 0 ? 0 : 1;
}
