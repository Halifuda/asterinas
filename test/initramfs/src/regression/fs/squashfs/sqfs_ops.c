// SPDX-License-Identifier: MPL-2.0

/*
 * squashfs corpus operations. Each op runs against an already mounted image
 * and records observations; it neither prints nor decides pass or fail.
 */

#define _GNU_SOURCE

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/vfs.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

#include "sqfs_common.h"
#include "sqfs_sha256.h"

#define SQFS_MAX_OP_PARTS 10
#define SQFS_READDIR_BUF 8192
#define SQFS_SMALL_BUF 64
#define SQFS_PREAD_MAX (1u << 20)
#define SQFS_PAGE_SIZE 4096

/* collect_dirents() results. Overflow is not an I/O error. */
#define SQFS_DIR_OK 0
#define SQFS_DIR_ERROR (-1)
#define SQFS_DIR_OVERFLOW (-2)

struct linux_dirent64 {
	uint64_t d_ino;
	int64_t d_off;
	unsigned short d_reclen;
	unsigned char d_type;
	char d_name[];
};

/* ------------------------------------------------------------ observations */

void sqfs_obs_reset(struct sqfs_obs_set *obs)
{
	memset(obs, 0, sizeof(*obs));
}

int sqfs_obs_add(struct sqfs_obs_set *obs, const char *key, const char *fmt,
		 ...)
{
	struct sqfs_obs *item;
	va_list ap;
	int written;

	if (obs->count >= SQFS_OBS_MAX) {
		obs->overflow = 1;
		return -1;
	}
	item = &obs->items[obs->count++];
	written = snprintf(item->key, sizeof(item->key), "%s", key);
	if (written < 0 || (size_t)written >= sizeof(item->key)) {
		obs->overflow = 1;
		return -1;
	}
	va_start(ap, fmt);
	written = vsnprintf(item->value, sizeof(item->value), fmt, ap);
	va_end(ap);
	if (written < 0 || (size_t)written >= sizeof(item->value)) {
		obs->overflow = 1;
		return -1;
	}
	return 0;
}

const char *sqfs_obs_get(const struct sqfs_obs_set *obs, const char *key)
{
	size_t i;

	for (i = 0; i < obs->count; i++) {
		if (strcmp(obs->items[i].key, key) == 0)
			return obs->items[i].value;
	}
	return NULL;
}

static void obs_errno(struct sqfs_obs_set *obs, const char *key, int error)
{
	const char *name = sqfs_errno_name(error);

	if (name != NULL)
		sqfs_obs_add(obs, key, "%s", name);
	else if (error == EILSEQ)
		sqfs_obs_add(obs, key, "EILSEQ");
	else if (error == ERANGE)
		sqfs_obs_add(obs, key, "ERANGE");
	else if (error == ENODATA)
		sqfs_obs_add(obs, key, "ENODATA");
	else if (error == EOPNOTSUPP)
		sqfs_obs_add(obs, key, "EOPNOTSUPP");
	else
		sqfs_obs_add(obs, key, "%d", error);
}

/* --------------------------------------------------------------- utilities */

static int join_path(char *out, size_t length, const char *mount,
		     const char *relative)
{
	int written = snprintf(out, length, "%s%s", mount, relative);

	return written < 0 || (size_t)written >= length ? -1 : 0;
}

static int split_op(char *op, char **parts, size_t max_parts)
{
	size_t count = 0;
	char *cursor = op;

	while (count < max_parts) {
		parts[count++] = cursor;
		cursor = strchr(cursor, ':');
		if (cursor == NULL)
			break;
		*cursor++ = '\0';
	}
	return (int)count;
}

static int collect_dirents(int fd, char *buffer, size_t buffer_size,
			   struct sqfs_ent *ents, size_t max_ents,
			   size_t *count_out, int *eof_out)
{
	size_t count = 0;
	int eof = 0;

	for (;;) {
		long nread = syscall(SYS_getdents64, fd, buffer, buffer_size);
		long position = 0;

		if (nread < 0)
			return SQFS_DIR_ERROR;
		if (nread == 0) {
			eof = 1;
			break;
		}
		while (position < nread) {
			struct linux_dirent64 *dirent =
				(struct linux_dirent64 *)(buffer + position);
			size_t name_size;
			int written;

			if (dirent->d_reclen <
				    offsetof(struct linux_dirent64, d_name) +
					    1 ||
			    position + dirent->d_reclen > nread)
				return SQFS_DIR_ERROR;
			name_size = dirent->d_reclen -
				    offsetof(struct linux_dirent64, d_name);
			if (memchr(dirent->d_name, '\0', name_size) == NULL)
				return SQFS_DIR_ERROR;
			if (count >= max_ents)
				return SQFS_DIR_OVERFLOW;
			written = snprintf(ents[count].name,
					   sizeof(ents[count].name), "%s",
					   dirent->d_name);
			if (written < 0 ||
			    (size_t)written >= sizeof(ents[count].name))
				return SQFS_DIR_ERROR;
			ents[count].type = dirent->d_type;
			ents[count].ino = (unsigned long long)dirent->d_ino;
			ents[count].d_off = (long long)dirent->d_off;
			count++;
			position += dirent->d_reclen;
		}
	}
	*count_out = count;
	*eof_out = eof;
	return SQFS_DIR_OK;
}

/*
 * Streaming directory collector for directories that exceed SQFS_MAX_ENTS.
 * It hashes every entry as "name\tino\ttype\n" (the same canonical form the
 * expectation generator uses) and keeps only the first and last entries, so a
 * 2500-entry listing costs one hash buffer instead of 2500 stored entries.
 */
struct dir_digest {
	char *data;
	size_t len;
	size_t cap;
	long long previous_offset;
	int increasing;
};

static int digest_append(struct dir_digest *digest, const char *name,
			 unsigned long long ino, unsigned int type)
{
	char line[SQFS_MAX_NAME + 64];
	size_t needed;
	size_t cap;
	char *grown;
	int written;

	written =
		snprintf(line, sizeof(line), "%s\t%llu\t%u\n", name, ino, type);
	if (written < 0 || (size_t)written >= sizeof(line))
		return SQFS_DIR_ERROR;
	needed = digest->len + (size_t)written;
	if (needed > digest->cap) {
		cap = digest->cap == 0 ? 4096 : digest->cap;
		while (cap < needed)
			cap *= 2;
		grown = realloc(digest->data, cap);
		if (grown == NULL)
			return SQFS_DIR_ERROR;
		digest->data = grown;
		digest->cap = cap;
	}
	memcpy(digest->data + digest->len, line, (size_t)written);
	digest->len = needed;
	return SQFS_DIR_OK;
}

static int collect_dirents_digest(int fd, char *buffer, size_t buffer_size,
				  struct sqfs_ent *first, struct sqfs_ent *last,
				  size_t *count_out, int *eof_out,
				  int *increasing_out,
				  char hash[SQFS_SHA256_HEX_LEN])
{
	struct dir_digest digest = { .previous_offset = -1, .increasing = 1 };
	size_t count = 0;
	int eof = 0;
	int rc = SQFS_DIR_OK;

	for (;;) {
		long nread = syscall(SYS_getdents64, fd, buffer, buffer_size);
		long position = 0;

		if (nread < 0) {
			rc = SQFS_DIR_ERROR;
			break;
		}
		if (nread == 0) {
			eof = 1;
			break;
		}
		while (position < nread) {
			struct linux_dirent64 *dirent =
				(struct linux_dirent64 *)(buffer + position);
			size_t name_size;

			if (dirent->d_reclen <
				    offsetof(struct linux_dirent64, d_name) +
					    1 ||
			    position + dirent->d_reclen > nread) {
				rc = SQFS_DIR_ERROR;
				break;
			}
			name_size = dirent->d_reclen -
				    offsetof(struct linux_dirent64, d_name);
			if (memchr(dirent->d_name, '\0', name_size) == NULL) {
				rc = SQFS_DIR_ERROR;
				break;
			}
			if (digest_append(&digest, dirent->d_name,
					  (unsigned long long)dirent->d_ino,
					  dirent->d_type) != SQFS_DIR_OK) {
				rc = SQFS_DIR_ERROR;
				break;
			}
			if (count == 0 && first != NULL) {
				snprintf(first->name, sizeof(first->name), "%s",
					 dirent->d_name);
				first->type = dirent->d_type;
				first->ino = (unsigned long long)dirent->d_ino;
				first->d_off = (long long)dirent->d_off;
			}
			if (last != NULL) {
				snprintf(last->name, sizeof(last->name), "%s",
					 dirent->d_name);
				last->type = dirent->d_type;
				last->ino = (unsigned long long)dirent->d_ino;
				last->d_off = (long long)dirent->d_off;
			}
			if (digest.previous_offset >= 0 &&
			    (long long)dirent->d_off <= digest.previous_offset)
				digest.increasing = 0;
			digest.previous_offset = (long long)dirent->d_off;
			count++;
			position += dirent->d_reclen;
		}
		if (rc != SQFS_DIR_OK)
			break;
	}
	if (rc == SQFS_DIR_OK)
		sqfs_sha256_hex(digest.data, digest.len, hash);
	free(digest.data);
	*count_out = count;
	*eof_out = eof;
	if (increasing_out != NULL)
		*increasing_out = digest.increasing;
	return rc;
}

/* --------------------------------------------------------------- xattr ops */

enum sqfs_xattr_kind {
	SQFS_XATTR_LIST,
	SQFS_XATTR_GET,
	SQFS_XATTR_SET,
	SQFS_XATTR_REMOVE,
};

struct sqfs_xattr_reply {
	int error;
	int pad;
	long long rc;
	unsigned long long len;
};

