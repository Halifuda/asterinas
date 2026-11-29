// SPDX-License-Identifier: MPL-2.0

/*
 * Slice-six (concurrency and readahead) corpus driver (Asterinas side).
 *
 * matrix_batch_six.c includes this file and calls six_corpus_main().  The
 * slice-zero driver is pulled in unchanged for its mount helpers, SHA-256,
 * errno table, path join and the getdents64 record shape.
 *
 * Driver ops (one per case, see manifests/six_cases.tsv):
 *
 *   same:<path>:<chunks>
 *       8 threads each open their own fd and read <path> to EOF, each with
 *       its own chunk size, repeated twice.  Every thread then probes a
 *       1-byte read, a read crossing EOF and a read at EOF.
 *   diff:<path@off+len,...>
 *       8 threads read 8 distinct files (one range each) after one barrier.
 *   readdir:<path>:<from>:<step>:<target0>,<target1>,<target2>,<target3>
 *       8 threads scan <path>; the first 4 scan <from> + t*<step> entries,
 *       lseek to another entry's external d_off (<target>) and continue.
 *       Every thread compares its name/type/inode/d_off sequence with the
 *       driver's single-thread reference scan.
 *   mixed:<dir>:<path@off+len,...>
 *       4 readdir threads plus 4 read threads, twice.
 *   cold:<path>:<off>:<len>:<stride>
 *       8 threads first-fill the same page range plus two neighbour pages
 *       inside one data block, then a single thread reads the whole file.
 *   bad:<path>:<off>:<stride>:<len>:<good_off>:<good_len>
 *       8 threads read 8 pages of one corrupted data block; the driver then
 *       retries one page and reads a good range of the same file.
 *
 * Every operation arms a 30 s alarm: a deadlock prints "timeout" and exits
 * 124 instead of hanging the batch.  The host verifier compares the output
 * against corpus/manifests/expectations_six.json; the expected values come
 * from facts/behavior-six.md, never from the implementation.
 */

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <unistd.h>

#define main zero_corpus_main
#include "zero_corpus_impl.c"
#undef main

int zero_corpus_main(int argc, char **argv);

#define SIX_THREADS 8
#define SIX_READERS 4
#define SIX_PARTS 8
#define SIX_ROUNDS 2
#define SIX_ALARM_SECONDS 30
#define SIX_MAX_ITEMS 8
#define SIX_NAME_LEN 256
#define SIX_IO_CHUNK (1024 * 1024)

struct six_item {
	char path[MAX_PATH_LEN];
	off_t offset;
	size_t length;
};

struct six_dirent {
	char name[SIX_NAME_LEN];
	uint64_t ino;
	int type;
	int64_t d_off;
};

static void six_on_alarm(int signo)
{
	static const char message[] = "timeout\n";

	(void)signo;
	if (write(1, message, sizeof(message) - 1) < 0) {
		/* Nothing useful can be done from the handler. */
	}
	_exit(124);
}

static void six_arm_alarm(void)
{
	signal(SIGALRM, six_on_alarm);
	alarm(SIX_ALARM_SECONDS);
}

static void six_disarm_alarm(void)
{
	alarm(0);
}

/* ------------------------------------------------------------- sha-256 */
static void six_digest_hex(struct sha256_ctx *ctx, char out[65])
{
	unsigned char digest[32];
	int i;

	sha256_final(ctx, digest);
	for (i = 0; i < 32; i++)
		snprintf(out + i * 2, 3, "%02x", digest[i]);
}

static void six_sha_number(struct sha256_ctx *ctx, int64_t value)
{
	char text[32];
	int length = snprintf(text, sizeof(text), "%" PRIi64, value);

	if (length > 0)
		sha256_update(ctx, text, (size_t)length);
}

static void six_sha_name(struct sha256_ctx *ctx, const char *name)
{
	sha256_update(ctx, name, strlen(name));
}

/* Canonical sequence: name NUL ino NUL type NUL d_off NL per entry. */
static void six_seq_sha(const struct six_dirent *entries, size_t count,
			char out[65])
{
	struct sha256_ctx ctx;
	size_t index;
	char zero = '\0';
	char newline = '\n';

	sha256_init(&ctx);
	for (index = 0; index < count; index++) {
		six_sha_name(&ctx, entries[index].name);
		sha256_update(&ctx, &zero, 1);
		six_sha_number(&ctx, (int64_t)entries[index].ino);
		sha256_update(&ctx, &zero, 1);
		six_sha_number(&ctx, (int64_t)entries[index].type);
		sha256_update(&ctx, &zero, 1);
		six_sha_number(&ctx, entries[index].d_off);
		sha256_update(&ctx, &newline, 1);
	}
	six_digest_hex(&ctx, out);
}

static int six_compare_names(const void *left, const void *right)
{
	const char *const *a = left;
	const char *const *b = right;

	return strcmp(*a, *b);
}

/* Digest of the sorted name set: each name followed by a newline. */
static void six_names_sha(const struct six_dirent *entries, size_t count,
			  char out[65])
{
	const char **names;
	struct sha256_ctx ctx;
	size_t index;
	char newline = '\n';

	names = malloc((count ? count : 1) * sizeof(*names));
	if (names == NULL) {
		strcpy(out, "-");
		return;
	}
	for (index = 0; index < count; index++)
		names[index] = entries[index].name;
	qsort(names, count, sizeof(*names), six_compare_names);
	sha256_init(&ctx);
	for (index = 0; index < count; index++) {
		six_sha_name(&ctx, names[index]);
		sha256_update(&ctx, &newline, 1);
	}
	six_digest_hex(&ctx, out);
	free(names);
}

