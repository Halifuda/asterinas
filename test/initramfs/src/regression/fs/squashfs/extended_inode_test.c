// SPDX-License-Identifier: MPL-2.0

/*
 * extended_inode group entry point. The shared skeleton lives in sqfs_group.h;
 * this is the only translation unit that includes test.h and expands it.
 */

#define _GNU_SOURCE

#include <stdio.h>
#include <stdlib.h>

#include "../../common/test.h"
#include "sqfs_common.h"
#include "sqfs_group.h"

#define CASES_PATH "cases_extended_inode.tsv"
#define EXPECT_PATH "expect_extended_inode.tsv"
#define MANIFEST_PATH "images.sha256"
#define MOUNT_POINT "/test/squashfs"

SQFS_GROUP_DEFINE(extended_inode, CASES_PATH, EXPECT_PATH, MANIFEST_PATH,
		  MOUNT_POINT)