static int write_full(int fd, const void *data, size_t length)
{
	const char *cursor = data;

	while (length > 0) {
		ssize_t written = write(fd, cursor, length);

		if (written < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		cursor += written;
		length -= (size_t)written;
	}
	return 0;
}

static int read_full(int fd, void *data, size_t length)
{
	char *cursor = data;

	while (length > 0) {
		ssize_t got = read(fd, cursor, length);

		if (got < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (got == 0)
			return -1;
		cursor += got;
		length -= (size_t)got;
	}
	return 0;
}

/*
 * Runs one xattr syscall in a child. The "user" cases drop to uid/gid 65534
 * so the namespace filter and permission checks see an unprivileged caller;
 * the child has a 10 s alarm so a negative-count loop fails instead of
 * hanging the batch. The reply carries the errno/return value and, for a
 * list/get with a buffer, the returned bytes.
 */
static int xattr_call(enum sqfs_xattr_kind kind, const char *path,
		      const char *name, const char *value, size_t requested,
		      int as_user, char *out, size_t out_cap, long long *rc_out,
		      int *error_out)
{
	struct sqfs_xattr_reply reply;
	int pipefd[2];
	pid_t pid;
	int status;

	if (pipe(pipefd) != 0)
		return -1;
	pid = fork();
	if (pid < 0) {
		close(pipefd[0]);
		close(pipefd[1]);
		return -1;
	}
	if (pid == 0) {
		char *buffer = NULL;
		ssize_t got = 0;
		int error = 0;

		close(pipefd[0]);
		if (as_user && (setgid(65534) != 0 || setuid(65534) != 0))
			_exit(2);
		/*
		 * The parent's per-case alarm handler must not be inherited:
		 * a child timeout would write a second FAIL line and confuse
		 * the PASS/FAIL accounting. The parent's alarm owns timeouts.
		 */
		signal(SIGALRM, SIG_DFL);
		if (kind == SQFS_XATTR_LIST || kind == SQFS_XATTR_GET) {
			if (requested > 0) {
				buffer = malloc(requested);
				if (buffer == NULL)
					_exit(2);
			}
			if (kind == SQFS_XATTR_LIST)
				got = llistxattr(path,
						 requested > 0 ? buffer : NULL,
						 requested);
			else
				got = lgetxattr(path, name,
						requested > 0 ? buffer : NULL,
						requested);
			if (got < 0)
				error = errno;
		} else if (kind == SQFS_XATTR_SET) {
			if (lsetxattr(path, name, value, strlen(value), 0) < 0)
				error = errno;
		} else {
			if (lremovexattr(path, name) < 0)
				error = errno;
		}
		reply.error = error;
		reply.pad = 0;
		reply.rc = error != 0 ? -1 : (long long)got;
		reply.len =
			(error == 0 && requested > 0 &&
			 (kind == SQFS_XATTR_LIST || kind == SQFS_XATTR_GET) &&
			 got > 0) ?
				(unsigned long long)got :
				0;
		if (write_full(pipefd[1], &reply, sizeof(reply)) != 0)
			_exit(2);
		if (reply.len != 0 &&
		    write_full(pipefd[1], buffer, (size_t)reply.len) != 0)
			_exit(2);
		_exit(0);
	}
	close(pipefd[1]);
	if (read_full(pipefd[0], &reply, sizeof(reply)) != 0) {
		close(pipefd[0]);
		waitpid(pid, &status, 0);
		return -1;
	}
	if (reply.len > out_cap ||
	    (reply.len != 0 &&
	     read_full(pipefd[0], out, (size_t)reply.len) != 0)) {
		close(pipefd[0]);
		waitpid(pid, &status, 0);
		return -1;
	}
	close(pipefd[0]);
	if (waitpid(pid, &status, 0) < 0)
		return -1;
	if (!WIFEXITED(status) || WEXITSTATUS(status) != 0)
		return -1;
	*rc_out = reply.rc;
	*error_out = reply.error;
	return 0;
}

static int add_ent_name(struct sqfs_obs_set *obs, size_t index)
{
	char key[SQFS_OBS_KEY_LEN];
	int written = snprintf(key, sizeof(key), "ent%zu.name", index);

	if (written < 0 || (size_t)written >= sizeof(key)) {
		obs->overflow = 1;
		return -1;
	}
	return sqfs_obs_add(obs, key, "%s", obs->ents[index].name);
}

static int add_ent_type(struct sqfs_obs_set *obs, size_t index)
{
	char key[SQFS_OBS_KEY_LEN];
	int written = snprintf(key, sizeof(key), "ent%zu.type", index);

	if (written < 0 || (size_t)written >= sizeof(key)) {
		obs->overflow = 1;
		return -1;
	}
	return sqfs_obs_add(obs, key, "%u",
			    (unsigned int)obs->ents[index].type);
}

static int add_ent_ino(struct sqfs_obs_set *obs, size_t index)
{
	char key[SQFS_OBS_KEY_LEN];
	int written = snprintf(key, sizeof(key), "ent%zu.ino", index);

	if (written < 0 || (size_t)written >= sizeof(key)) {
		obs->overflow = 1;
		return -1;
	}
	return sqfs_obs_add(obs, key, "%llu", obs->ents[index].ino);
}

/* Returns 1 when the first two entries are "." and "..", 0 otherwise. */
static int has_dot_entries(int fd, char *buffer, size_t size)
{
	struct linux_dirent64 *first;
	struct linux_dirent64 *second;
	size_t name_size;
	long nread;

	nread = syscall(SYS_getdents64, fd, buffer, size);
	if (nread <= 0)
		return 0;
	first = (struct linux_dirent64 *)buffer;
	if (first->d_reclen < offsetof(struct linux_dirent64, d_name) + 1 ||
	    (long)first->d_reclen > nread)
		return 0;
	name_size = first->d_reclen - offsetof(struct linux_dirent64, d_name);
	if (memchr(first->d_name, '\0', name_size) == NULL)
		return 0;
	if (strcmp(first->d_name, ".") != 0)
		return 0;
	if ((long)first->d_reclen >= nread)
		return 0;
	second = (struct linux_dirent64 *)(buffer + first->d_reclen);
	if (second->d_reclen < offsetof(struct linux_dirent64, d_name) + 1 ||
	    (long)first->d_reclen + (long)second->d_reclen > nread)
		return 0;
	name_size = second->d_reclen - offsetof(struct linux_dirent64, d_name);
	if (memchr(second->d_name, '\0', name_size) == NULL)
		return 0;
	return strcmp(second->d_name, "..") == 0;
}

/* -------------------------------------------------------------------- ops */

static int op_mount_smoke(const char *mount, struct sqfs_obs_set *obs)
{
	char buffer[SQFS_READDIR_BUF];
	char path[SQFS_MAX_PATH];
	struct stat status;
	struct statfs fs_status;
	int fd;
	int ok;

	ok = stat(mount, &status) == 0 && S_ISDIR(status.st_mode);
	sqfs_obs_add(obs, "mount_smoke.stat_root", "%d", ok);
	ok = statfs(mount, &fs_status) == 0;
	sqfs_obs_add(obs, "mount_smoke.statfs_root", "%d", ok);

	ok = 0;
	fd = open(mount, O_RDONLY | O_DIRECTORY);
	if (fd >= 0) {
		ok = has_dot_entries(fd, buffer, sizeof(buffer));
		close(fd);
	}
	sqfs_obs_add(obs, "mount_smoke.readdir_root", "%d", ok);

	ok = 0;
	if (join_path(path, sizeof(path), mount, "/f_root.txt") == 0) {
		fd = open(path, O_RDONLY);
		if (fd >= 0) {
			char data[32];
			ssize_t first = read(fd, data, sizeof(data));

			if (first > 0) {
				ssize_t second = read(fd, data, sizeof(data));

				if (second == 0)
					ok = 1;
			}
			close(fd);
		}
	}
	sqfs_obs_add(obs, "mount_smoke.read_root_file", "%d", ok);
	sqfs_obs_add(obs, "mount_smoke.errno", "0");
	return 0;
}

static int op_erofs(const char *mount, struct sqfs_obs_set *obs)
{
	char existing[SQFS_MAX_PATH];
	char created[SQFS_MAX_PATH];
	char directory[SQFS_MAX_PATH];
	char renamed[SQFS_MAX_PATH];
	int fd;
	int rc;

	if (join_path(existing, sizeof(existing), mount, "/f_root.txt") != 0 ||
	    join_path(created, sizeof(created), mount, "/f_new.txt") != 0 ||
	    join_path(directory, sizeof(directory), mount, "/d_new") != 0 ||
	    join_path(renamed, sizeof(renamed), mount, "/f_renamed.txt") != 0)
		return 1;

	errno = 0;
	fd = open(existing, O_WRONLY);
	obs_errno(obs, "erofs.open_for_write", fd < 0 ? errno : 0);
	if (fd >= 0)
		close(fd);

	errno = 0;
	fd = open(created, O_CREAT | O_WRONLY, 0644);
	obs_errno(obs, "erofs.create", fd < 0 ? errno : 0);
	if (fd >= 0)
		close(fd);

	errno = 0;
	rc = mkdir(directory, 0755);
	obs_errno(obs, "erofs.mkdir", rc < 0 ? errno : 0);

	errno = 0;
	rc = unlink(existing);
	obs_errno(obs, "erofs.unlink", rc < 0 ? errno : 0);

	errno = 0;
	rc = rename(existing, renamed);
	obs_errno(obs, "erofs.rename", rc < 0 ? errno : 0);

	errno = 0;
	rc = truncate(existing, 0);
	obs_errno(obs, "erofs.truncate", rc < 0 ? errno : 0);
	return 0;
}

static void emit_stat(struct sqfs_obs_set *obs, const struct stat *status)
{
	sqfs_obs_add(obs, "stat.ino", "%llu",
		     (unsigned long long)status->st_ino);
	sqfs_obs_add(obs, "stat.mode", "%u", (unsigned int)status->st_mode);
	sqfs_obs_add(obs, "stat.size", "%lld", (long long)status->st_size);
	sqfs_obs_add(obs, "stat.nlink", "%llu",
		     (unsigned long long)status->st_nlink);
	sqfs_obs_add(obs, "stat.blocks", "%lld", (long long)status->st_blocks);
	sqfs_obs_add(obs, "stat.rdev", "%llu",
		     (unsigned long long)status->st_rdev);
	sqfs_obs_add(obs, "stat.uid", "%u", (unsigned int)status->st_uid);
	sqfs_obs_add(obs, "stat.gid", "%u", (unsigned int)status->st_gid);
	sqfs_obs_add(obs, "stat.atime", "%lld",
		     (long long)status->st_atim.tv_sec);
	sqfs_obs_add(obs, "stat.mtime", "%lld",
		     (long long)status->st_mtim.tv_sec);
	sqfs_obs_add(obs, "stat.ctime", "%lld",
		     (long long)status->st_ctim.tv_sec);
	sqfs_obs_add(obs, "stat.atime_nsec", "%ld",
		     (long)status->st_atim.tv_nsec);
	sqfs_obs_add(obs, "stat.mtime_nsec", "%ld",
		     (long)status->st_mtim.tv_nsec);
	sqfs_obs_add(obs, "stat.ctime_nsec", "%ld",
		     (long)status->st_ctim.tv_nsec);
}

static int op_stat(const char *mount, const char *relative,
		   struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	struct stat status;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	errno = 0;
	if (stat(path, &status) != 0) {
		obs_errno(obs, "stat.errno", errno);
		return 0;
	}
	sqfs_obs_add(obs, "stat.errno", "0");
	emit_stat(obs, &status);
	return 0;
}

static int op_stat_nofollow(const char *mount, const char *relative,
			    struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	struct stat status;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	errno = 0;
	if (lstat(path, &status) != 0) {
		obs_errno(obs, "stat.errno", errno);
		return 0;
	}
	sqfs_obs_add(obs, "stat.errno", "0");
	emit_stat(obs, &status);
	return 0;
}

static int op_statfs(const char *mount, const char *relative,
		     struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	struct statfs status;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return 1;
	errno = 0;
	if (statfs(path, &status) != 0) {
		obs_errno(obs, "statfs.errno", errno);
		return 0;
	}
	sqfs_obs_add(obs, "statfs.errno", "0");
	sqfs_obs_add(obs, "statfs.f_type", "%ld", (long)status.f_type);
	sqfs_obs_add(obs, "statfs.f_bsize", "%ld", (long)status.f_bsize);
	sqfs_obs_add(obs, "statfs.f_blocks", "%llu",
		     (unsigned long long)status.f_blocks);
	sqfs_obs_add(obs, "statfs.f_bfree", "%llu",
		     (unsigned long long)status.f_bfree);
	sqfs_obs_add(obs, "statfs.f_bavail", "%llu",
		     (unsigned long long)status.f_bavail);
	sqfs_obs_add(obs, "statfs.f_files", "%llu",
		     (unsigned long long)status.f_files);
	sqfs_obs_add(obs, "statfs.f_ffree", "%llu",
		     (unsigned long long)status.f_ffree);
	sqfs_obs_add(obs, "statfs.f_namelen", "%ld", (long)status.f_namelen);
	return 0;
}

static void set_dir_path(struct sqfs_obs_set *obs, const char *path)
{
	int written =
		snprintf(obs->dir_path, sizeof(obs->dir_path), "%s", path);

	if (written < 0 || (size_t)written >= sizeof(obs->dir_path))
		obs->overflow = 1;
}

static int op_readdir(const char *mount, const char *relative,
		      struct sqfs_obs_set *obs)
{
	char buffer[SQFS_READDIR_BUF];
	char hash[SQFS_SHA256_HEX_LEN];
	char path[SQFS_MAX_PATH];
	struct sqfs_ent first;
	struct sqfs_ent last;
	size_t count = 0;
	size_t i;
	int increasing = 0;
	int eof = 0;
	int fd;
	int rc;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		obs_errno(obs, "readdir.errno", errno);
		return 0;
	}
	errno = 0;
	rc = collect_dirents(fd, buffer, sizeof(buffer), obs->ents,
			     SQFS_MAX_ENTS, &count, &eof);
	close(fd);
	if (rc == SQFS_DIR_OVERFLOW) {
		fd = open(path, O_RDONLY | O_DIRECTORY);
		if (fd < 0) {
			obs_errno(obs, "readdir.errno", errno);
			return 0;
		}
		errno = 0;
		rc = collect_dirents_digest(fd, buffer, sizeof(buffer), &first,
					    &last, &count, &eof, &increasing,
					    hash);
		close(fd);
		if (rc != SQFS_DIR_OK) {
			obs_errno(obs, "readdir.errno",
				  errno != 0 ? errno : EIO);
			return 0;
		}
		obs->ent_count = 0;
		set_dir_path(obs, path);
		sqfs_obs_add(obs, "readdir.errno", "0");
		sqfs_obs_add(obs, "entries", "%zu", count);
		sqfs_obs_add(obs, "readdir.sha256", "%s", hash);
		return 0;
	}
	if (rc != SQFS_DIR_OK) {
		obs_errno(obs, "readdir.errno", errno != 0 ? errno : EIO);
		return 0;
	}
	obs->ent_count = count;
	set_dir_path(obs, path);
	sqfs_obs_add(obs, "readdir.errno", "0");
	sqfs_obs_add(obs, "entries", "%zu", count);
	for (i = 0; i < count; i++) {
		add_ent_name(obs, i);
		add_ent_type(obs, i);
		add_ent_ino(obs, i);
	}
	return 0;
}

static int op_readdir_dot(const char *mount, const char *relative,
			  struct sqfs_obs_set *obs)
{
	char buffer[SQFS_READDIR_BUF];
	char path[SQFS_MAX_PATH];
	size_t count = 0;
	int eof = 0;
	int fd;
	int rc;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		obs_errno(obs, "readdir_dot.errno", errno);
		return 0;
	}
	errno = 0;
	rc = collect_dirents(fd, buffer, sizeof(buffer), obs->ents,
			     SQFS_MAX_ENTS, &count, &eof);
	close(fd);
	if (rc != SQFS_DIR_OK) {
		obs_errno(obs, "readdir_dot.errno",
			  rc == SQFS_DIR_OVERFLOW ? EOVERFLOW :
						    (errno != 0 ? errno : EIO));
		return 0;
	}
	obs->ent_count = count;
	set_dir_path(obs, path);
	sqfs_obs_add(obs, "readdir_dot.errno", "0");
	sqfs_obs_add(obs, "entries", "%zu", count);
	if (count > 0) {
		add_ent_name(obs, 0);
		add_ent_type(obs, 0);
		add_ent_ino(obs, 0);
	}
	if (count > 1) {
		add_ent_name(obs, 1);
		add_ent_type(obs, 1);
		add_ent_ino(obs, 1);
	}
	return 0;
}