static int six_names_unique(const struct six_dirent *entries, size_t count)
{
	size_t left;
	size_t right;

	for (left = 0; left + 1 < count; left++)
		for (right = left + 1; right < count; right++)
			if (strcmp(entries[left].name, entries[right].name) ==
			    0)
				return 0;
	return 1;
}

/* --------------------------------------------------------------- utils */
/* Split on ':' into at most max parts; the buffer is modified in place. */
static int six_split(char *op, char *parts[], int max)
{
	int count = 0;
	char *cursor = op;

	while (count < max) {
		parts[count++] = cursor;
		cursor = strchr(cursor, ':');
		if (cursor == NULL)
			break;
		*cursor++ = '\0';
	}
	return count;
}

static int six_parse_items(const char *text, struct six_item *items, int max)
{
	char *copy;
	char *save = NULL;
	char *token;
	int count = 0;

	copy = strdup(text);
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

static int six_parse_chunks(const char *text, size_t *chunks, int max)
{
	char *copy;
	char *save = NULL;
	char *token;
	int count = 0;

	copy = strdup(text);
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

/* Hash [offset, offset + length); returns -1 only on a read error. */
static int six_hash_range(int fd, off_t offset, size_t length, char out[65],
			  unsigned long long *bytes)
{
	struct sha256_ctx ctx;
	char *buffer;
	size_t left = length;
	off_t position = offset;
	unsigned long long total = 0;

	buffer = malloc(SIX_IO_CHUNK);
	if (buffer == NULL)
		return -1;
	sha256_init(&ctx);
	while (left) {
		size_t take = left < SIX_IO_CHUNK ? left : SIX_IO_CHUNK;
		ssize_t got = pread(fd, buffer, take, position);

		if (got < 0) {
			free(buffer);
			return -1;
		}
		if (got == 0)
			break;
		sha256_update(&ctx, buffer, (size_t)got);
		position += got;
		left -= (size_t)got;
		total += (unsigned long long)got;
	}
	six_digest_hex(&ctx, out);
	free(buffer);
	*bytes = total;
	return 0;
}

/* Read one directory stream from the current offset into entries. */
static int six_scan_fd(int fd, struct six_dirent *entries, size_t max,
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
				snprintf(entries[*count].name,
					 sizeof(entries[*count].name), "%s",
					 entry->d_name);
				entries[*count].ino = (uint64_t)entry->d_ino;
				entries[*count].type = (int)entry->d_type;
				entries[*count].d_off = (int64_t)entry->d_off;
				(*count)++;
			}
			position += entry->d_reclen;
		}
	}
	return 0;
}

static int six_scan_path(const char *path, struct six_dirent *entries,
			 size_t max, size_t *count)
{
	int fd = open(path, O_RDONLY | O_DIRECTORY);
	int rc;

	if (fd < 0)
		return -1;
	if (lseek(fd, 0, SEEK_SET) < 0) {
		close(fd);
		return -1;
	}
	rc = six_scan_fd(fd, entries, max, count);
	close(fd);
	return rc;
}

static int six_sequence_equal(const struct six_dirent *left,
			      const struct six_dirent *right, size_t count)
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

/* ---------------------------------------------------------- same op */
struct six_same_round {
	int rc;
	int error;
	unsigned long long bytes;
	char sha256[65];
	long probe_one;
	long probe_cross;
	long probe_eof;
};

struct six_same_arg {
	char path[MAX_PATH_LEN];
	size_t chunk;
	int rounds;
	pthread_barrier_t *barrier;
	struct six_same_round rounds_out[SIX_ROUNDS];
};

static void *six_same_thread(void *data)
{
	struct six_same_arg *arg = data;
	struct stat status;
	char *buffer;
	int fd;
	int ready;
	int open_error = 0;
	int round;

	fd = open(arg->path, O_RDONLY);
	buffer = malloc(arg->chunk ? arg->chunk : 1);
	ready = fd >= 0 && buffer != NULL;
	if (!ready)
		open_error = errno;
	else if (fstat(fd, &status) != 0) {
		ready = 0;
		open_error = errno;
	}

	for (round = 0; round < arg->rounds; round++) {
		struct six_same_round *out = &arg->rounds_out[round];

		memset(out, 0, sizeof(*out));
		strcpy(out->sha256, "-");
		pthread_barrier_wait(arg->barrier);
		if (!ready) {
			out->rc = -1;
			out->error = open_error;
		} else {
			struct sha256_ctx ctx;
			off_t position = 0;
			unsigned long long total = 0;
			int rc = 0;
			int error = 0;

			sha256_init(&ctx);
			for (;;) {
				ssize_t got =
					pread(fd, buffer, arg->chunk, position);

				if (got < 0) {
					rc = -1;
					error = errno;
					break;
				}
				if (got == 0)
					break;
				sha256_update(&ctx, buffer, (size_t)got);
				total += (unsigned long long)got;
				position += got;
			}
			out->rc = rc;
			out->error = error;
			out->bytes = total;
			if (rc == 0) {
				char probe[10];
				ssize_t one;
				ssize_t cross;
				ssize_t eof;

				six_digest_hex(&ctx, out->sha256);
				one = pread(fd, probe, 1, 0);
				cross = pread(fd, probe, 10,
					      (off_t)status.st_size - 2);
				eof = pread(fd, probe, 10,
					    (off_t)status.st_size);
				if (one < 0 || cross < 0 || eof < 0) {
					out->rc = -1;
					out->error = errno;
				} else {
					out->probe_one = (long)one;
					out->probe_cross = (long)cross;
					out->probe_eof = (long)eof;
				}
			}
		}
		pthread_barrier_wait(arg->barrier);
	}
	if (fd >= 0)
		close(fd);
	free(buffer);
	return NULL;
}

