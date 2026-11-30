// SPDX-License-Identifier: MPL-2.0

#ifndef SQFS_TEST_H
#define SQFS_TEST_H

/*
 * Shared machinery for the squashfs regression binaries.
 *
 * The images are attached as read-only virtio disks. A setup function reads
 * images.sha256, scans /dev/vd* and matches every manifest entry by size and
 * SHA-256, so a test never trusts a device name. When any image is missing the
 * whole binary skips: each test starts with SKIP_TEST_IF(!image_present).
 *
 * Everything here is static inline, because both binaries include this header
 * and -Wall -Werror rejects unused file-scope helpers.
 */

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <unistd.h>

#include "../../common/test.h"
#include "sqfs_sha256.h"

#define SQFS_MOUNT_POINT "/test/squashfs"
#define SQFS_MANIFEST "images.sha256"
#define SQFS_MAX_IMAGE_SIZE (512 * 1024)
#define SQFS_IMAGE_COUNT 7
#define SQFS_PATH_LEN 512
#define SQFS_NAME_LEN 128
#define SQFS_DEVICE_LEN 32

struct sqfs_image {
	char name[SQFS_NAME_LEN];
	long long size;
	char sha256[SQFS_SHA256_HEX_LEN];
	char device[SQFS_DEVICE_LEN];
	int loaded;
};

struct sqfs_dirent {
	char name[256];
	unsigned char type;
	unsigned long long ino;
};

static struct sqfs_image sqfs_images[SQFS_IMAGE_COUNT] = {
	{ .name = "base_noI_noD.sqfs" },
	{ .name = "one_frag.sqfs" },
	{ .name = "three_b4k_nofrag.sqfs" },
	{ .name = "three_b1m_nofrag_hole5g.sqfs" },
	{ .name = "four_mixed.sqfs" },
	{ .name = "bad_magic.sqfs" },
	{ .name = "seven_meta_len_zero.sqfs" },
};

static int image_present;

static inline int sqfs_manifest_load(void)
{
	FILE *file = fopen(SQFS_MANIFEST, "r");
	char line[256];
	int loaded = 0;

	if (file == NULL)
		return 0;
	while (fgets(line, sizeof(line), file) != NULL) {
		char hash[SQFS_SHA256_HEX_LEN];
		char name[SQFS_NAME_LEN];
		long long size;
		size_t index;

		if (sscanf(line, "%64s %lld %127s", hash, &size, name) != 3)
			continue;
		for (index = 0; index < SQFS_IMAGE_COUNT; index++) {
			struct sqfs_image *image = &sqfs_images[index];

			if (image->loaded || strcmp(name, image->name) != 0)
				continue;
			snprintf(image->sha256, sizeof(image->sha256), "%.*s",
				 (int)sizeof(image->sha256) - 1, hash);
			image->size = size;
			image->loaded = 1;
			loaded++;
			break;
		}
	}
	fclose(file);
	return loaded == SQFS_IMAGE_COUNT;
}

static inline int sqfs_read_device(const char *path, unsigned char *buffer,
				   size_t limit, size_t *total)
{
	size_t used = 0;
	int fd = open(path, O_RDONLY);

	if (fd < 0)
		return -1;
	while (used < limit) {
		ssize_t got = read(fd, buffer + used, limit - used);

		if (got < 0) {
			if (errno == EINTR)
				continue;
			close(fd);
			return -1;
		}
		if (got == 0)
			break;
		used += (size_t)got;
	}
	close(fd);
	*total = used;
	return 0;
}

static inline int sqfs_scan_devices(void)
{
	long long max_size = 0;
	size_t limit;
	unsigned char *buffer;
	int found = 0;
	int letter;
	size_t index;

	for (index = 0; index < SQFS_IMAGE_COUNT; index++) {
		if (sqfs_images[index].size > max_size)
			max_size = sqfs_images[index].size;
	}
	if (max_size <= 0 || max_size > SQFS_MAX_IMAGE_SIZE)
		return 0;
	limit = (size_t)max_size + 1;
	buffer = malloc(limit);
	if (buffer == NULL)
		return 0;

	for (letter = 'a'; letter <= 'z'; letter++) {
		char path[SQFS_DEVICE_LEN];
		char hash[SQFS_SHA256_HEX_LEN];
		size_t total = 0;

		snprintf(path, sizeof(path), "/dev/vd%c", letter);
		if (sqfs_read_device(path, buffer, limit, &total) != 0)
			continue;
		if (total == 0 || total > (size_t)max_size)
			continue;
		sqfs_sha256_hex(buffer, total, hash);
		for (index = 0; index < SQFS_IMAGE_COUNT; index++) {
			struct sqfs_image *image = &sqfs_images[index];

			if (image->size != (long long)total ||
			    image->device[0] != '\0' ||
			    strcmp(image->sha256, hash) != 0)
				continue;
			snprintf(image->device, sizeof(image->device), "%.*s",
				 (int)sizeof(image->device) - 1, path);
			found++;
			break;
		}
	}
	free(buffer);
	return found == SQFS_IMAGE_COUNT;
}