static int op_readdir_ino(const char *mount, const char *relative,
			  struct sqfs_obs_set *obs)
{
	char buffer[SQFS_READDIR_BUF];
	char path[SQFS_MAX_PATH];
	size_t count = 0;
	size_t stored = 0;
	size_t i;
	int eof = 0;
	int fd;
	int rc;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		obs_errno(obs, "readdir_ino.errno", errno);
		return 0;
	}
	errno = 0;
	rc = collect_dirents(fd, buffer, sizeof(buffer), obs->ents,
			     SQFS_MAX_ENTS, &count, &eof);
	close(fd);
	if (rc != SQFS_DIR_OK) {
		obs_errno(obs, "readdir_ino.errno",
			  rc == SQFS_DIR_OVERFLOW ? EOVERFLOW :
						    (errno != 0 ? errno : EIO));
		return 0;
	}
	for (i = 0; i < count; i++) {
		if (strcmp(obs->ents[i].name, ".") == 0 ||
		    strcmp(obs->ents[i].name, "..") == 0)
			continue;
		obs->ents[stored++] = obs->ents[i];
	}
	obs->ent_count = stored;
	set_dir_path(obs, path);
	sqfs_obs_add(obs, "readdir_ino.errno", "0");
	sqfs_obs_add(obs, "readdir_ino.entries", "%zu", stored);
	for (i = 0; i < stored; i++) {
		add_ent_name(obs, i);
		add_ent_ino(obs, i);
	}
	return 0;
}

static int op_readdir_small(const char *mount, const char *relative,
			    struct sqfs_obs_set *obs)
{
	struct sqfs_ent *large;
	char large_hash[SQFS_SHA256_HEX_LEN];
	char path[SQFS_MAX_PATH];
	char small_buffer[SQFS_SMALL_BUF];
	char large_buffer[SQFS_READDIR_BUF];
	char small_hash[SQFS_SHA256_HEX_LEN];
	size_t small_count = 0;
	size_t large_count = 0;
	size_t i;
	int small_increasing = 0;
	int small_eof = 0;
	int large_eof = 0;
	int same = 1;
	int fd;
	int rc;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		obs_errno(obs, "readdir_small.errno", errno);
		return 0;
	}
	errno = 0;
	rc = collect_dirents(fd, small_buffer, sizeof(small_buffer), obs->ents,
			     SQFS_MAX_ENTS, &small_count, &small_eof);
	close(fd);
	if (rc == SQFS_DIR_OVERFLOW)
		goto digest;
	if (rc != SQFS_DIR_OK) {
		obs_errno(obs, "readdir_small.errno", errno != 0 ? errno : EIO);
		return 0;
	}

	large = calloc(SQFS_MAX_ENTS, sizeof(*large));
	if (large == NULL)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		obs_errno(obs, "readdir_small.errno", errno);
		free(large);
		return 0;
	}
	errno = 0;
	rc = collect_dirents(fd, large_buffer, sizeof(large_buffer), large,
			     SQFS_MAX_ENTS, &large_count, &large_eof);
	close(fd);
	if (rc == SQFS_DIR_OVERFLOW) {
		free(large);
		goto digest;
	}
	if (rc != SQFS_DIR_OK) {
		obs_errno(obs, "readdir_small.errno", errno != 0 ? errno : EIO);
		free(large);
		return 0;
	}

	if (small_count != large_count) {
		same = 0;
	} else {
		for (i = 0; i < small_count; i++) {
			if (strcmp(obs->ents[i].name, large[i].name) != 0 ||
			    obs->ents[i].type != large[i].type ||
			    obs->ents[i].ino != large[i].ino) {
				same = 0;
				break;
			}
		}
	}
	obs->ent_count = small_count;
	set_dir_path(obs, path);
	sqfs_obs_add(obs, "readdir_small.errno", "0");
	sqfs_obs_add(obs, "entries", "%zu", small_count);
	sqfs_obs_add(obs, "sequence_eq", "%d", same);
	sqfs_obs_add(obs, "eof", "%d", small_eof);
	sqfs_obs_add(obs, "d_off", "%lld",
		     small_count > 0 ? obs->ents[small_count - 1].d_off : 0);
	free(large);
	return 0;

digest:
	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		obs_errno(obs, "readdir_small.errno", errno);
		return 0;
	}
	errno = 0;
	rc = collect_dirents_digest(fd, small_buffer, sizeof(small_buffer),
				    NULL, NULL, &small_count, &small_eof,
				    &small_increasing, small_hash);
	close(fd);
	if (rc != SQFS_DIR_OK) {
		obs_errno(obs, "readdir_small.errno", errno != 0 ? errno : EIO);
		return 0;
	}
	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		obs_errno(obs, "readdir_small.errno", errno);
		return 0;
	}
	errno = 0;
	rc = collect_dirents_digest(fd, large_buffer, sizeof(large_buffer),
				    NULL, NULL, &large_count, &large_eof, NULL,
				    large_hash);
	close(fd);
	if (rc != SQFS_DIR_OK) {
		obs_errno(obs, "readdir_small.errno", errno != 0 ? errno : EIO);
		return 0;
	}
	same = small_count == large_count && small_eof == large_eof &&
	       strcmp(small_hash, large_hash) == 0;
	obs->ent_count = 0;
	set_dir_path(obs, path);
	sqfs_obs_add(obs, "readdir_small.errno", "0");
	sqfs_obs_add(obs, "entries", "%zu", small_count);
	sqfs_obs_add(obs, "sequence_eq", "%d", same);
	sqfs_obs_add(obs, "eof", "%d", small_eof);
	sqfs_obs_add(obs, "readdir_small.sha256", "%s", small_hash);
	sqfs_obs_add(obs, "readdir_small.d_off_increasing", "%d",
		     small_increasing);
	return 0;
}

static int op_lookup(const char *mount, const char *relative,
		     struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	struct stat status;
	int stat_ok;
	int fd;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return 1;
	errno = 0;
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		obs_errno(obs, "lookup.errno", errno);
		sqfs_obs_add(obs, "lookup.is_reg", "0");
		sqfs_obs_add(obs, "lookup.stat", "0");
		return 0;
	}
	errno = 0;
	stat_ok = fstat(fd, &status) == 0;
	close(fd);
	sqfs_obs_add(obs, "lookup.errno", "0");
	sqfs_obs_add(obs, "lookup.is_reg", "%d",
		     stat_ok && S_ISREG(status.st_mode));
	stat_ok = stat(path, &status) == 0;
	sqfs_obs_add(obs, "lookup.stat", "%d", stat_ok);
	return 0;
}

static int op_lookup_errno(const char *mount, const char *relative,
			   struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	int fd;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return 1;
	errno = 0;
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		obs_errno(obs, "lookup_errno.errno", errno);
		return 0;
	}
	close(fd);
	sqfs_obs_add(obs, "lookup_errno.errno", "0");
	return 0;
}

static int op_name_too_long(const char *mount, struct sqfs_obs_set *obs)
{
	char name[258];
	char path[SQFS_MAX_PATH];
	int written;
	int fd;

	memset(name, 'n', 257);
	name[257] = '\0';
	written = snprintf(path, sizeof(path), "%s/%s", mount, name);
	if (written < 0 || (size_t)written >= sizeof(path))
		return 1;
	errno = 0;
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		obs_errno(obs, "name_too_long.errno", errno);
		return 0;
	}
	close(fd);
	sqfs_obs_add(obs, "name_too_long.errno", "0");
	return 0;
}

static int op_pread(const char *mount, const char *relative,
		    const char *offset_text, const char *count_text,
		    struct sqfs_obs_set *obs)
{
	char hash[SQFS_SHA256_HEX_LEN];
	char path[SQFS_MAX_PATH];
	char *buffer;
	off_t offset;
	size_t count;
	ssize_t got;
	int fd;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return 1;
	offset = (off_t)strtoll(offset_text, NULL, 0);
	count = (size_t)strtoull(count_text, NULL, 0);
	if (count > SQFS_PREAD_MAX)
		return 1;
	buffer = malloc(count > 0 ? count : 1);
	if (buffer == NULL) {
		errno = ENOMEM;
		return 1;
	}
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		obs_errno(obs, "pread.errno", errno);
		free(buffer);
		return 0;
	}
	errno = 0;
	got = pread(fd, buffer, count, offset);
	close(fd);
	if (got < 0) {
		obs_errno(obs, "pread.errno", errno);
		free(buffer);
		return 0;
	}
	sqfs_obs_add(obs, "pread.errno", "0");
	sqfs_obs_add(obs, "pread.size", "%zd", got);
	sqfs_sha256_hex(buffer, (size_t)got, hash);
	sqfs_obs_add(obs, "pread.sha256", "%s", hash);
	free(buffer);
	return 0;
}

static int op_read_empty(const char *mount, const char *relative,
			 struct sqfs_obs_set *obs)
{
	char hash[SQFS_SHA256_HEX_LEN];
	char path[SQFS_MAX_PATH];
	char byte;
	struct stat status;
	ssize_t got;
	int fd;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return 1;
	errno = 0;
	if (stat(path, &status) != 0) {
		obs_errno(obs, "read_empty.errno", errno);
		return 0;
	}
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		obs_errno(obs, "read_empty.errno", errno);
		return 0;
	}
	errno = 0;
	got = pread(fd, &byte, 1, 0);
	close(fd);
	if (got < 0) {
		obs_errno(obs, "read_empty.errno", errno);
		return 0;
	}
	sqfs_obs_add(obs, "read_empty.errno", "0");
	sqfs_obs_add(obs, "read_empty.size", "%zd", got);
	sqfs_sha256_hex(&byte, (size_t)got, hash);
	sqfs_obs_add(obs, "read_empty.sha256", "%s", hash);
	sqfs_obs_add(obs, "read_empty.st_size", "%lld",
		     (long long)status.st_size);
	sqfs_obs_add(obs, "read_empty.st_blocks", "%lld",
		     (long long)status.st_blocks);
	return 0;
}

/* ---------------------------------------------------------- fragment ops */

static int read_frag_file(const char *mount, const char *relative, size_t index,
			  struct sqfs_obs_set *obs)
{
	char hash[SQFS_SHA256_HEX_LEN];
	char key[SQFS_OBS_KEY_LEN];
	char path[SQFS_MAX_PATH];
	struct stat status;
	char *buffer;
	ssize_t total = 0;
	int fd;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		snprintf(key, sizeof(key), "frag.read.%zu.errno", index);
		obs_errno(obs, key, errno);
		return 0;
	}
	if (fstat(fd, &status) != 0 || status.st_size < 0 ||
	    status.st_size > (off_t)SQFS_PREAD_MAX) {
		snprintf(key, sizeof(key), "frag.read.%zu.errno", index);
		obs_errno(obs, key, errno != 0 ? errno : EIO);
		close(fd);
		return 0;
	}
	buffer = malloc(status.st_size > 0 ? (size_t)status.st_size : 1);
	if (buffer == NULL) {
		close(fd);
		return SQFS_OPS_FAILED;
	}
	while (total < status.st_size) {
		ssize_t nread = read(fd, buffer + total,
				     (size_t)(status.st_size - total));

		if (nread < 0) {
			snprintf(key, sizeof(key), "frag.read.%zu.errno",
				 index);
			obs_errno(obs, key, errno);
			close(fd);
			free(buffer);
			return 0;
		}
		if (nread == 0)
			break;
		total += nread;
	}
	close(fd);
	if (total != status.st_size) {
		snprintf(key, sizeof(key), "frag.read.%zu.errno", index);
		obs_errno(obs, key, EIO);
		free(buffer);
		return 0;
	}
	sqfs_sha256_hex(buffer, (size_t)total, hash);
	snprintf(key, sizeof(key), "frag.read.%zu.size", index);
	sqfs_obs_add(obs, key, "%zd", total);
	snprintf(key, sizeof(key), "frag.read.%zu.sha256", index);
	sqfs_obs_add(obs, key, "%s", hash);
	free(buffer);
	return 0;
}

static int count_root_entries(const char *path)
{
	char buffer[SQFS_READDIR_BUF];
	int count = 0;
	int fd;

	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0)
		return -1;
	for (;;) {
		long nread =
			syscall(SYS_getdents64, fd, buffer, sizeof(buffer));
		long position = 0;

		if (nread < 0) {
			close(fd);
			return -1;
		}
		if (nread == 0)
			break;
		while (position < nread) {
			struct linux_dirent64 *dirent =
				(struct linux_dirent64 *)(buffer + position);

			if (dirent->d_reclen == 0 ||
			    position + dirent->d_reclen > nread) {
				close(fd);
				return -1;
			}
			count++;
			position += dirent->d_reclen;
		}
	}
	close(fd);
	return count;
}