static int six_run_threads(void *(*worker)(void *), void *args, size_t size)
{
	pthread_t threads[SIX_THREADS];
	int created = 0;
	int index;

	for (index = 0; index < SIX_THREADS; index++) {
		if (pthread_create(&threads[index], NULL, worker,
				   (char *)args + (size_t)index * size) != 0)
			break;
		created++;
	}
	for (index = 0; index < created; index++)
		pthread_join(threads[index], NULL);
	return created == SIX_THREADS ? 0 : -1;
}

static int six_run_same(const char *mnt, char *parts[], int nparts)
{
	struct six_same_arg *args;
	pthread_barrier_t barrier;
	size_t chunks[SIX_THREADS];
	char path[MAX_PATH_LEN];
	int chunk_count;
	int ok = 1;
	int round;
	int index;

	if (nparts != 3)
		return 2;
	if (path_join(path, mnt, parts[1]) != 0)
		return 2;
	chunk_count = six_parse_chunks(parts[2], chunks, SIX_THREADS);
	if (chunk_count != SIX_THREADS)
		return 2;
	args = calloc(SIX_THREADS, sizeof(*args));
	if (args == NULL)
		return 2;
	pthread_barrier_init(&barrier, NULL, SIX_THREADS);
	for (index = 0; index < SIX_THREADS; index++) {
		snprintf(args[index].path, sizeof(args[index].path), "%s",
			 path);
		args[index].chunk = chunks[index];
		args[index].rounds = SIX_ROUNDS;
		args[index].barrier = &barrier;
	}

	six_arm_alarm();
	if (six_run_threads(six_same_thread, args, sizeof(*args)) != 0)
		ok = 0;
	six_disarm_alarm();

	for (round = 0; round < SIX_ROUNDS; round++) {
		unsigned long long want_bytes = 0;
		char want_sha[65] = "-";

		for (index = 0; index < SIX_THREADS; index++) {
			struct six_same_round *out =
				&args[index].rounds_out[round];

			printf("same round=%d thread=%d chunk=%zu rc=%d "
			       "errno=%d bytes=%llu sha256=%s one=%ld cross=%ld "
			       "eof=%ld\n",
			       round + 1, index, args[index].chunk, out->rc,
			       out->error, out->bytes, out->sha256,
			       out->probe_one, out->probe_cross,
			       out->probe_eof);
			if (out->rc != 0 || out->probe_one != 1 ||
			    out->probe_cross != 2 || out->probe_eof != 0) {
				ok = 0;
				continue;
			}
			if (index == 0) {
				want_bytes = out->bytes;
				strcpy(want_sha, out->sha256);
			} else if (out->bytes != want_bytes ||
				   strcmp(out->sha256, want_sha) != 0) {
				ok = 0;
			}
		}
	}
	printf("same done threads=%d rounds=%d ok=%d\n", SIX_THREADS,
	       SIX_ROUNDS, ok);
	pthread_barrier_destroy(&barrier);
	free(args);
	return ok ? 0 : 1;
}

/* ---------------------------------------------------------- diff op */
struct six_diff_arg {
	char path[MAX_PATH_LEN];
	off_t offset;
	size_t length;
	pthread_barrier_t *barrier;
	int rc;
	int error;
	unsigned long long bytes;
	char sha256[65];
};

static void *six_diff_thread(void *data)
{
	struct six_diff_arg *arg = data;
	int fd;

	fd = open(arg->path, O_RDONLY);
	pthread_barrier_wait(arg->barrier);
	if (fd < 0) {
		arg->rc = -1;
		arg->error = errno;
		return NULL;
	}
	arg->rc = six_hash_range(fd, arg->offset, arg->length, arg->sha256,
				 &arg->bytes);
	if (arg->rc != 0)
		arg->error = errno;
	close(fd);
	return NULL;
}

static int six_run_diff(const char *mnt, char *parts[], int nparts)
{
	struct six_item items[SIX_MAX_ITEMS];
	struct six_diff_arg *args;
	pthread_barrier_t barrier;
	int item_count;
	int ok = 1;
	int index;

	if (nparts != 2)
		return 2;
	item_count = six_parse_items(parts[1], items, SIX_MAX_ITEMS);
	if (item_count != SIX_THREADS)
		return 2;
	args = calloc(SIX_THREADS, sizeof(*args));
	if (args == NULL)
		return 2;
	pthread_barrier_init(&barrier, NULL, SIX_THREADS);
	for (index = 0; index < SIX_THREADS; index++) {
		if (path_join(args[index].path, mnt, items[index].path) != 0) {
			free(args);
			return 2;
		}
		args[index].offset = items[index].offset;
		args[index].length = items[index].length;
		args[index].barrier = &barrier;
	}

	six_arm_alarm();
	if (six_run_threads(six_diff_thread, args, sizeof(*args)) != 0)
		ok = 0;
	six_disarm_alarm();

	for (index = 0; index < SIX_THREADS; index++) {
		printf("diff thread=%d path=%s off=%" PRIi64 " len=%zu rc=%d "
		       "errno=%d bytes=%llu sha256=%s\n",
		       index, items[index].path, (int64_t)items[index].offset,
		       items[index].length, args[index].rc, args[index].error,
		       args[index].bytes,
		       args[index].rc == 0 ? args[index].sha256 : "-");
		if (args[index].rc != 0 ||
		    args[index].bytes != items[index].length)
			ok = 0;
	}
	printf("diff done threads=%d ok=%d\n", SIX_THREADS, ok);
	pthread_barrier_destroy(&barrier);
	free(args);
	return ok ? 0 : 1;
}

