// SPDX-License-Identifier: MPL-2.0

/*
 * mount_metadata group entry point. This is the only translation unit that
 * includes test.h; the shared squashfs files are plain objects linked in.
 */

#define _GNU_SOURCE

#include <stdio.h>
#include <stdlib.h>

#include "../../common/test.h"
#include "sqfs_common.h"

#define CASES_PATH "cases_mount_metadata.tsv"
#define EXPECT_PATH "expect_mount_metadata.tsv"
#define MANIFEST_PATH "images.sha256"
#define MOUNT_POINT "/test/squashfs"

static struct sqfs_runner runner;

FN_SETUP(open_tables)
{
	CHECK(sqfs_runner_init(&runner, CASES_PATH, EXPECT_PATH, MANIFEST_PATH,
			       MOUNT_POINT));
	CHECK(sqfs_runner_scan_devices(&runner));
}
END_SETUP()

FN_TEST(cases)
{
	size_t i;

	for (i = 0; i < runner.plan_count; i++) {
		struct sqfs_case *case_row = runner.plan[i];
		int rc;

		if (case_row->device == NULL) {
			printf("UNRUN %s image-not-attached\n", case_row->id);
			runner.unrun++;
			fflush(stdout);
			continue;
		}

		rc = TEST_RES(sqfs_run_case(&runner, case_row), _ret == 0);
		if (rc == 0) {
			printf("PASS %s\n", case_row->id);
			runner.pass++;
		} else {
			printf("FAIL %s %s\n", case_row->id,
			       sqfs_case_detail(&runner));
			runner.fail++;
		}
		fflush(stdout);
	}

	printf("SQUASHFS RESULT group=mount_metadata pass=%zu fail=%zu unrun=%zu\n",
	       runner.pass, runner.fail, runner.unrun);
	fflush(stdout);

	if (runner.pass + runner.fail + runner.unrun != runner.plan_count) {
		fprintf(stderr, "squashfs: counted %zu cases, table has %zu\n",
			runner.pass + runner.fail + runner.unrun,
			runner.plan_count);
		exit(EXIT_FAILURE);
	}
}
END_TEST()

FN_SETUP(close_runner)
{
	sqfs_runner_fini(&runner);
}
END_SETUP()