static int op_frag_smoke(const char *mount, char **parts, int nparts,
			 struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	struct stat status;
	int entries;
	int index;

	if (join_path(path, sizeof(path), mount, "/") != 0)
		return SQFS_OPS_FAILED;
	errno = 0;
	if (stat(path, &status) != 0) {
		obs_errno(obs, "frag.smoke.errno", errno);
		return 0;
	}
	sqfs_obs_add(obs, "frag.smoke.errno", "0");
	sqfs_obs_add(obs, "frag.smoke.root.mode", "%u",
		     (unsigned int)status.st_mode);
	sqfs_obs_add(obs, "frag.smoke.root.size", "%lld",
		     (long long)status.st_size);
	sqfs_obs_add(obs, "frag.smoke.root.nlink", "%llu",
		     (unsigned long long)status.st_nlink);
	entries = count_root_entries(path);
	sqfs_obs_add(obs, "frag.smoke.root.entries", "%d", entries);
	for (index = 1; index < nparts; index++)
		read_frag_file(mount, parts[index], (size_t)(index - 1), obs);
	return 0;
}

static int op_frag_read(const char *mount, char **parts, int nparts,
			struct sqfs_obs_set *obs)
{
	int index;

	for (index = 1; index < nparts; index++)
		read_frag_file(mount, parts[index], (size_t)(index - 1), obs);
	return 0;
}

static int op_frag_tail(const char *mount, const char *relative,
			const char *offset_text, const char *count_text,
			struct sqfs_obs_set *obs)
{
	char hash[SQFS_SHA256_HEX_LEN];
	char path[SQFS_MAX_PATH];
	char *buffer;
	off_t offset;
	size_t count;
	ssize_t got;
	int fd;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	offset = (off_t)strtoll(offset_text, NULL, 0);
	count = (size_t)strtoull(count_text, NULL, 0);
	if (count > SQFS_PREAD_MAX)
		return SQFS_OPS_FAILED;
	buffer = malloc(count > 0 ? count : 1);
	if (buffer == NULL)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		obs_errno(obs, "frag.tail.errno", errno);
		free(buffer);
		return 0;
	}
	errno = 0;
	got = pread(fd, buffer, count, offset);
	close(fd);
	if (got < 0) {
		obs_errno(obs, "frag.tail.errno", errno);
		free(buffer);
		return 0;
	}
	sqfs_sha256_hex(buffer, (size_t)got, hash);
	sqfs_obs_add(obs, "frag.tail.size", "%zd", got);
	sqfs_obs_add(obs, "frag.tail.sha256", "%s", hash);
	free(buffer);
	return 0;
}

static int op_stat_errno(const char *mount, const char *relative,
			 struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	struct stat status;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	errno = 0;
	if (stat(path, &status) != 0)
		obs_errno(obs, "stat.errno", errno);
	else
		sqfs_obs_add(obs, "stat.errno", "0");
	return 0;
}

static int op_pread_errno(const char *mount, const char *relative,
			  const char *offset_text, const char *count_text,
			  struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	char *buffer;
	off_t offset;
	size_t count;
	ssize_t got;
	int fd;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	offset = (off_t)strtoll(offset_text, NULL, 0);
	count = (size_t)strtoull(count_text, NULL, 0);
	if (count > SQFS_PREAD_MAX)
		return SQFS_OPS_FAILED;
	buffer = malloc(count > 0 ? count : 1);
	if (buffer == NULL)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		obs_errno(obs, "pread.errno", errno);
		free(buffer);
		return 0;
	}
	errno = 0;
	got = pread(fd, buffer, count, offset);
	close(fd);
	if (got < 0)
		obs_errno(obs, "pread.errno", errno);
	else
		sqfs_obs_add(obs, "pread.errno", "0");
	free(buffer);
	return 0;
}

static int op_read(const char *mount, const char *relative,
		   struct sqfs_obs_set *obs)
{
	char hash[SQFS_SHA256_HEX_LEN];
	char path[SQFS_MAX_PATH];
	struct stat status;
	char *buffer;
	ssize_t total = 0;
	int fd;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		obs_errno(obs, "read.errno", errno);
		return 0;
	}
	if (fstat(fd, &status) != 0) {
		obs_errno(obs, "read.errno", errno);
		close(fd);
		return 0;
	}
	if (status.st_size < 0) {
		obs_errno(obs, "read.errno", EINVAL);
		close(fd);
		return 0;
	}
	buffer = malloc(status.st_size > 0 ? (size_t)status.st_size : 1);
	if (buffer == NULL) {
		close(fd);
		return SQFS_OPS_FAILED;
	}
	while (total < status.st_size) {
		ssize_t got = read(fd, buffer + total,
				   (size_t)(status.st_size - total));

		if (got < 0) {
			obs_errno(obs, "read.errno", errno);
			close(fd);
			free(buffer);
			return 0;
		}
		if (got == 0)
			break;
		total += got;
	}
	close(fd);
	if (total != status.st_size) {
		obs_errno(obs, "read.errno", EIO);
		free(buffer);
		return 0;
	}
	sqfs_sha256_hex(buffer, (size_t)total, hash);
	sqfs_obs_add(obs, "read.errno", "0");
	sqfs_obs_add(obs, "read.size", "%zd", total);
	sqfs_obs_add(obs, "read.sha256", "%s", hash);
	free(buffer);
	return 0;
}

static int op_read_errno(const char *mount, const char *relative,
			 const char *offset_text, struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	char byte;
	off_t offset;
	ssize_t got;
	int fd;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	offset = (off_t)strtoll(offset_text, NULL, 0);
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		obs_errno(obs, "read.errno", errno);
		return 0;
	}
	errno = 0;
	got = pread(fd, &byte, 1, offset);
	close(fd);
	if (got < 0)
		obs_errno(obs, "read.errno", errno);
	else
		sqfs_obs_add(obs, "read.errno", "0");
	return 0;
}

static int op_seekdir(const char *mount, const char *relative,
		      const char *position_text, const char *buffer_text,
		      struct sqfs_obs_set *obs)
{
	char buffer[SQFS_READDIR_BUF];
	char hash[SQFS_SHA256_HEX_LEN];
	char path[SQFS_MAX_PATH];
	struct sqfs_ent first;
	struct sqfs_ent last;
	size_t buffer_size = sizeof(buffer);
	size_t count = 0;
	off_t position;
	int eof = 0;
	int fd;
	int rc;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	position = (off_t)strtoll(position_text, NULL, 0);
	if (buffer_text != NULL) {
		unsigned long long requested = strtoull(buffer_text, NULL, 0);

		if (requested < 64 || requested > sizeof(buffer))
			return SQFS_OPS_FAILED;
		buffer_size = (size_t)requested;
	}
	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		obs_errno(obs, "seekdir.errno", errno);
		return 0;
	}
	if (lseek(fd, position, SEEK_SET) < 0) {
		obs_errno(obs, "seekdir.errno", errno);
		close(fd);
		return 0;
	}
	errno = 0;
	rc = collect_dirents_digest(fd, buffer, buffer_size, &first, &last,
				    &count, &eof, NULL, hash);
	close(fd);
	if (rc != SQFS_DIR_OK) {
		obs_errno(obs, "seekdir.errno", errno != 0 ? errno : EIO);
		return 0;
	}
	sqfs_obs_add(obs, "seekdir.errno", "0");
	sqfs_obs_add(obs, "seekdir.entries", "%zu", count);
	sqfs_obs_add(obs, "seekdir.eof", "%d", eof);
	sqfs_obs_add(obs, "seekdir.sha256", "%s", hash);
	if (count > 0) {
		sqfs_obs_add(obs, "seekdir.first_name", "%s", first.name);
		sqfs_obs_add(obs, "seekdir.first_ino", "%llu", first.ino);
		sqfs_obs_add(obs, "seekdir.first_type", "%u", first.type);
		sqfs_obs_add(obs, "seekdir.last_name", "%s", last.name);
		sqfs_obs_add(obs, "seekdir.last_ino", "%llu", last.ino);
		sqfs_obs_add(obs, "seekdir.last_type", "%u", last.type);
	}
	return 0;
}

static int op_xattr_list(const char *mount, const char *relative,
			 const char *size_text, const char *mode,
			 struct sqfs_obs_set *obs)
{
	char buffer[8192];
	char hash[SQFS_SHA256_HEX_LEN];
	char path[SQFS_MAX_PATH];
	size_t requested;
	size_t position = 0;
	size_t index = 0;
	long long got;
	int as_user;
	int error;
	int rc;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	requested = (size_t)strtoull(size_text, NULL, 0);
	if (requested > sizeof(buffer))
		return SQFS_OPS_FAILED;
	as_user = strcmp(mode, "user") == 0;
	rc = xattr_call(SQFS_XATTR_LIST, path, NULL, NULL, requested, as_user,
			buffer, sizeof(buffer), &got, &error);
	if (rc != 0)
		return SQFS_OPS_FAILED;
	if (error != 0) {
		obs_errno(obs, "listxattr.errno", error);
		return 0;
	}
	sqfs_obs_add(obs, "listxattr.errno", "0");
	sqfs_obs_add(obs, "listxattr.total", "%lld", got);
	if (requested == 0)
		return 0;
	sqfs_sha256_hex(buffer, (size_t)got, hash);
	sqfs_obs_add(obs, "listxattr.sha256", "%s", hash);
	while (position < (size_t)got) {
		size_t end = position;
		char key[SQFS_OBS_KEY_LEN];
		int written;

		while (end < (size_t)got && buffer[end] != '\0')
			end++;
		written = snprintf(key, sizeof(key), "listxattr.ent%zu", index);
		if (written < 0 || (size_t)written >= sizeof(key)) {
			obs->overflow = 1;
			return SQFS_OPS_FAILED;
		}
		sqfs_obs_add(obs, key, "%.*s", (int)(end - position),
			     buffer + position);
		position = end + 1;
		index++;
	}
	return 0;
}

static int op_xattr_get(const char *mount, const char *relative,
			const char *name, const char *size_text,
			const char *mode, struct sqfs_obs_set *obs)
{
	char buffer[8192];
	char hash[SQFS_SHA256_HEX_LEN];
	char path[SQFS_MAX_PATH];
	size_t requested;
	long long got;
	int as_user;
	int error;
	int rc;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	requested = (size_t)strtoull(size_text, NULL, 0);
	if (requested > sizeof(buffer))
		return SQFS_OPS_FAILED;
	as_user = strcmp(mode, "user") == 0;
	rc = xattr_call(SQFS_XATTR_GET, path, name, NULL, requested, as_user,
			buffer, sizeof(buffer), &got, &error);
	if (rc != 0)
		return SQFS_OPS_FAILED;
	if (error != 0) {
		obs_errno(obs, "xattr.errno", error);
		return 0;
	}
	sqfs_obs_add(obs, "xattr.errno", "0");
	sqfs_obs_add(obs, "xattr.size", "%lld", got);
	if (requested > 0) {
		sqfs_sha256_hex(buffer, (size_t)got, hash);
		sqfs_obs_add(obs, "xattr.sha256", "%s", hash);
	}
	return 0;
}

static int op_xattr_set(const char *mount, const char *relative,
			const char *name, const char *value, const char *mode,
			struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	long long got;
	int as_user;
	int error;
	int rc;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	as_user = strcmp(mode, "user") == 0;
	rc = xattr_call(SQFS_XATTR_SET, path, name, value, 0, as_user, NULL, 0,
			&got, &error);
	if (rc != 0)
		return SQFS_OPS_FAILED;
	obs_errno(obs, "xattr.errno", error);
	return 0;
}

static int op_xattr_remove(const char *mount, const char *relative,
			   const char *name, const char *mode,
			   struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	long long got;
	int as_user;
	int error;
	int rc;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	as_user = strcmp(mode, "user") == 0;
	rc = xattr_call(SQFS_XATTR_REMOVE, path, name, NULL, 0, as_user, NULL,
			0, &got, &error);
	if (rc != 0)
		return SQFS_OPS_FAILED;
	obs_errno(obs, "xattr.errno", error);
	return 0;
}

static int compare_names(const void *left, const void *right)
{
	const char *const *a = left;
	const char *const *b = right;

	return strcmp(*a, *b);
}

static int op_names(const char *mount, const char *relative,
		    struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	char *names[SQFS_MAX_ENTS];
	struct dirent *entry;
	size_t count = 0;
	size_t index;
	DIR *dir;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	dir = opendir(path);
	if (dir == NULL) {
		obs_errno(obs, "names.errno", errno);
		return 0;
	}
	while ((entry = readdir(dir)) != NULL) {
		if (strcmp(entry->d_name, ".") == 0 ||
		    strcmp(entry->d_name, "..") == 0)
			continue;
		if (count >= SQFS_MAX_ENTS)
			break;
		names[count] = strdup(entry->d_name);
		if (names[count] == NULL)
			break;
		count++;
	}
	closedir(dir);
	qsort(names, count, sizeof(names[0]), compare_names);
	sqfs_obs_add(obs, "names.errno", "0");
	sqfs_obs_add(obs, "names.count", "%zu", count);
	for (index = 0; index < count; index++) {
		char key[SQFS_OBS_KEY_LEN];
		int written = snprintf(key, sizeof(key), "names.ent%zu", index);

		if (written < 0 || (size_t)written >= sizeof(key)) {
			obs->overflow = 1;
			break;
		}
		sqfs_obs_add(obs, key, "%s", names[index]);
	}
	for (index = 0; index < count; index++)
		free(names[index]);
	return 0;
}