/* ------------------------------------------------------- readdir op */
struct six_rd_arg {
	char path[MAX_PATH_LEN];
	int thread;
	int seek;
	int from;
	int target;
	const struct six_dirent *reference;
	size_t reference_count;
	pthread_barrier_t *barrier;
	int rc;
	int error;
	size_t count;
	int unique;
	int match;
	char names_sha256[65];
	char seq_sha256[65];
};

static void *six_rd_thread(void *data)
{
	struct six_rd_arg *arg = data;
	struct six_dirent *entries;
	size_t count = 0;
	int fd;

	entries = malloc(4096 * sizeof(*entries));
	fd = open(arg->path, O_RDONLY | O_DIRECTORY);
	pthread_barrier_wait(arg->barrier);
	strcpy(arg->names_sha256, "-");
	strcpy(arg->seq_sha256, "-");
	if (entries == NULL || fd < 0) {
		arg->rc = -1;
		arg->error = entries == NULL ? ENOMEM : errno;
		free(entries);
		if (fd >= 0)
			close(fd);
		return NULL;
	}
	if (arg->seek) {
		struct six_dirent *prefix;
		size_t prefix_count = 0;
		int scan_rc;

		prefix = malloc(4096 * sizeof(*prefix));
		if (prefix == NULL) {
			arg->rc = -1;
			arg->error = ENOMEM;
			free(entries);
			close(fd);
			return NULL;
		}
		if (lseek(fd, 0, SEEK_SET) < 0)
			scan_rc = -1;
		else
			scan_rc = 0;
		if (scan_rc == 0)
			scan_rc = six_scan_fd(fd, prefix, 4096, &prefix_count);
		if (scan_rc == 0 && (int)prefix_count >= arg->from &&
		    arg->target >= 1 &&
		    arg->target <= (int)arg->reference_count) {
			off_t target =
				(off_t)arg->reference[arg->target - 1].d_off;

			if (lseek(fd, target, SEEK_SET) < 0)
				scan_rc = -1;
			else
				scan_rc = 0;
		} else if (scan_rc == 0) {
			scan_rc = -1;
		}
		free(prefix);
		if (scan_rc == 0)
			scan_rc = six_scan_fd(fd, entries, 4096, &count);
		if (scan_rc != 0) {
			arg->rc = -1;
			arg->error = errno;
			free(entries);
			close(fd);
			return NULL;
		}
	} else if (six_scan_fd(fd, entries, 4096, &count) != 0) {
		arg->rc = -1;
		arg->error = errno;
		free(entries);
		close(fd);
		return NULL;
	}

	arg->rc = 0;
	arg->count = count;
	arg->unique = six_names_unique(entries, count);
	six_names_sha(entries, count, arg->names_sha256);
	six_seq_sha(entries, count, arg->seq_sha256);
	if (arg->seek) {
		if (arg->target > (int)arg->reference_count)
			arg->match = 0;
		else
			arg->match = six_sequence_equal(
				entries, arg->reference + arg->target, count);
	} else {
		if (count != arg->reference_count)
			arg->match = 0;
		else
			arg->match = six_sequence_equal(entries, arg->reference,
							count);
	}
	free(entries);
	close(fd);
	return NULL;
}

static int six_parse_targets(const char *text, int *targets, int max)
{
	char *copy;
	char *save = NULL;
	char *token;
	int count = 0;

	copy = strdup(text);
	if (copy == NULL)
		return -1;
	for (token = strtok_r(copy, ",", &save); token != NULL;
	     token = strtok_r(NULL, ",", &save)) {
		if (count >= max)
			break;
		targets[count++] = (int)strtol(token, NULL, 0);
	}
	free(copy);
	return count;
}

