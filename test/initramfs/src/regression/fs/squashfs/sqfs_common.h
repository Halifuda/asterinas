// SPDX-License-Identifier: MPL-2.0

#ifndef SQFS_COMMON_H
#define SQFS_COMMON_H

#include <stddef.h>

#include "sqfs_ops.h"

/*
 * Case table, image manifest, device matching and per-case comparison.
 * This translation unit never includes test.h and never defines FN_*.
 */

#define SQFS_MAX_CASES 512
#define SQFS_MAX_IMAGES 128
#define SQFS_MAX_EXPECTS 2048
#define SQFS_MAX_PATH 512
#define SQFS_MAX_LINE 1024
#define SQFS_CASE_ID_LEN 32
#define SQFS_IMAGE_NAME_LEN 128
#define SQFS_SHA256_HEX_LEN 65
#define SQFS_FIELD_LEN 256
#define SQFS_DETAIL_LEN 512

struct sqfs_expect {
	char case_id[SQFS_CASE_ID_LEN];
	char key[SQFS_OBS_KEY_LEN];
	char cmp[8];
	char value[SQFS_OBS_VALUE_LEN];
	char note[SQFS_FIELD_LEN];
};

struct sqfs_image {
	char name[SQFS_IMAGE_NAME_LEN];
	char sha256[SQFS_SHA256_HEX_LEN];
	long long size;
	char device[32];
	int mount_errno;
	size_t case_count;
	int queued;
};

struct sqfs_case {
	char id[SQFS_CASE_ID_LEN];
	char rows[SQFS_FIELD_LEN];
	char image_name[SQFS_IMAGE_NAME_LEN];
	struct sqfs_image *image;
	char op[SQFS_OP_LEN];
	char expected_errno[32];
	char expected_result[SQFS_FIELD_LEN];
	char anchor[SQFS_FIELD_LEN];
	char basis[32];
	const char *device;
};

struct sqfs_runner {
	struct sqfs_case *cases;
	size_t case_count;
	struct sqfs_image *images;
	size_t image_count;
	struct sqfs_case **plan;
	size_t plan_count;
	struct sqfs_expect *expects;
	size_t expect_count;
	struct sqfs_image *mounted;
	char mount_point[SQFS_MAX_PATH];
	char detail[SQFS_DETAIL_LEN];
	size_t pass;
	size_t fail;
	size_t unrun;
};

int sqfs_runner_init(struct sqfs_runner *runner, const char *cases_path,
		     const char *expect_path, const char *manifest_path,
		     const char *mount_point);
int sqfs_runner_scan_devices(struct sqfs_runner *runner);
int sqfs_run_case(struct sqfs_runner *runner, struct sqfs_case *case_row);
const char *sqfs_case_detail(const struct sqfs_runner *runner);
void sqfs_runner_fini(struct sqfs_runner *runner);
void sqfs_sha256_hex(const void *data, size_t length,
		     char out[SQFS_SHA256_HEX_LEN]);
const char *sqfs_errno_name(int error);
int sqfs_errno_value(const char *name);

#endif