static int op_special_read(const char *mount, const char *relative,
			   struct sqfs_obs_set *obs)
{
	char buffer[4096];
	char path[SQFS_MAX_PATH];
	ssize_t read1;
	ssize_t read2;
	ssize_t read3;
	int error = 0;
	int fd;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY | O_NONBLOCK);
	if (fd < 0) {
		sqfs_obs_add(obs, "special.open", "-1");
		obs_errno(obs, "special.errno", errno);
		return 0;
	}
	sqfs_obs_add(obs, "special.open", "0");
	read1 = read(fd, buffer, sizeof(buffer));
	if (read1 < 0)
		error = errno;
	read2 = read(fd, buffer, 0);
	if (read2 < 0)
		error = errno;
	read3 = read(fd, buffer, sizeof(buffer));
	if (read3 < 0)
		error = errno;
	close(fd);
	obs_errno(obs, "special.errno", error);
	sqfs_obs_add(obs, "special.read1", "%zd", read1);
	sqfs_obs_add(obs, "special.read2", "%zd", read2);
	sqfs_obs_add(obs, "special.read3", "%zd", read3);
	return 0;
}

static int op_readdir_errno(const char *mount, const char *relative,
			    const char *size_text, struct sqfs_obs_set *obs)
{
	char buffer[512];
	char path[SQFS_MAX_PATH];
	size_t buffer_size;
	size_t count = 0;
	size_t index;
	int failed = 0;
	int fd;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	buffer_size = (size_t)strtoull(size_text, NULL, 0);
	if (buffer_size == 0 || buffer_size > sizeof(buffer))
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		obs_errno(obs, "readdir_errno.errno", errno);
		return 0;
	}
	for (;;) {
		long nread = syscall(SYS_getdents64, fd, buffer, buffer_size);
		long position = 0;

		if (nread < 0) {
			obs_errno(obs, "readdir_errno.errno", errno);
			failed = 1;
			break;
		}
		if (nread == 0) {
			sqfs_obs_add(obs, "readdir_errno.errno", "0");
			break;
		}
		if ((size_t)nread > buffer_size) {
			obs_errno(obs, "readdir_errno.errno", EIO);
			failed = 1;
			break;
		}
		while (position < nread) {
			struct linux_dirent64 *dirent =
				(struct linux_dirent64 *)(buffer + position);
			size_t header = offsetof(struct linux_dirent64, d_name);
			size_t name_size;

			if (dirent->d_reclen < header + 1 ||
			    position + (long)dirent->d_reclen > nread) {
				obs_errno(obs, "readdir_errno.errno", EIO);
				failed = 1;
				break;
			}
			name_size = dirent->d_reclen - header;
			if (memchr(dirent->d_name, '\0', name_size) == NULL) {
				obs_errno(obs, "readdir_errno.errno", EIO);
				failed = 1;
				break;
			}
			if (count < SQFS_MAX_ENTS) {
				snprintf(obs->ents[count].name,
					 sizeof(obs->ents[count].name), "%s",
					 dirent->d_name);
				obs->ents[count].type = dirent->d_type;
				obs->ents[count].ino =
					(unsigned long long)dirent->d_ino;
			}
			count++;
			position += dirent->d_reclen;
		}
		if (failed)
			break;
	}
	close(fd);
	sqfs_obs_add(obs, "entries", "%zu",
		     count < SQFS_MAX_ENTS ? count : SQFS_MAX_ENTS);
	for (index = 0; index < count && index < SQFS_MAX_ENTS; index++)
		add_ent_name(obs, index);
	return 0;
}

#define CONC_THREADS 8
#define CONC_ROUNDS 2
#define CONC_MAX_ITEMS 8
#define CONC_NAME_LEN 257
#define CONC_IO_CHUNK (1024 * 1024)

struct conc_ent {
	char name[CONC_NAME_LEN];
	unsigned long long ino;
	int type;
	long long d_off;
};

struct conc_item {
	char path[SQFS_MAX_PATH];
	off_t offset;
	size_t length;
};

static int conc_read_exact(int fd, off_t offset, size_t length, char *buffer,
			   unsigned long long *bytes)
{
	size_t total = 0;

	while (total < length) {
		ssize_t got = pread(fd, buffer + total, length - total,
				    offset + (off_t)total);

		if (got < 0)
			return -1;
		if (got == 0)
			break;
		total += (size_t)got;
	}
	*bytes = (unsigned long long)total;
	return 0;
}

static int conc_hash_range(int fd, off_t offset, size_t length,
			   char hash[SQFS_SHA256_HEX_LEN],
			   unsigned long long *bytes)
{
	char *buffer = malloc(length ? length : 1);

	if (buffer == NULL)
		return -1;
	if (conc_read_exact(fd, offset, length, buffer, bytes) != 0) {
		free(buffer);
		return -1;
	}
	sqfs_sha256_hex(buffer, (size_t)*bytes, hash);
	free(buffer);
	return 0;
}

static int conc_parse_items(const char *text, struct conc_item *items, int max)
{
	char *copy = strdup(text);
	char *save = NULL;
	char *token;
	int count = 0;

	if (copy == NULL)
		return -1;
	for (token = strtok_r(copy, ",", &save); token != NULL;
	     token = strtok_r(NULL, ",", &save)) {
		char *at;
		char *plus;

		if (count >= max)
			break;
		at = strchr(token, '@');
		if (at == NULL)
			break;
		*at++ = '\0';
		plus = strchr(at, '+');
		if (plus == NULL)
			break;
		*plus++ = '\0';
		snprintf(items[count].path, sizeof(items[count].path), "%s",
			 token);
		items[count].offset = (off_t)strtoll(at, NULL, 0);
		items[count].length = (size_t)strtoull(plus, NULL, 0);
		count++;
	}
	free(copy);
	return count;
}

static int conc_parse_chunks(const char *text, size_t *chunks, int max)
{
	char *copy = strdup(text);
	char *save = NULL;
	char *token;
	int count = 0;

	if (copy == NULL)
		return -1;
	for (token = strtok_r(copy, ",", &save); token != NULL;
	     token = strtok_r(NULL, ",", &save)) {
		if (count >= max)
			break;
		chunks[count++] = (size_t)strtoull(token, NULL, 0);
	}
	free(copy);
	return count;
}

static int conc_scan_entries(int fd, struct conc_ent *entries, size_t max,
			     size_t *count)
{
	char buffer[8192];

	*count = 0;
	for (;;) {
		long got = syscall(SYS_getdents64, fd, buffer, sizeof(buffer));
		long position = 0;

		if (got < 0)
			return -1;
		if (got == 0)
			break;
		while (position < got) {
			struct linux_dirent64 *entry =
				(struct linux_dirent64 *)(buffer + position);

			if (strcmp(entry->d_name, ".") != 0 &&
			    strcmp(entry->d_name, "..") != 0) {
				if (*count >= max)
					return -1;
				snprintf(entries[*count].name, CONC_NAME_LEN,
					 "%s", entry->d_name);
				entries[*count].ino =
					(unsigned long long)entry->d_ino;
				entries[*count].type = (int)entry->d_type;
				entries[*count].d_off = (long long)entry->d_off;
				(*count)++;
			}
			position += entry->d_reclen;
		}
	}
	return 0;
}

static int conc_compare_names(const void *left, const void *right)
{
	const char *const *a = left;
	const char *const *b = right;

	return strcmp(*a, *b);
}

static void conc_names_digest(const struct conc_ent *entries, size_t count,
			      char hash[SQFS_SHA256_HEX_LEN])
{
	const char **names = malloc((count ? count : 1) * sizeof(*names));
	size_t total = 0;
	size_t index;
	char *blob;
	size_t cursor = 0;

	if (names == NULL) {
		snprintf(hash, SQFS_SHA256_HEX_LEN, "-");
		return;
	}
	for (index = 0; index < count; index++) {
		names[index] = entries[index].name;
		total += strlen(entries[index].name) + 1;
	}
	qsort(names, count, sizeof(*names), conc_compare_names);
	blob = malloc(total ? total : 1);
	if (blob == NULL) {
		free(names);
		snprintf(hash, SQFS_SHA256_HEX_LEN, "-");
		return;
	}
	for (index = 0; index < count; index++) {
		size_t length = strlen(names[index]);

		memcpy(blob + cursor, names[index], length);
		cursor += length;
		blob[cursor++] = '\n';
	}
	sqfs_sha256_hex(blob, cursor, hash);
	free(blob);
	free(names);
}

static int conc_seq_equal(const struct conc_ent *left,
			  const struct conc_ent *right, size_t count)
{
	size_t index;

	for (index = 0; index < count; index++) {
		if (left[index].ino != right[index].ino ||
		    left[index].type != right[index].type ||
		    left[index].d_off != right[index].d_off ||
		    strcmp(left[index].name, right[index].name) != 0)
			return 0;
	}
	return 1;
}

static int conc_start_threads(pthread_t *threads, int *created,
			      void *(*worker)(void *), void *args, size_t size)
{
	int index;

	*created = 0;
	for (index = 0; index < CONC_THREADS; index++) {
		if (pthread_create(&threads[index], NULL, worker,
				   (char *)args + (size_t)index * size) != 0) {
			int joined;

			for (joined = 0; joined < *created; joined++)
				pthread_cancel(threads[joined]);
			for (joined = 0; joined < *created; joined++)
				pthread_join(threads[joined], NULL);
			*created = 0;
			return -1;
		}
		(*created)++;
	}
	return 0;
}

static void conc_join_threads(pthread_t *threads, int created)
{
	int index;

	for (index = 0; index < created; index++)
		pthread_join(threads[index], NULL);
}

struct conc_same_arg {
	char path[SQFS_MAX_PATH];
	const char *reference;
	size_t size;
	size_t chunk;
	pthread_barrier_t *barrier;
	int rounds;
	int ok[CONC_ROUNDS];
	long probes[CONC_ROUNDS][3];
};

static void *conc_same_worker(void *data)
{
	struct conc_same_arg *arg = data;
	char *buffer = malloc(arg->chunk ? arg->chunk : 1);
	int fd = open(arg->path, O_RDONLY);
	int round;

	if (buffer == NULL && fd >= 0) {
		close(fd);
		fd = -1;
	}
	for (round = 0; round < arg->rounds; round++) {
		off_t position = 0;
		int ok = fd >= 0;

		pthread_barrier_wait(arg->barrier);
		while (ok && position < (off_t)arg->size) {
			size_t take = arg->size - (size_t)position;

			if (take > arg->chunk)
				take = arg->chunk;
			if (pread(fd, buffer, take, position) !=
				    (ssize_t)take ||
			    memcmp(buffer, arg->reference + position, take) !=
				    0)
				ok = 0;
			else
				position += (off_t)take;
		}
		if (ok) {
			char probe[16];
			ssize_t one;
			ssize_t cross;
			ssize_t eof;

			errno = 0;
			one = pread(fd, probe, 1, 0);
			cross = pread(fd, probe, 10, (off_t)arg->size - 2);
			eof = pread(fd, probe, 10, (off_t)arg->size);
			arg->probes[round][0] = (long)one;
			arg->probes[round][1] = (long)cross;
			arg->probes[round][2] = (long)eof;
			if (one != 1 || cross != 2 || eof != 0)
				ok = 0;
		}
		arg->ok[round] = ok;
		pthread_barrier_wait(arg->barrier);
	}
	if (fd >= 0)
		close(fd);
	free(buffer);
	return NULL;
}

static int op_concurrent_same(const char *mount, char **parts, int nparts,
			      struct sqfs_obs_set *obs)
{
	struct conc_same_arg args[CONC_THREADS];
	pthread_barrier_t barrier;
	pthread_t threads[CONC_THREADS];
	size_t chunks[CONC_THREADS];
	char path[SQFS_MAX_PATH];
	char hash[SQFS_SHA256_HEX_LEN];
	char *reference;
	struct stat status;
	unsigned long long bytes = 0;
	size_t size;
	int count;
	int created = 0;
	int ok = 1;
	int fd;
	int index;
	int round;

