#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

# Group orchestrator. Each group binary writes PASS/FAIL/UNRUN lines and one
# SQUASHFS RESULT group=... line to stdout; this script totals them and prints
# the single total line. SKIP is printed only here, and only when no image was
# attached and no group binary failed on its own.

set -u

cd "$(dirname "$0")" || exit 1

status=0
pass=0
fail=0
unrun=0
rows=0

for group in mount_metadata fragment extended_inode sparse xattr malformed concurrency
do
	binary="./${group}_test"
	table="cases_${group}.tsv"

	if [ ! -x "$binary" ] && [ ! -f "$table" ]; then
		continue
	fi
	if [ ! -x "$binary" ] || [ ! -f "$table" ]; then
		echo "squashfs: incomplete group directory: $group" >&2
		status=1
		continue
	fi
	log="/tmp/sqfs-${group}.log"
	./"${group}_test" >"$log" 2>&1 || status=1
	# The log is copied after the run so the RESULT line and the total line
	# stay in order; group output is therefore not live.
	cat "$log"
	pass=$((pass + $(grep -c '^PASS ' "$log" || true)))
	fail=$((fail + $(grep -c '^FAIL ' "$log" || true)))
	unrun=$((unrun + $(grep -c '^UNRUN ' "$log" || true)))
	rows=$((rows + $(grep -c -v -e '^#' -e '^$' "cases_${group}.tsv" || true)))
done

if [ "$pass" -eq 0 ] && [ "$fail" -eq 0 ]; then
	printf 'SQUASHFS RESULT pass=0 fail=0 unrun=%d\n' "$unrun"
	if [ "$status" -eq 0 ]; then
		echo 'SKIP no squashfs image attached'
		exit 0
	fi
	echo 'squashfs: a group failed or a group directory is incomplete' >&2
	exit 1
fi

printf 'SQUASHFS RESULT pass=%d fail=%d unrun=%d\n' "$pass" "$fail" "$unrun"
[ "$fail" -eq 0 ] || status=1
if [ "$rows" -ne 0 ] && [ $((pass + fail + unrun)) -ne "$rows" ]; then
	echo "squashfs: counted $((pass + fail + unrun)) cases, tables have $rows" >&2
	status=1
fi
exit "$status"