static int six_run_readdir(const char *mnt, char *parts[], int nparts)
{
	struct six_dirent *reference;
	struct six_rd_arg *args;
	pthread_barrier_t barrier;
	char path[MAX_PATH_LEN];
	int targets[SIX_READERS];
	size_t reference_count = 0;
	int target_count;
	int ok = 1;
	int index;

	if (nparts != 5)
		return 2;
	if (path_join(path, mnt, parts[1]) != 0)
		return 2;
	target_count = six_parse_targets(parts[4], targets, SIX_READERS);
	if (target_count != SIX_READERS)
		return 2;
	reference = malloc(4096 * sizeof(*reference));
	args = calloc(SIX_THREADS, sizeof(*args));
	if (reference == NULL || args == NULL) {
		free(reference);
		free(args);
		return 2;
	}
	if (six_scan_path(path, reference, 4096, &reference_count) != 0) {
		printf("rdref path=%s rc=-1 errno=%d\n", parts[1], errno);
		free(reference);
		free(args);
		return 1;
	}
	{
		char names_sha256[65];
		char seq_sha256[65];

		six_names_sha(reference, reference_count, names_sha256);
		six_seq_sha(reference, reference_count, seq_sha256);
		printf("rdref path=%s count=%zu names_sha256=%s seq_sha256=%s\n",
		       parts[1], reference_count, names_sha256, seq_sha256);
		for (index = 0; index < SIX_READERS; index++) {
			char suffix_sha[65];

			if (targets[index] > (int)reference_count)
				strcpy(suffix_sha, "-");
			else
				six_seq_sha(reference + targets[index],
					    reference_count -
						    (size_t)targets[index],
					    suffix_sha);
			printf("rdref suffix target=%d count=%zu seq_sha256=%s\n",
			       targets[index],
			       targets[index] > (int)reference_count ?
				       0 :
				       reference_count - (size_t)targets[index],
			       suffix_sha);
		}
	}

	pthread_barrier_init(&barrier, NULL, SIX_THREADS);
	for (index = 0; index < SIX_THREADS; index++) {
		snprintf(args[index].path, sizeof(args[index].path), "%s",
			 path);
		args[index].thread = index;
		args[index].seek = index < SIX_READERS;
		args[index].from = atoi(parts[2]) + index * atoi(parts[3]);
		if (args[index].seek)
			args[index].target = targets[index];
		args[index].reference = reference;
		args[index].reference_count = reference_count;
		args[index].barrier = &barrier;
	}

	six_arm_alarm();
	if (six_run_threads(six_rd_thread, args, sizeof(*args)) != 0)
		ok = 0;
	six_disarm_alarm();

	for (index = 0; index < SIX_THREADS; index++) {
		struct six_rd_arg *arg = &args[index];

		if (arg->seek) {
			size_t want =
				arg->target <= (int)reference_count ?
					reference_count - (size_t)arg->target :
					0;

			printf("rd thread=%d kind=seek from=%d target=%d "
			       "count=%zu names_sha256=%s seq_sha256=%s "
			       "unique=%d match=%d rc=%d errno=%d\n",
			       index, arg->from, arg->target, arg->count,
			       arg->names_sha256, arg->seq_sha256, arg->unique,
			       arg->match, arg->rc, arg->error);
			if (arg->rc != 0 || arg->match != 1 ||
			    arg->count != want)
				ok = 0;
		} else {
			printf("rd thread=%d kind=full count=%zu "
			       "names_sha256=%s seq_sha256=%s unique=%d "
			       "match=%d rc=%d errno=%d\n",
			       index, arg->count, arg->names_sha256,
			       arg->seq_sha256, arg->unique, arg->match,
			       arg->rc, arg->error);
			if (arg->rc != 0 || arg->match != 1 ||
			    arg->count != reference_count || arg->unique != 1)
				ok = 0;
		}
	}
	printf("rd done threads=%d ok=%d\n", SIX_THREADS, ok);
	pthread_barrier_destroy(&barrier);
	free(reference);
	free(args);
	return ok ? 0 : 1;
}

/* --------------------------------------------------------- mixed op */
struct six_mix_rd_arg {
	char path[MAX_PATH_LEN];
	int thread;
	int rounds;
	const struct six_dirent *reference;
	size_t reference_count;
	pthread_barrier_t *barrier;
	int rc[SIX_ROUNDS];
	int error[SIX_ROUNDS];
	size_t count[SIX_ROUNDS];
	int unique[SIX_ROUNDS];
	int match[SIX_ROUNDS];
	char names_sha256[SIX_ROUNDS][65];
	char seq_sha256[SIX_ROUNDS][65];
};

struct six_mix_read_arg {
	char path[MAX_PATH_LEN];
	off_t offset;
	size_t length;
	int rounds;
	pthread_barrier_t *barrier;
	int rc[SIX_ROUNDS];
	int error[SIX_ROUNDS];
	unsigned long long bytes[SIX_ROUNDS];
	char sha256[SIX_ROUNDS][65];
};

static void *six_mix_rd_thread(void *data)
{
	struct six_mix_rd_arg *arg = data;
	struct six_dirent *entries;
	int fd;
	int round;

	entries = malloc(4096 * sizeof(*entries));
	fd = open(arg->path, O_RDONLY | O_DIRECTORY);
	for (round = 0; round < arg->rounds; round++) {
		size_t count = 0;

		pthread_barrier_wait(arg->barrier);
		strcpy(arg->names_sha256[round], "-");
		strcpy(arg->seq_sha256[round], "-");
		if (entries == NULL || fd < 0) {
			arg->rc[round] = -1;
			arg->error[round] = entries == NULL ? ENOMEM : errno;
		} else if (lseek(fd, 0, SEEK_SET) < 0) {
			arg->rc[round] = -1;
			arg->error[round] = errno;
		} else if (six_scan_fd(fd, entries, 4096, &count) != 0) {
			arg->rc[round] = -1;
			arg->error[round] = errno;
		} else {
			arg->rc[round] = 0;
			arg->count[round] = count;
			arg->unique[round] = six_names_unique(entries, count);
			six_names_sha(entries, count, arg->names_sha256[round]);
			six_seq_sha(entries, count, arg->seq_sha256[round]);
			arg->match[round] = count == arg->reference_count &&
					    six_sequence_equal(entries,
							       arg->reference,
							       count);
		}
		pthread_barrier_wait(arg->barrier);
	}
	if (fd >= 0)
		close(fd);
	free(entries);
	return NULL;
}