	if (nparts != 4)
		return SQFS_OPS_BAD_ARITY;
	if (join_path(path, sizeof(path), mount, parts[2]) != 0)
		return SQFS_OPS_FAILED;
	count = conc_parse_chunks(parts[3], chunks, CONC_THREADS);
	if (count != CONC_THREADS)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY);
	if (fd < 0 || fstat(fd, &status) != 0) {
		if (fd >= 0)
			close(fd);
		obs_errno(obs, "concurrency.errno", errno);
		return 0;
	}
	if (status.st_size < 0) {
		close(fd);
		return SQFS_OPS_FAILED;
	}
	size = (size_t)status.st_size;
	reference = malloc(size ? size : 1);
	if (reference == NULL) {
		close(fd);
		return SQFS_OPS_FAILED;
	}
	if (conc_read_exact(fd, 0, size, reference, &bytes) != 0 ||
	    bytes != size) {
		free(reference);
		close(fd);
		obs_errno(obs, "concurrency.errno", EIO);
		return 0;
	}
	sqfs_sha256_hex(reference, size, hash);
	close(fd);

	memset(args, 0, sizeof(args));
	if (pthread_barrier_init(&barrier, NULL, CONC_THREADS) != 0) {
		free(reference);
		return SQFS_OPS_FAILED;
	}
	for (index = 0; index < CONC_THREADS; index++) {
		snprintf(args[index].path, sizeof(args[index].path), "%s",
			 path);
		args[index].reference = reference;
		args[index].size = size;
		args[index].chunk = chunks[index];
		args[index].barrier = &barrier;
		args[index].rounds = CONC_ROUNDS;
	}
	if (conc_start_threads(threads, &created, conc_same_worker, args,
			       sizeof(*args)) != 0) {
		pthread_barrier_destroy(&barrier);
		free(reference);
		return SQFS_OPS_FAILED;
	}
	conc_join_threads(threads, created);
	pthread_barrier_destroy(&barrier);
	for (index = 0; index < CONC_THREADS; index++)
		for (round = 0; round < CONC_ROUNDS; round++)
			if (!args[index].ok[round])
				ok = 0;
	free(reference);

	sqfs_obs_add(obs, "concurrency.errno", "0");
	sqfs_obs_add(obs, "concurrency.size", "%zu", size);
	sqfs_obs_add(obs, "concurrency.sha256", "%s", hash);
	sqfs_obs_add(obs, "concurrency.probe_one", "%ld", args[0].probes[0][0]);
	sqfs_obs_add(obs, "concurrency.probe_cross", "%ld",
		     args[0].probes[0][1]);
	sqfs_obs_add(obs, "concurrency.probe_eof", "%ld", args[0].probes[0][2]);
	sqfs_obs_add(obs, "concurrency.ok", "%d", ok);
	return 0;
}

struct conc_diff_arg {
	char path[SQFS_MAX_PATH];
	off_t offset;
	size_t length;
	pthread_barrier_t *barrier;
	int ok;
	unsigned long long bytes;
	char hash[SQFS_SHA256_HEX_LEN];
};

static void *conc_diff_worker(void *data)
{
	struct conc_diff_arg *arg = data;
	int fd;

	snprintf(arg->hash, sizeof(arg->hash), "-");
	arg->bytes = 0;
	arg->ok = 0;
	fd = open(arg->path, O_RDONLY);
	pthread_barrier_wait(arg->barrier);
	if (fd < 0)
		return NULL;
	arg->ok = conc_hash_range(fd, arg->offset, arg->length, arg->hash,
				  &arg->bytes) == 0;
	close(fd);
	return NULL;
}

static int op_concurrent_diff(const char *mount, char **parts, int nparts,
			      struct sqfs_obs_set *obs)
{
	struct conc_item items[CONC_MAX_ITEMS];
	struct conc_diff_arg args[CONC_THREADS];
	char reference[CONC_THREADS][SQFS_SHA256_HEX_LEN];
	pthread_barrier_t barrier;
	pthread_t threads[CONC_THREADS];
	unsigned long long reference_bytes[CONC_THREADS];
	int count;
	int created = 0;
	int ok = 1;
	int index;

	if (nparts != 3)
		return SQFS_OPS_BAD_ARITY;
	count = conc_parse_items(parts[2], items, CONC_MAX_ITEMS);
	if (count != CONC_THREADS)
		return SQFS_OPS_FAILED;
	memset(args, 0, sizeof(args));
	for (index = 0; index < CONC_THREADS; index++) {
		int fd;

		if (join_path(args[index].path, sizeof(args[index].path), mount,
			      items[index].path) != 0)
			return SQFS_OPS_FAILED;
		args[index].offset = items[index].offset;
		args[index].length = items[index].length;
		snprintf(args[index].hash, sizeof(args[index].hash), "-");
		fd = open(args[index].path, O_RDONLY);
		if (fd < 0)
			return SQFS_OPS_FAILED;
		if (conc_hash_range(fd, args[index].offset, args[index].length,
				    reference[index],
				    &reference_bytes[index]) != 0) {
			close(fd);
			return SQFS_OPS_FAILED;
		}
		close(fd);
	}
	if (pthread_barrier_init(&barrier, NULL, CONC_THREADS) != 0)
		return SQFS_OPS_FAILED;
	for (index = 0; index < CONC_THREADS; index++)
		args[index].barrier = &barrier;
	if (conc_start_threads(threads, &created, conc_diff_worker, args,
			       sizeof(*args)) != 0) {
		pthread_barrier_destroy(&barrier);
		return SQFS_OPS_FAILED;
	}
	conc_join_threads(threads, created);
	pthread_barrier_destroy(&barrier);
	sqfs_obs_add(obs, "concurrency.errno", "0");
	for (index = 0; index < CONC_THREADS; index++) {
		char key[SQFS_OBS_KEY_LEN];

		if (!args[index].ok ||
		    args[index].bytes != reference_bytes[index] ||
		    strcmp(args[index].hash, reference[index]) != 0)
			ok = 0;
		snprintf(key, sizeof(key), "concurrency.item%d.sha256", index);
		sqfs_obs_add(obs, key, "%s", args[index].hash);
		snprintf(key, sizeof(key), "concurrency.item%d.size", index);
		sqfs_obs_add(obs, key, "%llu", args[index].bytes);
	}
	sqfs_obs_add(obs, "concurrency.ok", "%d", ok);
	return 0;
}

struct conc_dir_arg {
	char path[SQFS_MAX_PATH];
	int seek;
	size_t discard;
	long long target;
	const struct conc_ent *reference;
	size_t reference_count;
	pthread_barrier_t *barrier;
	int ok;
	size_t count;
	struct conc_ent entries[512];
};

static void conc_discard_entries(int fd, size_t wanted)
{
	char buffer[8192];
	size_t seen = 0;

	while (seen < wanted) {
		long got = syscall(SYS_getdents64, fd, buffer, sizeof(buffer));
		long position = 0;

		if (got <= 0)
			return;
		while (position < got && seen < wanted) {
			struct linux_dirent64 *entry =
				(struct linux_dirent64 *)(buffer + position);

			seen++;
			position += entry->d_reclen;
		}
	}
}

static void *conc_dir_worker(void *data)
{
	struct conc_dir_arg *arg = data;
	int fd;

	fd = open(arg->path, O_RDONLY | O_DIRECTORY);
	pthread_barrier_wait(arg->barrier);
	arg->ok = 0;
	if (fd >= 0) {
		if (!arg->seek)
			arg->ok = conc_scan_entries(fd, arg->entries, 512,
						    &arg->count) == 0;
		else {
			off_t position = (off_t)arg->target;

			conc_discard_entries(fd, arg->discard);
			if (arg->target >= 1 &&
			    (size_t)arg->target <= arg->reference_count)
				position =
					(off_t)arg->reference[arg->target - 1]
						.d_off;
			if (lseek(fd, position, SEEK_SET) >= 0)
				arg->ok = conc_scan_entries(fd, arg->entries,
							    512,
							    &arg->count) == 0;
		}
		close(fd);
	}
	return NULL;
}

static int op_concurrent_readdir(const char *mount, char **parts, int nparts,
				 struct sqfs_obs_set *obs)
{
	struct conc_ent reference[512];
	struct conc_dir_arg args[CONC_THREADS];
	pthread_barrier_t barrier;
	pthread_t threads[CONC_THREADS];
	char path[SQFS_MAX_PATH];
	char names_hash[SQFS_SHA256_HEX_LEN];
	size_t ref_count = 0;
	size_t from;
	size_t step;
	int count;
	int created = 0;
	int ok;
	int fd;
	int index;

	if (nparts != 6)
		return SQFS_OPS_BAD_ARITY;
	if (join_path(path, sizeof(path), mount, parts[2]) != 0)
		return SQFS_OPS_FAILED;
	from = (size_t)strtoull(parts[3], NULL, 0);
	step = (size_t)strtoull(parts[4], NULL, 0);
	count = 0;
	{
		char *copy = strdup(parts[5]);
		char *save = NULL;
		char *token;

		if (copy == NULL)
			return SQFS_OPS_FAILED;
		for (token = strtok_r(copy, ",", &save); token != NULL;
		     token = strtok_r(NULL, ",", &save))
			count++;
		free(copy);
	}
	if (count != 4)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		obs_errno(obs, "concurrency.errno", errno);
		return 0;
	}
	if (conc_scan_entries(fd, reference, 512, &ref_count) != 0) {
		close(fd);
		return SQFS_OPS_FAILED;
	}
	close(fd);
	conc_names_digest(reference, ref_count, names_hash);

	memset(args, 0, sizeof(args));
	for (index = 0; index < CONC_THREADS; index++) {
		snprintf(args[index].path, sizeof(args[index].path), "%s",
			 path);
		args[index].barrier = &barrier;
		args[index].ok = 0;
		args[index].count = 0;
		args[index].seek = index < 4;
		args[index].discard = from + (size_t)index * step;
		args[index].reference = reference;
		args[index].reference_count = ref_count;
		if (index < 4) {
			char *copy = strdup(parts[5]);
			char *save = NULL;
			char *token;
			int slot = 0;

			if (copy == NULL)
				return SQFS_OPS_FAILED;
			for (token = strtok_r(copy, ",", &save); token != NULL;
			     token = strtok_r(NULL, ",", &save)) {
				if (slot == index) {
					args[index].target = (long long)strtoll(
						token, NULL, 0);
					break;
				}
				slot++;
			}
			free(copy);
		}
	}
	if (pthread_barrier_init(&barrier, NULL, CONC_THREADS) != 0)
		return SQFS_OPS_FAILED;
	if (conc_start_threads(threads, &created, conc_dir_worker, args,
			       sizeof(*args)) != 0) {
		pthread_barrier_destroy(&barrier);
		return SQFS_OPS_FAILED;
	}
	conc_join_threads(threads, created);
	pthread_barrier_destroy(&barrier);

	ok = 1;
	for (index = 0; index < CONC_THREADS; index++) {
		if (!args[index].ok)
			ok = 0;
		if (index < 4) {
			size_t start = (size_t)args[index].target;

			if (start > ref_count)
				start = ref_count;
			if (args[index].count != ref_count - start ||
			    !conc_seq_equal(args[index].entries,
					    reference + start,
					    args[index].count))
				ok = 0;
		} else if (args[index].count != ref_count ||
			   !conc_seq_equal(args[index].entries, reference,
					   ref_count)) {
			ok = 0;
		}
	}
	sqfs_obs_add(obs, "concurrency.errno", "0");
	sqfs_obs_add(obs, "concurrency.count", "%zu", ref_count);
	sqfs_obs_add(obs, "concurrency.names_sha256", "%s", names_hash);
	sqfs_obs_add(obs, "concurrency.ok", "%d", ok);
	for (index = 0; index < 4; index++) {
		char key[SQFS_OBS_KEY_LEN];

		snprintf(key, sizeof(key), "concurrency.seek%d.count", index);
		sqfs_obs_add(obs, key, "%zu", args[index].count);
	}
	return 0;
}

struct conc_mixed_arg {
	char path[SQFS_MAX_PATH];
	int is_dir;
	off_t offset;
	size_t length;
	pthread_barrier_t *barrier;
	int *failed;
	int ok;
	size_t count;
	struct conc_ent entries[512];
	char hash[SQFS_SHA256_HEX_LEN];
	unsigned long long bytes;
};

static void *conc_mixed_worker(void *data)
{
	struct conc_mixed_arg *arg = data;
	int round;

	for (round = 0; round < CONC_ROUNDS; round++) {
		int fd = -1;

		pthread_barrier_wait(arg->barrier);
		arg->ok = 0;
		if (!*arg->failed) {
			fd = open(arg->path,
				  O_RDONLY | (arg->is_dir ? O_DIRECTORY : 0));
			if (fd >= 0) {
				if (arg->is_dir)
					arg->ok = conc_scan_entries(
							  fd, arg->entries, 512,
							  &arg->count) == 0;
				else
					arg->ok = conc_hash_range(
							  fd, arg->offset,
							  arg->length,
							  arg->hash,
							  &arg->bytes) == 0;
				close(fd);
			}
		}
		if (!arg->ok)
			*arg->failed = 1;
		pthread_barrier_wait(arg->barrier);
	}
	return NULL;
}

static int op_concurrent_mixed(const char *mount, char **parts, int nparts,
			       struct sqfs_obs_set *obs)
{
	struct conc_item items[CONC_MAX_ITEMS];
	struct conc_mixed_arg args[CONC_THREADS];
	pthread_barrier_t barrier;
	pthread_t threads[CONC_THREADS];
	char dir_path[SQFS_MAX_PATH];
	char names_hash[SQFS_SHA256_HEX_LEN];
	struct conc_ent reference[512];
	char reference_hash[4][SQFS_SHA256_HEX_LEN];
	unsigned long long reference_bytes[4];
	size_t ref_count = 0;
	int item_count;
	int failed = 0;
	int created = 0;
	int ok = 1;
	int fd;
	int index;

