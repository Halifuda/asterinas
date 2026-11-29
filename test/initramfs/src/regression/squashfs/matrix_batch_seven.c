// SPDX-License-Identifier: MPL-2.0

/*
 * Batch driver for the slice-seven (malformed image) squashfs corpus matrix.
 *
 * Same shape as matrix_batch_four.c, with the slice-seven table and the
 * slice-seven driver.  The QEMU harness attaches a subset of corpus images as
 * virtio-blk devices; this program reads
 * /test/squashfs/matrix_cases_seven.tsv (generated from
 * manifests/seven_cases.tsv and the corpus hash manifests), identifies each
 * attached device by the image's SHA-256 and size, and runs each case.
 *
 * Cases whose image is not attached in this boot print UNRUN and the batch
 * exits successfully, so a boot carrying only an older table is unaffected.
 */

#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#include "seven_corpus_driver.c"

#define CASES_PATH "/test/squashfs/matrix_cases_seven.tsv"
#define MOUNT_POINT "/squashfs"
#define MAX_CASES 128
#define MAX_TSV_LINE 1024

struct seven_case {
	char id[32];
	char image[128];
	char sha256[65];
	long size;
	char driver_op[256];
	char device[32];
};

static struct seven_case seven_cases[MAX_CASES];
static char tsv_line[MAX_TSV_LINE];

static int split_tabs(char *line, char **fields, int max_fields)
{
	int count = 0;
	char *cursor = line;

	while (count < max_fields) {
		fields[count++] = cursor;
		cursor = strchr(cursor, '\t');
		if (cursor == NULL)
			break;
		*cursor++ = '\0';
	}
	return count;
}

static int load_cases(void)
{
	FILE *file;
	int count = 0;

	file = fopen(CASES_PATH, "r");
	if (file == NULL) {
		fprintf(stderr, "matrix_batch_seven: open %s: %s\n", CASES_PATH,
			strerror(errno));
		return -1;
	}

	while (count < MAX_CASES && fgets(tsv_line, sizeof(tsv_line), file)) {
		char *fields[8];
		int nfields;
		long size;
		struct seven_case *entry;

		tsv_line[strcspn(tsv_line, "\r\n")] = '\0';
		if (tsv_line[0] == '\0' || tsv_line[0] == '#')
			continue;

		nfields = split_tabs(tsv_line, fields, 8);
		if (nfields < 7)
			continue;
		if (strcmp(fields[0], "case_id") == 0)
			continue;

		size = strtol(fields[4], NULL, 0);
		if (size <= 0) {
			fprintf(stderr, "matrix_batch_seven: bad size for %s\n",
				fields[0]);
			continue;
		}
		entry = &seven_cases[count];
		snprintf(entry->id, sizeof(entry->id), "%s", fields[0]);
		snprintf(entry->image, sizeof(entry->image), "%s", fields[2]);
		snprintf(entry->sha256, sizeof(entry->sha256), "%s", fields[3]);
		entry->size = size;
		snprintf(entry->driver_op, sizeof(entry->driver_op), "%s",
			 fields[5]);
		entry->device[0] = '\0';
		count++;
	}

	fclose(file);
	return count;
}

static long max_image_size(int count)
{
	long max_size = 4096;
	int i;

	for (i = 0; i < count; i++) {
		if (seven_cases[i].size > max_size)
			max_size = seven_cases[i].size;
	}
	return max_size;
}

/* Map attached block devices to table rows by exact SHA-256 and size. */
static void map_devices(int count, long max_size)
{
	char path[32];
	char hash[65];
	char *buf;
	int letter;

	buf = malloc((size_t)max_size);
	if (buf == NULL)
		return;

	for (letter = 'a'; letter <= 'z'; letter++) {
		size_t total = 0;
		int fd;
		int i;

		snprintf(path, sizeof(path), "/dev/vd%c", letter);
		fd = open(path, O_RDONLY);
		if (fd < 0)
			continue;
		while (total < (size_t)max_size) {
			ssize_t nread =
				read(fd, buf + total, (size_t)max_size - total);
			if (nread <= 0)
				break;
			total += (size_t)nread;
		}
		close(fd);
		if (total == 0)
			continue;

		sha256_hex(buf, total, hash);
		for (i = 0; i < count; i++) {
			if (seven_cases[i].device[0] != '\0')
				continue;
			if (seven_cases[i].size != (long)total)
				continue;
			if (strcmp(seven_cases[i].sha256, hash) != 0)
				continue;
			snprintf(seven_cases[i].device,
				 sizeof(seven_cases[i].device), "%s", path);
		}
	}

	free(buf);
}

int main(void)
{
	int count;
	int i;
	int pass = 0;
	int fail = 0;
	int unrun = 0;

	count = load_cases();
	if (count <= 0) {
		fprintf(stderr, "matrix_batch_seven: no cases loaded from %s\n",
			CASES_PATH);
		return 2;
	}

	if (mkdir(MOUNT_POINT, 0755) != 0 && errno != EEXIST) {
		fprintf(stderr, "matrix_batch_seven: mkdir %s: %s\n",
			MOUNT_POINT, strerror(errno));
		return 2;
	}

	map_devices(count, max_image_size(count));

	for (i = 0; i < count; i++) {
		struct seven_case *entry = &seven_cases[i];
		char *argv[4];
		int rc;

		if (entry->device[0] == '\0') {
			printf("UNRUN %s image-not-attached %s\n", entry->id,
			       entry->image);
			unrun++;
			continue;
		}

		printf("@@CASE %s DEV %s\n", entry->id, entry->device);
		printf("@@CASE %s BEGIN %s %s\n", entry->id, entry->image,
		       entry->driver_op);
		fflush(stdout);

		argv[0] = (char *)"seven_corpus";
		argv[1] = entry->device;
		argv[2] = (char *)MOUNT_POINT;
		argv[3] = entry->driver_op;
		rc = seven_corpus_main(4, argv);

		fflush(stdout);
		printf("@@CASE %s RC %d\n", entry->id, rc);
		if (rc == 0) {
			printf("PASS %s\n", entry->id);
			pass++;
		} else {
			printf("FAIL %s driver_rc=%d\n", entry->id, rc);
			fail++;
		}
		fflush(stdout);
	}

	printf("RESULT pass=%d fail=%d unrun=%d\n", pass, fail, unrun);
	if (pass == 0 && fail == 0) {
		printf("SKIP no slice-seven corpus images attached\n");
		return 0;
	}
	if (fail == 0) {
		printf("All squashfs slice-seven cases passed.\n");
		return 0;
	}
	return 1;
}
