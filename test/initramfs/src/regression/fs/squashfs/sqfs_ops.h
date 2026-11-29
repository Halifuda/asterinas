// SPDX-License-Identifier: MPL-2.0

#ifndef SQFS_OPS_H
#define SQFS_OPS_H

#include <stddef.h>

/*
 * One op runs against a mounted image and records key/value observations.
 * The expected values live in expect_<group>.tsv; nothing here prints.
 *
 * Up to SQFS_MAX_ENTS directory entries are stored whole, three observations
 * per entry (name, type, inode). Larger directories such as /bigdir (2502
 * entries, T-13) are streamed instead: readdir, readdir_small and seekdir
 * emit a canonical SHA-256 of the listing rather than per-entry observations.
 */

#define SQFS_MAX_ENTS 512
#define SQFS_OBS_MAX (3 * SQFS_MAX_ENTS + 32)
#define SQFS_OBS_KEY_LEN 64
#define SQFS_OBS_VALUE_LEN 512
#define SQFS_MAX_NAME 257
#define SQFS_OPS_PATH_LEN 512
#define SQFS_OP_LEN 256

/* Return codes of sqfs_ops_run(). */
#define SQFS_OPS_OK 0
#define SQFS_OPS_FAILED 1
#define SQFS_OPS_UNKNOWN (-1)
#define SQFS_OPS_BAD_ARITY (-2)

struct sqfs_obs {
	char key[SQFS_OBS_KEY_LEN];
	char value[SQFS_OBS_VALUE_LEN];
};

struct sqfs_ent {
	char name[SQFS_MAX_NAME];
	unsigned char type;
	unsigned long long ino;
	long long d_off;
};

struct sqfs_obs_set {
	struct sqfs_obs items[SQFS_OBS_MAX];
	size_t count;
	struct sqfs_ent ents[SQFS_MAX_ENTS];
	size_t ent_count;
	char dir_path[SQFS_OPS_PATH_LEN];
	int overflow;
};

void sqfs_obs_reset(struct sqfs_obs_set *obs);
int sqfs_obs_add(struct sqfs_obs_set *obs, const char *key, const char *fmt,
		 ...);
const char *sqfs_obs_get(const struct sqfs_obs_set *obs, const char *key);

/*
 * Executes op[:arg[:arg...]] against mount. SQFS_OPS_UNKNOWN and
 * SQFS_OPS_BAD_ARITY are table errors and must be reported as fatal by the
 * caller; SQFS_OPS_FAILED is an internal failure for one case; SQFS_OPS_OK
 * means the observations above are ready to be compared.
 */
int sqfs_ops_run(const char *mount, const char *op, struct sqfs_obs_set *obs);

#endif