	if (nparts != 4)
		return SQFS_OPS_BAD_ARITY;
	if (join_path(dir_path, sizeof(dir_path), mount, parts[2]) != 0)
		return SQFS_OPS_FAILED;
	item_count = conc_parse_items(parts[3], items, CONC_MAX_ITEMS);
	if (item_count != 4)
		return SQFS_OPS_FAILED;
	fd = open(dir_path, O_RDONLY | O_DIRECTORY);
	if (fd < 0) {
		obs_errno(obs, "concurrency.errno", errno);
		return 0;
	}
	if (conc_scan_entries(fd, reference, 512, &ref_count) != 0) {
		close(fd);
		return SQFS_OPS_FAILED;
	}
	close(fd);
	conc_names_digest(reference, ref_count, names_hash);

	memset(args, 0, sizeof(args));
	memset(reference_hash, 0, sizeof(reference_hash));
	for (index = 0; index < 4; index++) {
		int item_fd;

		if (join_path(args[4 + index].path,
			      sizeof(args[4 + index].path), mount,
			      items[index].path) != 0)
			return SQFS_OPS_FAILED;
		args[4 + index].offset = items[index].offset;
		args[4 + index].length = items[index].length;
		snprintf(args[4 + index].hash, sizeof(args[4 + index].hash),
			 "-");
		item_fd = open(args[4 + index].path, O_RDONLY);
		if (item_fd < 0)
			return SQFS_OPS_FAILED;
		if (conc_hash_range(item_fd, items[index].offset,
				    items[index].length, reference_hash[index],
				    &reference_bytes[index]) != 0) {
			close(item_fd);
			return SQFS_OPS_FAILED;
		}
		close(item_fd);
	}
	for (index = 0; index < CONC_THREADS; index++) {
		args[index].barrier = &barrier;
		args[index].failed = &failed;
		args[index].ok = 0;
		args[index].is_dir = index < 4;
		if (index < 4)
			snprintf(args[index].path, sizeof(args[index].path),
				 "%s", dir_path);
	}
	if (pthread_barrier_init(&barrier, NULL, CONC_THREADS) != 0)
		return SQFS_OPS_FAILED;
	if (conc_start_threads(threads, &created, conc_mixed_worker, args,
			       sizeof(*args)) != 0) {
		pthread_barrier_destroy(&barrier);
		return SQFS_OPS_FAILED;
	}
	conc_join_threads(threads, created);
	pthread_barrier_destroy(&barrier);
	for (index = 0; index < CONC_THREADS; index++) {
		if (!args[index].ok)
			ok = 0;
		if (index < 4 && (args[index].count != ref_count ||
				  !conc_seq_equal(args[index].entries,
						  reference, ref_count)))
			ok = 0;
		if (index >= 4 &&
		    (args[index].bytes != reference_bytes[index - 4] ||
		     strcmp(args[index].hash, reference_hash[index - 4]) != 0))
			ok = 0;
	}
	if (failed)
		ok = 0;
	sqfs_obs_add(obs, "concurrency.errno", "0");
	sqfs_obs_add(obs, "concurrency.count", "%zu", ref_count);
	sqfs_obs_add(obs, "concurrency.names_sha256", "%s", names_hash);
	sqfs_obs_add(obs, "concurrency.ok", "%d", ok);
	for (index = 4; index < CONC_THREADS; index++) {
		char key[SQFS_OBS_KEY_LEN];

		snprintf(key, sizeof(key), "concurrency.read%d.sha256",
			 index - 4);
		sqfs_obs_add(obs, key, "%s", args[index].hash);
		snprintf(key, sizeof(key), "concurrency.read%d.size",
			 index - 4);
		sqfs_obs_add(obs, key, "%llu", args[index].bytes);
	}
	return 0;
}

struct conc_cold_arg {
	char path[SQFS_MAX_PATH];
	off_t offset;
	size_t stride;
	pthread_barrier_t *barrier;
	int ok;
	char hash[3][SQFS_SHA256_HEX_LEN];
};

static void *conc_cold_worker(void *data)
{
	struct conc_cold_arg *arg = data;
	char buffer[4096];
	unsigned long long bytes;
	int fd = open(arg->path, O_RDONLY);
	int page;

	pthread_barrier_wait(arg->barrier);
	arg->ok = 0;
	if (fd < 0)
		return NULL;
	arg->ok = 1;
	for (page = 0; page < 3; page++) {
		if (conc_read_exact(fd, arg->offset + (off_t)page * arg->stride,
				    4096, buffer, &bytes) != 0 ||
		    bytes != 4096)
			arg->ok = 0;
		else
			sqfs_sha256_hex(buffer, 4096, arg->hash[page]);
	}
	close(fd);
	return NULL;
}

static int op_concurrent_cold(const char *mount, char **parts, int nparts,
			      struct sqfs_obs_set *obs)
{
	struct conc_cold_arg args[CONC_THREADS];
	pthread_barrier_t barrier;
	pthread_t threads[CONC_THREADS];
	char path[SQFS_MAX_PATH];
	char full_hash[SQFS_SHA256_HEX_LEN];
	unsigned long long full_bytes = 0;
	struct stat status;
	int created = 0;
	int ok = 1;
	int fd;
	int index;
	int page;

	if (nparts != 6)
		return SQFS_OPS_BAD_ARITY;
	if (join_path(path, sizeof(path), mount, parts[2]) != 0)
		return SQFS_OPS_FAILED;
	memset(args, 0, sizeof(args));
	for (index = 0; index < CONC_THREADS; index++) {
		snprintf(args[index].path, sizeof(args[index].path), "%s",
			 path);
		args[index].offset = (off_t)strtoll(parts[3], NULL, 0);
		args[index].stride = (size_t)strtoull(parts[5], NULL, 0);
		args[index].barrier = &barrier;
		for (page = 0; page < 3; page++)
			snprintf(args[index].hash[page],
				 sizeof(args[index].hash[page]), "-");
	}
	if (pthread_barrier_init(&barrier, NULL, CONC_THREADS) != 0)
		return SQFS_OPS_FAILED;
	if (conc_start_threads(threads, &created, conc_cold_worker, args,
			       sizeof(*args)) != 0) {
		pthread_barrier_destroy(&barrier);
		return SQFS_OPS_FAILED;
	}
	conc_join_threads(threads, created);
	pthread_barrier_destroy(&barrier);
	for (index = 0; index < CONC_THREADS; index++) {
		if (!args[index].ok)
			ok = 0;
		for (page = 0; page < 3; page++)
			if (index > 0 && strcmp(args[index].hash[page],
						args[0].hash[page]) != 0)
				ok = 0;
	}
	fd = open(path, O_RDONLY);
	if (fd < 0 || fstat(fd, &status) != 0) {
		if (fd >= 0)
			close(fd);
		return SQFS_OPS_FAILED;
	}
	if (conc_hash_range(fd, 0, (size_t)status.st_size, full_hash,
			    &full_bytes) != 0 ||
	    full_bytes != (unsigned long long)status.st_size) {
		close(fd);
		return SQFS_OPS_FAILED;
	}
	close(fd);
	sqfs_obs_add(obs, "concurrency.errno", "0");
	for (page = 0; page < 3; page++) {
		char key[SQFS_OBS_KEY_LEN];

		snprintf(key, sizeof(key), "concurrency.range%d.sha256", page);
		sqfs_obs_add(obs, key, "%s", args[0].hash[page]);
	}
	sqfs_obs_add(obs, "concurrency.full_size", "%llu", full_bytes);
	sqfs_obs_add(obs, "concurrency.full_sha256", "%s", full_hash);
	sqfs_obs_add(obs, "concurrency.ok", "%d", ok);
	return 0;
}

struct conc_bad_arg {
	char path[SQFS_MAX_PATH];
	off_t offset;
	size_t length;
	pthread_barrier_t *barrier;
	int error;
};

static void *conc_bad_worker(void *data)
{
	struct conc_bad_arg *arg = data;
	char *buffer = malloc(arg->length ? arg->length : 1);
	int fd;

	fd = open(arg->path, O_RDONLY);
	pthread_barrier_wait(arg->barrier);
	arg->error = 0;
	if (buffer == NULL || fd < 0) {
		arg->error = buffer == NULL ? ENOMEM : errno;
	} else if (pread(fd, buffer, arg->length, arg->offset) >= 0) {
		arg->error = 0;
	} else {
		arg->error = errno;
	}
	if (fd >= 0)
		close(fd);
	free(buffer);
	return NULL;
}

static int op_bad(const char *mount, char **parts, int nparts,
		  struct sqfs_obs_set *obs)
{
	struct conc_bad_arg args[CONC_THREADS];
	pthread_barrier_t barrier;
	pthread_t threads[CONC_THREADS];
	char path[SQFS_MAX_PATH];
	char good_hash[SQFS_SHA256_HEX_LEN];
	unsigned long long good_bytes = 0;
	off_t offset;
	off_t good_offset;
	size_t stride;
	size_t length;
	size_t good_length;
	char probe;
	int created = 0;
	int eio = 0;
	int retry_error = 0;
	int index;
	int fd;

	if (nparts != 7)
		return SQFS_OPS_BAD_ARITY;
	if (join_path(path, sizeof(path), mount, parts[1]) != 0)
		return SQFS_OPS_FAILED;
	offset = (off_t)strtoll(parts[2], NULL, 0);
	stride = (size_t)strtoull(parts[3], NULL, 0);
	length = (size_t)strtoull(parts[4], NULL, 0);
	good_offset = (off_t)strtoll(parts[5], NULL, 0);
	good_length = (size_t)strtoull(parts[6], NULL, 0);
	memset(args, 0, sizeof(args));
	for (index = 0; index < CONC_THREADS; index++) {
		snprintf(args[index].path, sizeof(args[index].path), "%s",
			 path);
		args[index].offset = offset + (off_t)index * (off_t)stride;
		args[index].length = length;
		args[index].barrier = &barrier;
	}
	if (pthread_barrier_init(&barrier, NULL, CONC_THREADS) != 0)
		return SQFS_OPS_FAILED;
	if (conc_start_threads(threads, &created, conc_bad_worker, args,
			       sizeof(*args)) != 0) {
		pthread_barrier_destroy(&barrier);
		return SQFS_OPS_FAILED;
	}
	conc_join_threads(threads, created);
	pthread_barrier_destroy(&barrier);
	for (index = 0; index < CONC_THREADS; index++)
		if (args[index].error == EIO)
			eio++;
	fd = open(path, O_RDONLY);
	if (fd < 0)
		return SQFS_OPS_FAILED;
	if (pread(fd, &probe, 1, offset) < 0)
		retry_error = errno;
	if (conc_hash_range(fd, good_offset, good_length, good_hash,
			    &good_bytes) != 0) {
		close(fd);
		return SQFS_OPS_FAILED;
	}
	close(fd);
	if (eio == CONC_THREADS)
		sqfs_obs_add(obs, "bad.errno", "EIO");
	else
		sqfs_obs_add(obs, "bad.errno", "0");
	sqfs_obs_add(obs, "bad.eio_threads", "%d", eio);
	obs_errno(obs, "bad.retry_errno", retry_error);
	sqfs_obs_add(obs, "bad.good.size", "%llu", good_bytes);
	sqfs_obs_add(obs, "bad.good.sha256", "%s", good_hash);
	return 0;
}

static int op_mmap_tail(const char *mount, const char *relative,
			const char *offset_text, const char *count_text,
			struct sqfs_obs_set *obs)
{
	char hash[SQFS_SHA256_HEX_LEN];
	char path[SQFS_MAX_PATH];
	struct stat status;
	char *map;
	off_t offset;
	size_t map_len;
	size_t tail_off;
	size_t tail_len;
	size_t index;
	int all_zero = 1;
	int fd;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	offset = (off_t)strtoll(offset_text, NULL, 0);
	map_len = (size_t)strtoull(count_text, NULL, 0);
	if (map_len == 0 || map_len > SQFS_PREAD_MAX)
		return SQFS_OPS_FAILED;
	fd = open(path, O_RDONLY);
	if (fd < 0) {
		obs_errno(obs, "mmap.errno", errno);
		return 0;
	}
	if (fstat(fd, &status) != 0) {
		obs_errno(obs, "mmap.errno", errno);
		close(fd);
		return 0;
	}
	if (offset % SQFS_PAGE_SIZE != 0 || status.st_size <= offset ||
	    status.st_size >= offset + (off_t)map_len) {
		close(fd);
		return SQFS_OPS_FAILED;
	}
	map = mmap(NULL, map_len, PROT_READ, MAP_PRIVATE, fd, offset);
	if (map == MAP_FAILED) {
		obs_errno(obs, "mmap.errno", errno);
		close(fd);
		return 0;
	}
	tail_off = (size_t)(status.st_size - offset);
	tail_len = map_len - tail_off;
	for (index = 0; index < tail_len; index++) {
		if (map[tail_off + index] != 0) {
			all_zero = 0;
			break;
		}
	}
	sqfs_sha256_hex(map + tail_off, tail_len, hash);
	sqfs_obs_add(obs, "mmap.errno", "0");
	sqfs_obs_add(obs, "mmap.file_size", "%lld", (long long)status.st_size);
	sqfs_obs_add(obs, "mmap.len", "%zu", tail_len);
	sqfs_obs_add(obs, "mmap.sha256", "%s", hash);
	sqfs_obs_add(obs, "mmap.tail_zero", "%d", all_zero);
	munmap(map, map_len);
	close(fd);
	return 0;
}