static void *six_mix_read_thread(void *data)
{
	struct six_mix_read_arg *arg = data;
	int fd;
	int round;

	fd = open(arg->path, O_RDONLY);
	for (round = 0; round < arg->rounds; round++) {
		pthread_barrier_wait(arg->barrier);
		strcpy(arg->sha256[round], "-");
		if (fd < 0) {
			arg->rc[round] = -1;
			arg->error[round] = errno;
		} else {
			arg->rc[round] = six_hash_range(fd, arg->offset,
							arg->length,
							arg->sha256[round],
							&arg->bytes[round]);
			if (arg->rc[round] != 0)
				arg->error[round] = errno;
		}
		pthread_barrier_wait(arg->barrier);
	}
	if (fd >= 0)
		close(fd);
	return NULL;
}

static int six_run_mixed(const char *mnt, char *parts[], int nparts)
{
	struct six_item reads[4];
	struct six_dirent *reference;
	struct six_mix_rd_arg *rd_args;
	struct six_mix_read_arg *read_args;
	pthread_barrier_t barrier;
	pthread_t rd_threads[SIX_READERS];
	pthread_t read_threads[SIX_READERS];
	int rd_created[SIX_READERS] = { 0 };
	int read_created[SIX_READERS] = { 0 };
	char dir[MAX_PATH_LEN];
	size_t reference_count = 0;
	int item_count;
	int ok = 1;
	int round;
	int index;

	if (nparts != 3)
		return 2;
	if (path_join(dir, mnt, parts[1]) != 0)
		return 2;
	item_count = six_parse_items(parts[2], reads, 4);
	if (item_count != 4)
		return 2;
	reference = malloc(4096 * sizeof(*reference));
	rd_args = calloc(SIX_READERS, sizeof(*rd_args));
	read_args = calloc(SIX_READERS, sizeof(*read_args));
	if (reference == NULL || rd_args == NULL || read_args == NULL) {
		free(reference);
		free(rd_args);
		free(read_args);
		return 2;
	}
	if (six_scan_path(dir, reference, 4096, &reference_count) != 0) {
		printf("mixref path=%s rc=-1 errno=%d\n", parts[1], errno);
		free(reference);
		free(rd_args);
		free(read_args);
		return 1;
	}
	{
		char names_sha256[65];

		six_names_sha(reference, reference_count, names_sha256);
		printf("mixref path=%s count=%zu names_sha256=%s\n", parts[1],
		       reference_count, names_sha256);
	}

	pthread_barrier_init(&barrier, NULL, SIX_THREADS);
	for (index = 0; index < SIX_READERS; index++) {
		snprintf(rd_args[index].path, sizeof(rd_args[index].path), "%s",
			 dir);
		rd_args[index].thread = index;
		rd_args[index].rounds = SIX_ROUNDS;
		rd_args[index].reference = reference;
		rd_args[index].reference_count = reference_count;
		rd_args[index].barrier = &barrier;
		if (path_join(read_args[index].path, mnt, reads[index].path) !=
		    0) {
			free(reference);
			free(rd_args);
			free(read_args);
			return 2;
		}
		read_args[index].offset = reads[index].offset;
		read_args[index].length = reads[index].length;
		read_args[index].rounds = SIX_ROUNDS;
		read_args[index].barrier = &barrier;
	}

	six_arm_alarm();
	for (index = 0; index < SIX_READERS; index++) {
		if (pthread_create(&rd_threads[index], NULL, six_mix_rd_thread,
				   &rd_args[index]) == 0)
			rd_created[index] = 1;
		else
			ok = 0;
		if (pthread_create(&read_threads[index], NULL,
				   six_mix_read_thread, &read_args[index]) == 0)
			read_created[index] = 1;
		else
			ok = 0;
	}
	for (index = 0; index < SIX_READERS; index++) {
		if (rd_created[index])
			pthread_join(rd_threads[index], NULL);
		if (read_created[index])
			pthread_join(read_threads[index], NULL);
	}
	six_disarm_alarm();

	for (round = 0; round < SIX_ROUNDS; round++) {
		for (index = 0; index < SIX_READERS; index++) {
			struct six_mix_rd_arg *arg = &rd_args[index];

			printf("mix kind=rd round=%d thread=%d count=%zu "
			       "names_sha256=%s seq_sha256=%s unique=%d "
			       "match=%d rc=%d errno=%d\n",
			       round + 1, index, arg->count[round],
			       arg->names_sha256[round], arg->seq_sha256[round],
			       arg->unique[round], arg->match[round],
			       arg->rc[round], arg->error[round]);
			if (arg->rc[round] != 0 || arg->match[round] != 1 ||
			    arg->count[round] != reference_count ||
			    arg->unique[round] != 1)
				ok = 0;
		}
		for (index = 0; index < SIX_READERS; index++) {
			struct six_mix_read_arg *arg = &read_args[index];

			printf("mix kind=read round=%d thread=%d path=%s "
			       "off=%" PRIi64 " len=%zu rc=%d errno=%d "
			       "bytes=%llu sha256=%s\n",
			       round + 1, SIX_READERS + index,
			       reads[index].path, (int64_t)reads[index].offset,
			       reads[index].length, arg->rc[round],
			       arg->error[round], arg->bytes[round],
			       arg->rc[round] == 0 ? arg->sha256[round] : "-");
			if (arg->rc[round] != 0 ||
			    arg->bytes[round] != reads[index].length)
				ok = 0;
		}
	}
	printf("mix done rounds=%d ok=%d\n", SIX_ROUNDS, ok);
	pthread_barrier_destroy(&barrier);
	free(reference);
	free(rd_args);
	free(read_args);
	return ok ? 0 : 1;
}

