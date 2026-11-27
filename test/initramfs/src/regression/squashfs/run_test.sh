#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

status=0

# Slice-one fragment matrix.  It prints SKIP and exits 0 when none of its
# images is attached, so a slice-zero boot runs exactly as before.
if [ -f matrix_cases_frag.tsv ]; then
	./matrix_batch_frag || status=1
fi

if [ -f matrix_cases.tsv ]; then
	./matrix_batch || status=1
else
	[ -f matrix_cases_frag.tsv ] || ./mount_smoke || status=1
fi

exit $status