static inline const char *sqfs_device(const char *name)
{
	size_t index;

	for (index = 0; index < SQFS_IMAGE_COUNT; index++) {
		if (strcmp(sqfs_images[index].name, name) == 0)
			return sqfs_images[index].device;
	}
	return NULL;
}

FN_SETUP(sqfs_attach_images)
{
	image_present = sqfs_manifest_load() && sqfs_scan_devices();
}
END_SETUP()

static inline int sqfs_path(char *out, size_t capacity, const char *relative)
{
	int written = snprintf(out, capacity, SQFS_MOUNT_POINT "%s", relative);

	if (written < 0 || (size_t)written >= capacity) {
		errno = ENAMETOOLONG;
		return -1;
	}
	return 0;
}

static inline int sqfs_mount(const char *name)
{
	const char *device = sqfs_device(name);

	if (device == NULL || device[0] == '\0') {
		errno = ENODEV;
		return -1;
	}
	if (mkdir(SQFS_MOUNT_POINT, 0755) != 0 && errno != EEXIST)
		return -1;
	errno = 0;
	return mount(device, SQFS_MOUNT_POINT, "squashfs", MS_RDONLY, "");
}

static inline void sqfs_umount(void)
{
	(void)umount2(SQFS_MOUNT_POINT, MNT_DETACH);
}

static inline int sqfs_lstat(const char *relative, struct stat *status)
{
	char path[SQFS_PATH_LEN];

	if (sqfs_path(path, sizeof(path), relative) != 0)
		return -1;
	return lstat(path, status);
}

/*
 * Compares the five common fields of a mounted inode. uid/gid are checked
 * separately by the caller when the id table is the point of the test.
 */
static inline int sqfs_stat_is(const char *relative, unsigned int mode,
			       long long size, unsigned long long nlink,
			       long long blocks, unsigned long long rdev)
{
	struct stat status;

	if (sqfs_lstat(relative, &status) != 0)
		return -1;
	errno = 0;
	if ((unsigned int)status.st_mode != mode || status.st_size != size ||
	    (unsigned long long)status.st_nlink != nlink ||
	    status.st_blocks != blocks ||
	    (unsigned long long)status.st_rdev != rdev)
		return 1;
	return 0;
}

static inline int sqfs_owner_is(const char *relative, unsigned int uid,
				unsigned int gid)
{
	struct stat status;

	if (sqfs_lstat(relative, &status) != 0)
		return -1;
	errno = 0;
	if ((unsigned int)status.st_uid != uid ||
	    (unsigned int)status.st_gid != gid)
		return 1;
	return 0;
}

/*
 * Reads [offset, offset + length) and compares its SHA-256 with want. A short
 * read or a digest mismatch is a plain failure with errno cleared; only a
 * syscall error leaves errno set, so TEST_RES reports the two differently.
 */
static inline int sqfs_check_digest(const char *relative, long long offset,
				    size_t length, const char *want)
{
	char path[SQFS_PATH_LEN];
	char hex[SQFS_SHA256_HEX_LEN];
	unsigned char *buffer;
	size_t total = 0;
	long long position = offset;
	int fd;

	if (sqfs_path(path, sizeof(path), relative) != 0)
		return -1;
	fd = open(path, O_RDONLY);
	if (fd < 0)
		return -1;
	buffer = malloc(length == 0 ? 1 : length);
	if (buffer == NULL) {
		close(fd);
		errno = ENOMEM;
		return -1;
	}
	while (total < length) {
		ssize_t got =
			pread(fd, buffer + total, length - total, position);

		if (got < 0) {
			if (errno == EINTR)
				continue;
			free(buffer);
			close(fd);
			return -1;
		}
		if (got == 0)
			break;
		total += (size_t)got;
		position += got;
	}
	close(fd);
	if (total != length) {
		free(buffer);
		errno = 0;
		return 1;
	}
	sqfs_sha256_hex(buffer, total, hex);
	free(buffer);
	errno = 0;
	return strcmp(hex, want) == 0 ? 0 : 1;
}

