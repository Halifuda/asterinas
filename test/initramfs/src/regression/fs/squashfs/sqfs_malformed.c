// SPDX-License-Identifier: MPL-2.0

/*
 * Squashfs failure behaviour: a bad magic number is rejected at mount, the
 * fixed metadata length of zero is rejected with EIO, the LZ4 option images
 * are rejected with EINVAL, and concurrent readers see the same bytes as a
 * single reader.
 */

#define _GNU_SOURCE

#include <pthread.h>

#include "sqfs_test.h"

#define THREAD_COUNT 8
#define DIR_ROUNDS 64

static const size_t chunk_sizes[THREAD_COUNT] = {
	4096, 8192, 65536, 131071, 131072, 131073, 1048576, 2097152,
};

static const char *const dir_names[] = { ".",
					 "..",
					 "t_empty.bin",
					 "t_exact128k.bin",
					 "t_multi.bin",
					 "t_shared_a.txt",
					 "t_shared_b.txt",
					 "t_shared_c.txt" };

struct sqfs_reader {
	const char *path;
	size_t chunk;
	pthread_barrier_t *barrier;
	char sha[SQFS_SHA256_HEX_LEN];
	int error;
};

struct sqfs_dir_walker {
	int error;
	int consistent;
};

static void *sqfs_reader_thread(void *argument)
{
	struct sqfs_reader *job = argument;
	unsigned char *buffer;
	struct sha256_ctx ctx;
	int fd;

	/*
	 * Every thread holding a barrier slot must reach the barrier even if
	 * the allocation or open below fails; otherwise the remaining threads
	 * wait forever and pthread_join never returns.
	 */
	if (job->barrier != NULL)
		pthread_barrier_wait(job->barrier);
	buffer = malloc(job->chunk);
	if (buffer == NULL) {
		job->error = ENOMEM;
		return NULL;
	}
	fd = open(job->path, O_RDONLY);
	if (fd < 0) {
		job->error = errno;
		free(buffer);
		return NULL;
	}
	sha256_init(&ctx);
	for (;;) {
		ssize_t got = read(fd, buffer, job->chunk);

		if (got < 0) {
			if (errno == EINTR)
				continue;
			job->error = errno;
			break;
		}
		if (got == 0)
			break;
		sha256_update(&ctx, buffer, (size_t)got);
	}
	close(fd);
	free(buffer);
	if (job->error == 0) {
		unsigned char digest[32];
		int index;

		sha256_final(&ctx, digest);
		for (index = 0; index < 32; index++)
			snprintf(job->sha + index * 2, 3, "%02x",
				 digest[index]);
	}
	return NULL;
}

static void *sqfs_dir_thread(void *argument)
{
	struct sqfs_dir_walker *job = argument;
	int round;

	for (round = 0; round < DIR_ROUNDS; round++) {
		struct sqfs_dirent entries[16];
		size_t count;
		size_t index;

		if (sqfs_readdir("/", entries, 16, &count) != 0) {
			job->error = errno;
			return NULL;
		}
		if (count != 8) {
			job->consistent = 0;
			return NULL;
		}
		for (index = 0; index < count; index++) {
			if (strcmp(entries[index].name, dir_names[index]) !=
			    0) {
				job->consistent = 0;
				return NULL;
			}
		}
	}
	return NULL;
}

FN_TEST(bad_magic_mount)
{
	SKIP_TEST_IF(!image_present);
	TEST_ERRNO(sqfs_mount("bad_magic.sqfs"), EINVAL);
	sqfs_umount();
}
END_TEST()

FN_TEST(metadata_length_zero)
{
	/*
	 * The inode table's first metadata block header is zeroed. The root
	 * inode lives in that block, so mount itself must fail with EIO; this
	 * matches the checked-in expectation for seven_meta_len_zero.sqfs.
	 */
	SKIP_TEST_IF(!image_present);
	TEST_ERRNO(sqfs_mount("seven_meta_len_zero.sqfs"), EIO);
	sqfs_umount();
}
END_TEST()

/*
 * The three LZ4 option probes: a missing compression-options flag (L-09), an
 * options block truncated below its 8-byte payload (L-10) and an options
 * version other than 1 (L-11). Every mount must fail with EINVAL and leave no
 * half-mounted state behind.
 */
FN_TEST(lz4_mount_errors)
{
	SKIP_TEST_IF(!image_present);

	TEST_ERRNO(sqfs_mount("lz4_options_absent.sqfs"), EINVAL);
	sqfs_umount();

	TEST_ERRNO(sqfs_mount("lz4_options_truncated.sqfs"), EINVAL);
	sqfs_umount();

	TEST_ERRNO(sqfs_mount("lz4_bad_options_version.sqfs"), EINVAL);
	sqfs_umount();
}
END_TEST()

FN_TEST(concurrent_reads)
{
	struct sqfs_reader readers[THREAD_COUNT];
	struct sqfs_reader mixed;
	struct sqfs_dir_walker walker;
	pthread_t threads[THREAD_COUNT];
	pthread_t dir_thread;
	pthread_t mixed_thread;
	pthread_barrier_t barrier;
	size_t index;

	SKIP_TEST_IF(!image_present);
	TEST_SUCC(sqfs_mount("one_frag.sqfs"));

	TEST_SUCC(pthread_barrier_init(&barrier, NULL, THREAD_COUNT));
	for (index = 0; index < THREAD_COUNT; index++) {
		memset(&readers[index], 0, sizeof(readers[index]));
		readers[index].path = SQFS_MOUNT_POINT "/t_multi.bin";
		readers[index].chunk = chunk_sizes[index];
		readers[index].barrier = &barrier;
		TEST_SUCC(pthread_create(&threads[index], NULL,
					 sqfs_reader_thread, &readers[index]));
	}
	for (index = 0; index < THREAD_COUNT; index++)
		TEST_SUCC(pthread_join(threads[index], NULL));
	TEST_SUCC(pthread_barrier_destroy(&barrier));
	for (index = 0; index < THREAD_COUNT; index++) {
		TEST_RES(readers[index].error, _ret == 0);
		TEST_RES(strcmp(readers[index].sha, SQFS_T_MULTI_SHA256),
			 _ret == 0);
	}

	memset(&mixed, 0, sizeof(mixed));
	mixed.path = SQFS_MOUNT_POINT "/t_multi.bin";
	mixed.chunk = 65536;
	memset(&walker, 0, sizeof(walker));
	walker.consistent = 1;
	TEST_SUCC(pthread_create(&mixed_thread, NULL, sqfs_reader_thread,
				 &mixed));
	TEST_SUCC(pthread_create(&dir_thread, NULL, sqfs_dir_thread, &walker));
	TEST_SUCC(pthread_join(mixed_thread, NULL));
	TEST_SUCC(pthread_join(dir_thread, NULL));
	TEST_RES(mixed.error, _ret == 0);
	TEST_RES(strcmp(mixed.sha, SQFS_T_MULTI_SHA256), _ret == 0);
	TEST_RES(walker.error, _ret == 0);
	TEST_RES(walker.consistent, _ret == 1);

	sqfs_umount();
}
END_TEST()
