#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

# Runs the two squashfs binaries. common/test.h prints one summary line per
# test function to stderr; this script adds them up and prints the single
# machine-readable RESULT line. SKIP is printed only when neither binary ran
# any assertion, which is the no-image-attached case.

set -u

cd "$(dirname "$0")" || exit 1

status=0
pass=0
fail=0

for binary in sqfs_read sqfs_malformed
do
	if [ ! -x "./${binary}" ]; then
		echo "squashfs: missing binary ${binary}" >&2
		status=1
		continue
	fi
	log="/tmp/sqfs-${binary}.log"
	./"${binary}" >"$log" 2>&1 || status=1
	cat "$log"
	# One summary line per test function: "... summary: P passed, F failed".
	passed=$(sed -n 's/.*summary: \([0-9][0-9]*\) tests passed, [0-9][0-9]* tests failed.*/\1/p' "$log")
	failed=$(sed -n 's/.*summary: [0-9][0-9]* tests passed, \([0-9][0-9]*\) tests failed.*/\1/p' "$log")
	for count in $passed; do
		pass=$((pass + count))
	done
	for count in $failed; do
		fail=$((fail + count))
	done
done

# The trailing space terminates the fail field for the CI grep, which anchors
# on "fail=0 " so that a later field cannot make a failure look like a pass.
printf 'SQUASHFS RESULT pass=%d fail=%d \n' "$pass" "$fail"

if [ "$pass" -eq 0 ] && [ "$fail" -eq 0 ]; then
	if [ "$status" -eq 0 ]; then
		echo 'SKIP no squashfs image attached'
		exit 0
	fi
	echo 'squashfs: a binary aborted before running any assertion' >&2
	exit 1
fi

[ "$fail" -eq 0 ] || status=1
exit "$status"