/* ---------------------------------------------------------- cold op */
struct six_cold_arg {
	char path[MAX_PATH_LEN];
	off_t offset;
	size_t length;
	off_t stride;
	pthread_barrier_t *barrier;
	int rc;
	int error;
	char sha256[3][65];
};

static void *six_cold_thread(void *data)
{
	struct six_cold_arg *arg = data;
	int fd;
	int index;

	fd = open(arg->path, O_RDONLY);
	pthread_barrier_wait(arg->barrier);
	if (fd < 0) {
		arg->rc = -1;
		arg->error = errno;
		return NULL;
	}
	for (index = 0; index < 3; index++) {
		unsigned long long bytes = 0;

		strcpy(arg->sha256[index], "-");
		arg->rc = six_hash_range(fd, arg->offset + index * arg->stride,
					 arg->length, arg->sha256[index],
					 &bytes);
		if (arg->rc != 0) {
			arg->error = errno;
			break;
		}
		if (bytes != arg->length)
			arg->rc = -1;
	}
	close(fd);
	return NULL;
}

static int six_run_cold(const char *mnt, char *parts[], int nparts)
{
	struct six_cold_arg *args;
	struct stat status;
	pthread_barrier_t barrier;
	char path[MAX_PATH_LEN];
	int ok = 1;
	int index;

	if (nparts != 5)
		return 2;
	if (path_join(path, mnt, parts[1]) != 0)
		return 2;
	args = calloc(SIX_THREADS, sizeof(*args));
	if (args == NULL)
		return 2;
	pthread_barrier_init(&barrier, NULL, SIX_THREADS);
	for (index = 0; index < SIX_THREADS; index++) {
		snprintf(args[index].path, sizeof(args[index].path), "%s",
			 path);
		args[index].offset = (off_t)strtoll(parts[2], NULL, 0);
		args[index].length = (size_t)strtoull(parts[3], NULL, 0);
		args[index].stride = (off_t)strtoll(parts[4], NULL, 0);
		args[index].barrier = &barrier;
	}

	six_arm_alarm();
	if (six_run_threads(six_cold_thread, args, sizeof(*args)) != 0)
		ok = 0;
	six_disarm_alarm();

	for (index = 0; index < SIX_THREADS; index++) {
		printf("cold thread=%d path=%s rc=%d errno=%d r0_off=%" PRIi64
		       " r1_off=%" PRIi64 " r2_off=%" PRIi64 " len=%zu "
		       "r0_sha256=%s r1_sha256=%s r2_sha256=%s\n",
		       index, parts[1], args[index].rc, args[index].error,
		       (int64_t)(args[index].offset),
		       (int64_t)(args[index].offset + args[index].stride),
		       (int64_t)(args[index].offset + 2 * args[index].stride),
		       args[index].length, args[index].sha256[0],
		       args[index].sha256[1], args[index].sha256[2]);
		if (args[index].rc != 0)
			ok = 0;
	}

	if (stat(path, &status) != 0) {
		printf("cold full path=%s rc=-1 errno=%d\n", parts[1], errno);
		ok = 0;
	} else {
		int fd = open(path, O_RDONLY);
		char sha256[65] = "-";
		unsigned long long bytes = 0;
		int rc;

		if (fd < 0) {
			printf("cold full path=%s rc=-1 errno=%d\n", parts[1],
			       errno);
			ok = 0;
		} else {
			rc = six_hash_range(fd, 0, (size_t)status.st_size,
					    sha256, &bytes);
			close(fd);
			printf("cold full path=%s rc=%d errno=%d bytes=%llu "
			       "sha256=%s\n",
			       parts[1], rc, rc == 0 ? 0 : errno, bytes,
			       rc == 0 ? sha256 : "-");
			if (rc != 0 ||
			    bytes != (unsigned long long)status.st_size)
				ok = 0;
		}
	}
	printf("cold done threads=%d ok=%d\n", SIX_THREADS, ok);
	pthread_barrier_destroy(&barrier);
	free(args);
	return ok ? 0 : 1;
}

/* ----------------------------------------------------------- bad op */
struct six_bad_arg {
	char path[MAX_PATH_LEN];
	off_t offset;
	size_t length;
	pthread_barrier_t *barrier;
	int rc;
	int error;
};

static void *six_bad_thread(void *data)
{
	struct six_bad_arg *arg = data;
	char *buffer;
	int fd;

	fd = open(arg->path, O_RDONLY);
	buffer = malloc(arg->length ? arg->length : 1);
	pthread_barrier_wait(arg->barrier);
	if (fd < 0 || buffer == NULL) {
		arg->rc = -1;
		arg->error = fd < 0 ? errno : ENOMEM;
		free(buffer);
		if (fd >= 0)
			close(fd);
		return NULL;
	}
	{
		ssize_t got = pread(fd, buffer, arg->length, arg->offset);

		if (got < 0) {
			arg->rc = -1;
			arg->error = errno;
		} else {
			arg->rc = (int)got;
			arg->error = 0;
		}
	}
	free(buffer);
	close(fd);
	return NULL;
}