static inline int sqfs_readdir(const char *relative, struct sqfs_dirent *out,
			       size_t capacity, size_t *count)
{
	char path[SQFS_PATH_LEN];
	struct dirent *entry;
	size_t used = 0;
	DIR *dir;

	if (sqfs_path(path, sizeof(path), relative) != 0)
		return -1;
	dir = opendir(path);
	if (dir == NULL)
		return -1;
	errno = 0;
	while ((entry = readdir(dir)) != NULL) {
		if (used >= capacity) {
			closedir(dir);
			errno = ENOSPC;
			return -1;
		}
		snprintf(out[used].name, sizeof(out[used].name), "%.*s",
			 (int)sizeof(out[used].name) - 1, entry->d_name);
		out[used].type = entry->d_type;
		out[used].ino = entry->d_ino;
		used++;
		errno = 0;
	}
	if (errno != 0) {
		closedir(dir);
		return -1;
	}
	if (closedir(dir) != 0)
		return -1;
	*count = used;
	errno = 0;
	return 0;
}

static inline int sqfs_read_full(int fd, void *buffer, size_t length)
{
	size_t used = 0;

	while (used < length) {
		ssize_t got =
			read(fd, (unsigned char *)buffer + used, length - used);

		if (got < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (got == 0)
			return -1;
		used += (size_t)got;
	}
	return 0;
}

static inline int sqfs_write_full(int fd, const void *buffer, size_t length)
{
	size_t used = 0;

	while (used < length) {
		ssize_t got = write(fd, (const unsigned char *)buffer + used,
				    length - used);

		if (got < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		used += (size_t)got;
	}
	return 0;
}

struct sqfs_xattr_reply {
	long long result;
	int error;
	size_t length;
};

/*
 * Runs llistxattr as uid/gid 65534 in a child, since only an unprivileged
 * caller hides the trusted.* namespace. size 0 is the size query. Returns the
 * syscall result and leaves errno from the child on failure.
 */
static inline ssize_t sqfs_listxattr_as_nobody(const char *relative, char *out,
					       size_t size)
{
	char path[SQFS_PATH_LEN];
	struct sqfs_xattr_reply reply;
	int pipefd[2];
	pid_t pid;
	int status;

	if (sqfs_path(path, sizeof(path), relative) != 0)
		return -1;
	if (pipe(pipefd) != 0)
		return -1;
	pid = fork();
	if (pid < 0) {
		close(pipefd[0]);
		close(pipefd[1]);
		return -1;
	}
	if (pid == 0) {
		ssize_t got;

		close(pipefd[0]);
		if (setgid(65534) != 0 || setuid(65534) != 0)
			_exit(2);
		got = llistxattr(path, size == 0 ? NULL : out, size);
		reply.error = got < 0 ? errno : 0;
		reply.result = got;
		reply.length = (size != 0 && got > 0) ? (size_t)got : 0;
		if (sqfs_write_full(pipefd[1], &reply, sizeof(reply)) != 0 ||
		    (reply.length != 0 &&
		     sqfs_write_full(pipefd[1], out, reply.length) != 0))
			_exit(2);
		_exit(0);
	}
	close(pipefd[1]);
	if (sqfs_read_full(pipefd[0], &reply, sizeof(reply)) != 0) {
		close(pipefd[0]);
		waitpid(pid, &status, 0);
		return -1;
	}
	if (reply.length > size ||
	    (reply.length != 0 &&
	     sqfs_read_full(pipefd[0], out, reply.length) != 0)) {
		close(pipefd[0]);
		waitpid(pid, &status, 0);
		errno = EIO;
		return -1;
	}
	close(pipefd[0]);
	if (waitpid(pid, &status, 0) < 0)
		return -1;
	if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
		errno = EIO;
		return -1;
	}
	if (reply.error != 0) {
		errno = reply.error;
		return -1;
	}
	errno = 0;
	return (ssize_t)reply.result;
}

#endif
