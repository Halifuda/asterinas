// SPDX-License-Identifier: MPL-2.0

#ifndef SQFS_SHA256_H
#define SQFS_SHA256_H

#include <stddef.h>

#define SQFS_SHA256_HEX_LEN 65

void sqfs_sha256_hex(const void *data, size_t length,
		     char out[SQFS_SHA256_HEX_LEN]);

#endif