static int six_run_bad(const char *mnt, char *parts[], int nparts)
{
	struct six_bad_arg *args;
	pthread_barrier_t barrier;
	char path[MAX_PATH_LEN];
	off_t offset;
	off_t stride;
	size_t length;
	off_t good_offset;
	size_t good_length;
	int eio_count = 0;
	int retry_eio = 0;
	int good_ok = 0;
	int ok = 1;
	int index;

	if (nparts != 7)
		return 2;
	if (path_join(path, mnt, parts[1]) != 0)
		return 2;
	offset = (off_t)strtoll(parts[2], NULL, 0);
	stride = (off_t)strtoll(parts[3], NULL, 0);
	length = (size_t)strtoull(parts[4], NULL, 0);
	good_offset = (off_t)strtoll(parts[5], NULL, 0);
	good_length = (size_t)strtoull(parts[6], NULL, 0);
	args = calloc(SIX_THREADS, sizeof(*args));
	if (args == NULL)
		return 2;
	pthread_barrier_init(&barrier, NULL, SIX_THREADS);
	for (index = 0; index < SIX_THREADS; index++) {
		snprintf(args[index].path, sizeof(args[index].path), "%s",
			 path);
		args[index].offset = offset + (off_t)index * stride;
		args[index].length = length;
		args[index].barrier = &barrier;
	}

	six_arm_alarm();
	if (six_run_threads(six_bad_thread, args, sizeof(*args)) != 0)
		ok = 0;
	six_disarm_alarm();

	for (index = 0; index < SIX_THREADS; index++) {
		printf("bad thread=%d path=%s off=%" PRIi64 " len=%zu rc=%d "
		       "errno=%d\n",
		       index, parts[1], (int64_t)args[index].offset,
		       args[index].length, args[index].rc, args[index].error);
		if (args[index].rc != -1 || args[index].error != EIO)
			ok = 0;
		else
			eio_count++;
	}

	{
		char *buffer = malloc(length ? length : 1);
		int fd = open(path, O_RDONLY);
		ssize_t got = -1;
		int error = 0;

		if (fd >= 0 && buffer != NULL)
			got = pread(fd, buffer, length, offset);
		if (got < 0)
			error = errno;
		printf("bad retry path=%s off=%" PRIi64 " len=%zu rc=%d "
		       "errno=%d\n",
		       parts[1], (int64_t)offset, length,
		       got < 0 ? -1 : (int)got, error);
		if (got >= 0 || error != EIO)
			ok = 0;
		else
			retry_eio = 1;
		if (fd >= 0)
			close(fd);
		free(buffer);
	}

	{
		char *buffer = malloc(good_length ? good_length : 1);
		char sha256[65] = "-";
		int fd = open(path, O_RDONLY);
		ssize_t got = -1;
		int error = 0;

		if (fd >= 0 && buffer != NULL)
			got = pread(fd, buffer, good_length, good_offset);
		if (got < 0)
			error = errno;
		if (got >= 0) {
			struct sha256_ctx ctx;

			sha256_init(&ctx);
			sha256_update(&ctx, buffer, (size_t)got);
			six_digest_hex(&ctx, sha256);
		}
		printf("bad good path=%s off=%" PRIi64 " len=%zu rc=%d "
		       "errno=%d bytes=%zd sha256=%s\n",
		       parts[1], (int64_t)good_offset, good_length,
		       got < 0 ? -1 : 0, error, got < 0 ? 0 : got,
		       got >= 0 ? sha256 : "-");
		if (got < 0 || (size_t)got != good_length)
			ok = 0;
		else
			good_ok = 1;
		if (fd >= 0)
			close(fd);
		free(buffer);
	}

	printf("bad done threads=%d eio=%d retry_eio=%d good_ok=%d ok=%d\n",
	       SIX_THREADS, eio_count, retry_eio, good_ok, ok);
	pthread_barrier_destroy(&barrier);
	free(args);
	return ok ? 0 : 1;
}

/* ---------------------------------------------------------------- main */
static int six_is_op(const char *op)
{
	return strcmp(op, "same") == 0 || strcmp(op, "diff") == 0 ||
	       strcmp(op, "readdir") == 0 || strcmp(op, "mixed") == 0 ||
	       strcmp(op, "cold") == 0 || strcmp(op, "bad") == 0;
}

static int six_dispatch(const char *mnt, char *parts[], int nparts)
{
	const char *op = parts[0];

	if (strcmp(op, "same") == 0)
		return six_run_same(mnt, parts, nparts);
	if (strcmp(op, "diff") == 0)
		return six_run_diff(mnt, parts, nparts);
	if (strcmp(op, "readdir") == 0)
		return six_run_readdir(mnt, parts, nparts);
	if (strcmp(op, "mixed") == 0)
		return six_run_mixed(mnt, parts, nparts);
	if (strcmp(op, "cold") == 0)
		return six_run_cold(mnt, parts, nparts);
	if (strcmp(op, "bad") == 0)
		return six_run_bad(mnt, parts, nparts);
	return -1;
}

int six_corpus_main(int argc, char **argv)
{
	char *parts[SIX_PARTS];
	char op_copy[4096];
	const char *image;
	const char *mnt;
	int nparts;
	int rc;

	setvbuf(stdout, NULL, _IOLBF, 0);
	if (argc != 4)
		return zero_corpus_main(argc, argv);
	image = argv[1];
	mnt = argv[2];
	if (strlen(argv[3]) >= sizeof(op_copy)) {
		fprintf(stderr, "six_corpus: driver_op too long\n");
		return 2;
	}
	strcpy(op_copy, argv[3]);
	nparts = six_split(op_copy, parts, SIX_PARTS);
	if (!six_is_op(parts[0]))
		return zero_corpus_main(argc, argv);

	if (mount_image(image, mnt) != 0) {
		printf("mount rc=-1 errno=%d\n", errno);
		return 2;
	}
	printf("mount rc=0\n");
	rc = six_dispatch(mnt, parts, nparts);
	unmount_image(mnt);
	return rc == 0 ? 0 : 1;
}