/* ------------------------------------------------------- extended inode ops */

static int op_readlink(const char *mount, const char *relative,
		       const char *buflen_text, struct sqfs_obs_set *obs)
{
	char hash[SQFS_SHA256_HEX_LEN];
	char target[SQFS_OBS_VALUE_LEN];
	char path[SQFS_MAX_PATH];
	char *buffer;
	size_t buflen;
	ssize_t got;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	buflen = (size_t)strtoull(buflen_text, NULL, 0);
	if (buflen == 0 || buflen > SQFS_PREAD_MAX)
		return SQFS_OPS_FAILED;
	buffer = malloc(buflen);
	if (buffer == NULL)
		return SQFS_OPS_FAILED;
	errno = 0;
	got = readlink(path, buffer, buflen);
	if (got < 0) {
		obs_errno(obs, "readlink.errno", errno);
		free(buffer);
		return 0;
	}
	sqfs_obs_add(obs, "readlink.errno", "0");
	sqfs_obs_add(obs, "readlink.len", "%zd", got);
	sqfs_sha256_hex(buffer, (size_t)got, hash);
	sqfs_obs_add(obs, "readlink.sha256", "%s", hash);
	if ((size_t)got < sizeof(target)) {
		memcpy(target, buffer, (size_t)got);
		target[got] = '\0';
		sqfs_obs_add(obs, "readlink.target", "%s", target);
	}
	free(buffer);
	return 0;
}

static int op_readlink_errno(const char *mount, char **parts, int nparts,
			     struct sqfs_obs_set *obs)
{
	char buffer[4096];
	char key[SQFS_OBS_KEY_LEN];
	char path[SQFS_MAX_PATH];
	int index;

	for (index = 1; index < nparts; index++) {
		ssize_t got;

		if (join_path(path, sizeof(path), mount, parts[index]) != 0)
			return SQFS_OPS_FAILED;
		errno = 0;
		got = readlink(path, buffer, sizeof(buffer));
		snprintf(key, sizeof(key), "readlink.%d.errno", index - 1);
		if (got < 0)
			obs_errno(obs, key, errno);
		else
			sqfs_obs_add(obs, key, "0");
	}
	return 0;
}

static int op_lookup_nofollow(const char *mount, const char *relative,
			      struct sqfs_obs_set *obs)
{
	char path[SQFS_MAX_PATH];
	struct stat status;

	if (join_path(path, sizeof(path), mount, relative) != 0)
		return SQFS_OPS_FAILED;
	errno = 0;
	if (lstat(path, &status) != 0) {
		obs_errno(obs, "lookup.errno", errno);
		return 0;
	}
	sqfs_obs_add(obs, "lookup.errno", "0");
	sqfs_obs_add(obs, "lookup.is_link", "%d", S_ISLNK(status.st_mode));
	sqfs_obs_add(obs, "lookup.mode", "%u", (unsigned int)status.st_mode);
	return 0;
}

/* --------------------------------------------------------------- dispatch */

typedef int (*sqfs_op_handler)(const char *mount, char **parts, int nparts,
			       struct sqfs_obs_set *obs);

#define SQFS_ENTRY1(fn)                                                    \
	static int fn##_entry(const char *mount, char **parts, int nparts, \
			      struct sqfs_obs_set *obs)                    \
	{                                                                  \
		(void)parts;                                               \
		(void)nparts;                                              \
		return fn(mount, obs);                                     \
	}

#define SQFS_ENTRY2(fn)                                                    \
	static int fn##_entry(const char *mount, char **parts, int nparts, \
			      struct sqfs_obs_set *obs)                    \
	{                                                                  \
		(void)nparts;                                              \
		return fn(mount, parts[1], obs);                           \
	}

SQFS_ENTRY1(op_mount_smoke)
SQFS_ENTRY1(op_erofs)
SQFS_ENTRY1(op_name_too_long)
SQFS_ENTRY2(op_stat)
SQFS_ENTRY2(op_statfs)
SQFS_ENTRY2(op_readdir)
SQFS_ENTRY2(op_readdir_dot)
SQFS_ENTRY2(op_readdir_ino)
SQFS_ENTRY2(op_readdir_small)
SQFS_ENTRY2(op_lookup)
SQFS_ENTRY2(op_read)
SQFS_ENTRY2(op_names)
SQFS_ENTRY2(op_special_read)
SQFS_ENTRY2(op_read_empty)
SQFS_ENTRY2(op_stat_nofollow)
SQFS_ENTRY2(op_lookup_nofollow)

static int op_lookup_errno_entry(const char *mount, char **parts, int nparts,
				 struct sqfs_obs_set *obs)
{
	(void)nparts;
	return op_lookup_errno(mount, parts[1], obs);
}

static int op_pread_entry(const char *mount, char **parts, int nparts,
			  struct sqfs_obs_set *obs)
{
	(void)nparts;
	return op_pread(mount, parts[1], parts[2], parts[3], obs);
}

static int op_xattr_list_entry(const char *mount, char **parts, int nparts,
			       struct sqfs_obs_set *obs)
{
	(void)nparts;
	return op_xattr_list(mount, parts[1], parts[2], parts[3], obs);
}

static int op_xattr_remove_entry(const char *mount, char **parts, int nparts,
				 struct sqfs_obs_set *obs)
{
	(void)nparts;
	return op_xattr_remove(mount, parts[1], parts[2], parts[3], obs);
}

static int op_readdir_errno_entry(const char *mount, char **parts, int nparts,
				  struct sqfs_obs_set *obs)
{
	(void)nparts;
	return op_readdir_errno(mount, parts[1], parts[2], obs);
}

static int op_frag_tail_entry(const char *mount, char **parts, int nparts,
			      struct sqfs_obs_set *obs)
{
	(void)nparts;
	return op_frag_tail(mount, parts[1], parts[2], parts[3], obs);
}

static int op_mmap_tail_entry(const char *mount, char **parts, int nparts,
			      struct sqfs_obs_set *obs)
{
	(void)nparts;
	return op_mmap_tail(mount, parts[1], parts[2], parts[3], obs);
}

static int op_xattr_get_entry(const char *mount, char **parts, int nparts,
			      struct sqfs_obs_set *obs)
{
	(void)nparts;
	return op_xattr_get(mount, parts[1], parts[2], parts[3], parts[4], obs);
}

static int op_xattr_set_entry(const char *mount, char **parts, int nparts,
			      struct sqfs_obs_set *obs)
{
	(void)nparts;
	return op_xattr_set(mount, parts[1], parts[2], parts[3], parts[4], obs);
}

static int op_stat_errno_entry(const char *mount, char **parts, int nparts,
			       struct sqfs_obs_set *obs)
{
	(void)nparts;
	return op_stat_errno(mount, parts[1], obs);
}

static int op_pread_errno_at_entry(const char *mount, char **parts, int nparts,
				   struct sqfs_obs_set *obs)
{
	(void)nparts;
	return op_pread_errno(mount, parts[1], parts[2], "1", obs);
}

static int op_seekdir_entry(const char *mount, char **parts, int nparts,
			    struct sqfs_obs_set *obs)
{
	if (nparts == 3)
		return op_seekdir(mount, parts[1], parts[2], NULL, obs);
	return op_seekdir(mount, parts[1], parts[2], parts[3], obs);
}

static int op_read_errno_entry(const char *mount, char **parts, int nparts,
			       struct sqfs_obs_set *obs)
{
	if (nparts == 2)
		return op_read_errno(mount, parts[1], "0", obs);
	return op_read_errno(mount, parts[1], parts[2], obs);
}

static int op_readlink_entry(const char *mount, char **parts, int nparts,
			     struct sqfs_obs_set *obs)
{
	(void)nparts;
	return op_readlink(mount, parts[1], parts[2], obs);
}

static int op_readlink_errno_entry(const char *mount, char **parts, int nparts,
				   struct sqfs_obs_set *obs)
{
	return op_readlink_errno(mount, parts, nparts, obs);
}

static int op_frag_smoke_entry(const char *mount, char **parts, int nparts,
			       struct sqfs_obs_set *obs)
{
	return op_frag_smoke(mount, parts, nparts, obs);
}

static int op_frag_read_entry(const char *mount, char **parts, int nparts,
			      struct sqfs_obs_set *obs)
{
	return op_frag_read(mount, parts, nparts, obs);
}

static int op_pread_errno_entry(const char *mount, char **parts, int nparts,
				struct sqfs_obs_set *obs)
{
	if (nparts == 3)
		return op_pread_errno(mount, parts[1], "0", "1", obs);
	if (nparts == 5)
		return op_pread_errno(mount, parts[1], parts[2], parts[3], obs);
	return SQFS_OPS_BAD_ARITY;
}

static int op_concurrency_entry(const char *mount, char **parts, int nparts,
				struct sqfs_obs_set *obs)
{
	if (strcmp(parts[1], "same") == 0)
		return op_concurrent_same(mount, parts, nparts, obs);
	if (strcmp(parts[1], "diff") == 0)
		return op_concurrent_diff(mount, parts, nparts, obs);
	if (strcmp(parts[1], "readdir") == 0)
		return op_concurrent_readdir(mount, parts, nparts, obs);
	if (strcmp(parts[1], "mixed") == 0)
		return op_concurrent_mixed(mount, parts, nparts, obs);
	if (strcmp(parts[1], "cold") == 0)
		return op_concurrent_cold(mount, parts, nparts, obs);
	return SQFS_OPS_BAD_ARITY;
}

static int op_bad_entry(const char *mount, char **parts, int nparts,
			struct sqfs_obs_set *obs)
{
	return op_bad(mount, parts, nparts, obs);
}

struct sqfs_op_row {
	const char *name;
	int min_parts;
	int max_parts;
	sqfs_op_handler handler;
};

static const struct sqfs_op_row SQFS_OPS[] = {
	{ "mount_smoke", 1, 1, op_mount_smoke_entry },
	{ "erofs", 1, 1, op_erofs_entry },
	{ "stat", 2, 2, op_stat_entry },
	{ "statfs", 2, 2, op_statfs_entry },
	{ "readdir", 2, 2, op_readdir_entry },
	{ "readdir_dot", 2, 2, op_readdir_dot_entry },
	{ "readdir_ino", 2, 2, op_readdir_ino_entry },
	{ "readdir_small", 2, 2, op_readdir_small_entry },
	{ "lookup", 2, 2, op_lookup_entry },
	{ "lookup_errno", 3, 3, op_lookup_errno_entry },
	{ "name_too_long", 1, 1, op_name_too_long_entry },
	{ "pread", 4, 4, op_pread_entry },
	{ "read", 2, 2, op_read_entry },
	{ "read_errno", 2, 3, op_read_errno_entry },
	{ "seekdir", 3, 4, op_seekdir_entry },
	{ "list", 4, 4, op_xattr_list_entry },
	{ "get", 5, 5, op_xattr_get_entry },
	{ "set", 5, 5, op_xattr_set_entry },
	{ "remove", 4, 4, op_xattr_remove_entry },
	{ "names", 2, 2, op_names_entry },
	{ "special_read", 2, 2, op_special_read_entry },
	{ "pread_errno_at", 4, 4, op_pread_errno_at_entry },
	{ "readdir_errno", 4, 4, op_readdir_errno_entry },
	{ "concurrency", 2, 7, op_concurrency_entry },
	{ "bad", 7, 7, op_bad_entry },
	{ "read_empty", 2, 2, op_read_empty_entry },
	{ "frag_smoke", 2, 5, op_frag_smoke_entry },
	{ "frag_read", 2, 5, op_frag_read_entry },
	{ "frag_tail", 4, 4, op_frag_tail_entry },
	{ "stat_errno", 3, 3, op_stat_errno_entry },
	{ "pread_errno", 3, 5, op_pread_errno_entry },
	{ "mmap_tail", 4, 4, op_mmap_tail_entry },
	{ "stat_nofollow", 2, 2, op_stat_nofollow_entry },
	{ "readlink", 3, 4, op_readlink_entry },
	{ "readlink_errno", 2, 9, op_readlink_errno_entry },
	{ "lookup_nofollow", 2, 2, op_lookup_nofollow_entry },
};

int sqfs_ops_run(const char *mount, const char *op, struct sqfs_obs_set *obs)
{
	char buffer[SQFS_OP_LEN];
	char *parts[SQFS_MAX_OP_PARTS];
	size_t index;
	int nparts;
	int written;

	written = snprintf(buffer, sizeof(buffer), "%s", op);
	if (written < 0 || (size_t)written >= sizeof(buffer))
		return SQFS_OPS_FAILED;
	nparts = split_op(buffer, parts, SQFS_MAX_OP_PARTS);
	if (nparts <= 0)
		return SQFS_OPS_UNKNOWN;

	for (index = 0; index < sizeof(SQFS_OPS) / sizeof(SQFS_OPS[0]);
	     index++) {
		const struct sqfs_op_row *row = &SQFS_OPS[index];

		if (strcmp(parts[0], row->name) != 0)
			continue;
		if (nparts < row->min_parts || nparts > row->max_parts)
			return SQFS_OPS_BAD_ARITY;
		return row->handler(mount, parts, nparts, obs);
	}
	return SQFS_OPS_UNKNOWN;
}
