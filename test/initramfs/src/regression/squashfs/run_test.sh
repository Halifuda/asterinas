#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

if [ -f matrix_cases.tsv ]; then
	./matrix_batch
else
	./mount_smoke
fi
