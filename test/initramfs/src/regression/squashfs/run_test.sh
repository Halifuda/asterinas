#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

status=0

# Slice-one fragment matrix.  It prints SKIP and exits 0 when none of its
# images is attached, so a slice-zero boot runs exactly as before.
if [ -f matrix_cases_frag.tsv ]; then
	./matrix_batch_frag || status=1
fi

# Slice-two and slice-2.5 matrices behave the same way: SKIP when their
# images are absent, so older boots are unaffected.
if [ -f matrix_cases_two.tsv ]; then
	./matrix_batch_two || status=1
fi

if [ -f matrix_cases_twofive.tsv ]; then
	./matrix_batch_twofive || status=1
fi

if [ -f matrix_cases_three.tsv ]; then
	./matrix_batch_three || status=1
fi

# Slice-four (xattr) behaves the same way: SKIP when its images are absent.
if [ -f matrix_cases_four.tsv ]; then
	./matrix_batch_four || status=1
fi

# Slice-six (concurrency) behaves the same way: SKIP when its images are
# absent.  C-06 is ktest-only and does not appear in this table.
if [ -f matrix_cases_six.tsv ]; then
	./matrix_batch_six || status=1
fi

# Slice-seven (malformed images) behaves the same way: SKIP when its images
# are absent.
if [ -f matrix_cases_seven.tsv ]; then
	./matrix_batch_seven || status=1
fi

if [ -f matrix_cases.tsv ]; then
	./matrix_batch || status=1
elif [ -f matrix_cases_frag.tsv ] || [ -f matrix_cases_two.tsv ] || \
	[ -f matrix_cases_twofive.tsv ] || [ -f matrix_cases_three.tsv ] || \
	[ -f matrix_cases_four.tsv ] || [ -f matrix_cases_six.tsv ] || \
	[ -f matrix_cases_seven.tsv ]; then
	# A later slice's boot only carries its own table.
	:
else
	./mount_smoke || status=1
fi

exit $status
