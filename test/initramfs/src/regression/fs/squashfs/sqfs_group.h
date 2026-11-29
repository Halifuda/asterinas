// SPDX-License-Identifier: MPL-2.0

#ifndef SQFS_GROUP_H
#define SQFS_GROUP_H

#ifndef TEST_H
#error "include ../../common/test.h before sqfs_group.h"
#endif

#include <stdio.h>
#include <stdlib.h>

#include "sqfs_common.h"

/*
 * Defines one group translation unit: table setup, device scan, the case loop,
 * the group RESULT line, and cleanup. This header never includes test.h and
 * never defines FN_*; only the group TU expands the macro, so main and the
 * test.h constructors stay in that TU. Call it once per *_test.c, after
 * including test.h and sqfs_common.h. The group name must match the table
 * stems (cases_<group>.tsv, expect_<group>.tsv) and the run_test.sh loop.
 */
#define SQFS_GROUP_DEFINE(group, cases_path, expect_path, manifest_path,        \
			  mount_point)                                          \
	static struct sqfs_runner sqfs_##group##_runner;                        \
                                                                                \
	FN_SETUP(group##_open_tables)                                           \
	{                                                                       \
		CHECK(sqfs_runner_init(&sqfs_##group##_runner, cases_path,      \
				       expect_path, manifest_path,              \
				       mount_point));                           \
		CHECK(sqfs_runner_scan_devices(&sqfs_##group##_runner));        \
	}                                                                       \
	END_SETUP()                                                             \
                                                                                \
	FN_TEST(group##_cases)                                                  \
	{                                                                       \
		size_t i;                                                       \
                                                                                \
		for (i = 0; i < sqfs_##group##_runner.plan_count; i++) {        \
			struct sqfs_case *case_row =                            \
				sqfs_##group##_runner.plan[i];                  \
			int rc;                                                 \
                                                                                \
			if (case_row->device == NULL) {                         \
				printf("UNRUN %s image-not-attached\n",         \
				       case_row->id);                           \
				sqfs_##group##_runner.unrun++;                  \
				fflush(stdout);                                 \
				continue;                                       \
			}                                                       \
                                                                                \
			rc = TEST_RES(sqfs_run_case(&sqfs_##group##_runner,     \
						    case_row),                  \
				      _ret == 0);                               \
			if (rc == 0) {                                          \
				printf("PASS %s\n", case_row->id);              \
				sqfs_##group##_runner.pass++;                   \
			} else {                                                \
				printf("FAIL %s %s\n", case_row->id,            \
				       sqfs_case_detail(                        \
					       &sqfs_##group##_runner));        \
				sqfs_##group##_runner.fail++;                   \
			}                                                       \
			fflush(stdout);                                         \
		}                                                               \
                                                                                \
		printf("SQUASHFS RESULT group=" #group                          \
		       " pass=%zu fail=%zu unrun=%zu\n",                        \
		       sqfs_##group##_runner.pass, sqfs_##group##_runner.fail,  \
		       sqfs_##group##_runner.unrun);                            \
		fflush(stdout);                                                 \
                                                                                \
		if (sqfs_##group##_runner.pass + sqfs_##group##_runner.fail +   \
			    sqfs_##group##_runner.unrun !=                      \
		    sqfs_##group##_runner.plan_count) {                         \
			fprintf(stderr,                                         \
				"squashfs: counted %zu cases, table has %zu\n", \
				sqfs_##group##_runner.pass +                    \
					sqfs_##group##_runner.fail +            \
					sqfs_##group##_runner.unrun,            \
				sqfs_##group##_runner.plan_count);              \
			exit(EXIT_FAILURE);                                     \
		}                                                               \
	}                                                                       \
	END_TEST()                                                              \
                                                                                \
	FN_SETUP(group##_close_runner)                                          \
	{                                                                       \
		sqfs_runner_fini(&sqfs_##group##_runner);                       \
	}                                                                       \
	END_SETUP()

#endif
