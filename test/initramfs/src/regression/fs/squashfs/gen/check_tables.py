#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Check the squashfs case and expectation tables against each other.

Usage: python3 -I -B check_tables.py

The checks are mechanical: case identifiers are unique, every semantic row
exists in facts/behavior-*.md, every image is in images.sha256, every case has
at least one expectation, every mount_errno case has a mount_errno.errno
expectation, each group's expectation table fits SQFS_MAX_EXPECTS, every
expectation names a known case and one of the three relations sqfs_common.c
implements (review MF5), and every key is one the op for that case emits.
"""

import glob
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
PACKAGE = os.path.dirname(HERE)

# Upper bound of each behavior table's row numbers, from facts/coverage.md.
ROW_MAX = {"Z": 46, "F": 16, "T": 21, "N": 18, "P": 9, "E": 30, "C": 7,
           "M": 21}

# op word -> number of colon-separated parts (a tuple allows both forms).
OPS = {
    "mount_smoke": 1,
    "erofs": 1,
    "stat": 2,
    "statfs": 2,
    "readdir": 2,
    "readdir_dot": 2,
    "readdir_ino": 2,
    "readdir_small": 2,
    "lookup": 2,
    "lookup_errno": 3,
    "name_too_long": 1,
    "mount_errno": (1, 2),
    "pread": 4,
    "read": 2,
    "read_errno": (2, 3),
    "seekdir": (3, 4),
    "read_empty": 2,
    "frag_smoke": (2, 3, 4, 5),
    "frag_read": (2, 3, 4, 5),
    "frag_tail": 4,
    "stat_errno": 3,
    "pread_errno": (3, 5),
    "stat_nofollow": 2,
    "readlink": (3, 4),
    "readlink_errno": (2, 3, 4, 5, 6, 7, 8, 9),
    "lookup_nofollow": 2,
    "mmap_tail": 4,
    "list": 4,
    "get": 5,
    "set": 5,
    "remove": 4,
    "names": 2,
    "special_read": 2,
    "pread_errno_at": 4,
    "readdir_errno": 4,
    "concurrency": (3, 4, 6),
    "bad": 7,
}

# op word -> regular expression for an eq key emitted by sqfs_ops.c.
KEY_RE = {
    "mount_smoke":
    r"mount_smoke\.(errno|stat_root|statfs_root|readdir_root|read_root_file)",
    "erofs": r"erofs\.(open_for_write|create|mkdir|unlink|rename|truncate)",
    "stat":
    r"stat\.(errno|ino|mode|size|nlink|blocks|rdev|uid|gid|atime|mtime|ctime|"
    r"atime_nsec|mtime_nsec|ctime_nsec)",
    "stat_nofollow":
    r"stat\.(errno|ino|mode|size|nlink|blocks|rdev|uid|gid|atime|mtime|ctime|"
    r"atime_nsec|mtime_nsec|ctime_nsec)",
    "statfs":
    r"statfs\.(errno|f_type|f_bsize|f_blocks|f_bfree|f_bavail|f_files|"
    r"f_ffree|f_namelen)",
    "readdir":
    r"(readdir\.errno|readdir\.sha256|entries|"
    r"ent\d+\.(name|type|ino))",
    "readdir_dot":
    r"(readdir_dot\.errno|entries|ent\d+\.(name|type|ino))",
    "readdir_ino":
    r"(readdir_ino\.errno|readdir_ino\.entries|entries|ent\d+\.(name|ino))",
    "readdir_small":
    r"(readdir_small\.errno|readdir_small\.sha256|"
    r"readdir_small\.d_off_increasing|entries|sequence_eq|eof|d_off)",
    "lookup": r"lookup\.(errno|is_reg|stat)",
    "lookup_errno": r"lookup_errno\.errno",
    "name_too_long": r"name_too_long\.errno",
    "mount_errno": r"mount_errno\.errno",
    "pread": r"pread\.(errno|size|sha256)",
    "read": r"read\.(errno|size|sha256)",
    "read_errno": r"read\.errno",
    "seekdir":
    r"seekdir\.(errno|entries|eof|sha256|first_name|first_ino|first_type|"
    r"last_name|last_ino|last_type)",
    "read_empty": r"read_empty\.(errno|size|sha256|st_size|st_blocks)",
    "frag_smoke":
    r"(frag\.smoke\.(errno|root\.(mode|size|nlink|entries))|"
    r"frag\.read\.\d+\.(size|sha256))",
    "frag_read": r"frag\.read\.\d+\.(size|sha256)",
    "frag_tail": r"frag\.tail\.(errno|size|sha256)",
    "stat_errno": r"stat\.errno",
    "pread_errno": r"pread\.errno",
    "readlink": r"readlink\.(errno|len|sha256|target)",
    "readlink_errno": r"readlink\.\d+\.errno",
    "lookup_nofollow": r"lookup\.(errno|is_link|mode)",
    "mmap_tail": r"mmap\.(errno|file_size|len|sha256|tail_zero)",
    "list": r"listxattr\.(errno|total|sha256|ent\d+)",
    "get": r"xattr\.(errno|size|sha256)",
    "set": r"xattr\.errno",
    "remove": r"xattr\.errno",
    "names": r"names\.(errno|count|ent\d+)",
    "special_read":
    r"special\.(errno|open|read1|read2|read3)",
    "pread_errno_at": r"pread\.errno",
    "readdir_errno":
    r"(readdir_errno\.errno|entries|ent\d+\.name)",
    "concurrency":
    r"concurrency\.(errno|ok|size|sha256|probe_one|probe_cross|probe_eof|"
    r"count|names_sha256|item\d+\.(sha256|size)|read\d+\.(sha256|size)|"
    r"seek\d+\.count|range\d+\.sha256|full_(sha256|size))",
    "bad": r"bad\.(errno|eio_threads|retry_errno|good\.(sha256|size))",
}

# The three relations sqfs_common.c implements; review MF5 narrowed the
# checker to these so the checker and the runtime share one vocabulary.
REL_NAMES = {"dirent_ino_eq_stat", "dot_ino_eq_root_stat", "d_off_increasing"}
REL_KEY = {
    "dirent_ino_eq_stat": re.compile(r"ent\d+\.ino$"),
    "dot_ino_eq_root_stat": re.compile(r"ent0\.ino$"),
    "d_off_increasing": re.compile(r"d_off$"),
}
BASIS = {"contract", "measurement", "cross-image"}
SUCCESS_OPS = {"mount_smoke", "stat", "statfs", "readdir", "readdir_dot",
               "readdir_ino", "readdir_small", "lookup", "pread", "read",
               "seekdir", "read_empty", "frag_smoke", "frag_read",
               "frag_tail", "lookup_nofollow",
               "mmap_tail", "names", "concurrency"}
ERRNOS = {"0", "EPERM", "ENOENT", "EIO", "EACCES", "EEXIST", "ENOTDIR",
          "EINVAL", "ENAMETOOLONG", "ENOTEMPTY", "EROFS", "ENXIO",
          "EOVERFLOW", "EILSEQ", "ERANGE", "ENODATA", "EOPNOTSUPP"}

SHA256_RE = re.compile(r"[0-9a-f]{64}$")
ROW_RE = re.compile(r"([A-Z]+)-(\d+)$")


def read_tsv(path):
    """Returns the data rows of a tab-separated file."""
    rows = []
    with open(path, "r", encoding="utf-8") as handle:
        for line in handle:
            line = line.rstrip("\n")
            if not line or line.startswith("#"):
                continue
            rows.append(line.split("\t"))
    return rows


def read_manifest(path):
    """Returns the image names in images.sha256."""
    names = []
    with open(path, "r", encoding="ascii") as handle:
        for line in handle:
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            fields = line.split()
            if len(fields) != 3 or not SHA256_RE.fullmatch(fields[0]):
                raise SystemExit("bad manifest line: %r" % line)
            if not fields[1].isdigit() or int(fields[1]) <= 0:
                raise SystemExit("bad manifest size: %r" % line)
            names.append(fields[2])
    return names


def read_expect_limit(path):
    """Returns SQFS_MAX_EXPECTS from sqfs_common.h."""
    with open(path, "r", encoding="utf-8") as handle:
        for line in handle:
            match = re.match(r"^\s*#define\s+SQFS_MAX_EXPECTS\s+(\d+)", line)
            if match is not None:
                return int(match.group(1))
    raise SystemExit("cannot find SQFS_MAX_EXPECTS in %s" % path)


def arity_ok(word, nparts):
    """Returns True when nparts matches the op's declared arity."""
    arity = OPS[word]
    if isinstance(arity, tuple):
        return nparts in arity
    return nparts == arity


def main():
    problems = []
    cases = []
    for path in sorted(glob.glob(os.path.join(PACKAGE, "cases_*.tsv"))):
        for row in read_tsv(path):
            if len(row) != 8:
                problems.append("%s: expected 8 columns, got %d" %
                                (os.path.basename(path), len(row)))
                continue
            cases.append(row)

    expect_limit = read_expect_limit(os.path.join(PACKAGE, "sqfs_common.h"))
    expects = []
    expect_counts = {}
    for path in sorted(glob.glob(os.path.join(PACKAGE, "expect_*.tsv"))):
        group = os.path.basename(path)[len("expect_"):-len(".tsv")]
        rows = read_tsv(path)
        expect_counts[group] = expect_counts.get(group, 0) + len(rows)
        for row in rows:
            if len(row) < 4:
                problems.append("%s: expected at least 4 columns, got %d" %
                                (os.path.basename(path), len(row)))
                continue
            expects.append(row)

    manifest = read_manifest(os.path.join(PACKAGE, "images.sha256"))
    ci_images = []
    ci_path = os.path.join(HERE, "ci-images.txt")
    with open(ci_path, "r", encoding="ascii") as handle:
        for line in handle:
            line = line.strip()
            if line and not line.startswith("#"):
                ci_images.append(line)

    if not cases:
        problems.append("no cases found")
    if not expects:
        problems.append("no expectations found")

    # R2: each group's expectation table must fit in SQFS_MAX_EXPECTS.
    for group, count in sorted(expect_counts.items()):
        if count > expect_limit:
            problems.append("%s: %d expectation rows exceeds "
                            "SQFS_MAX_EXPECTS=%d" %
                            (group, count, expect_limit))

    ids = [row[0] for row in cases]
    duplicates = sorted({name for name in ids if ids.count(name) > 1})
    if duplicates:
        problems.append("duplicate case ids: %r" % duplicates)

    by_id = {}
    mount_errno_cases = set()
    for row in cases:
        case_id, rows, image, op, expected_errno, result, anchor, basis = row
        by_id[case_id] = row

        if not rows:
            problems.append("%s: empty rows column" % case_id)
        for token in rows.split(","):
            match = ROW_RE.fullmatch(token)
            if match is None:
                problems.append("%s: bad semantic row %r" % (case_id, token))
                continue
            prefix, number = match.group(1), int(match.group(2))
            if prefix not in ROW_MAX or not 1 <= number <= ROW_MAX[prefix]:
                problems.append("%s: unknown semantic row %r" %
                                (case_id, token))

        if image not in manifest:
            problems.append("%s: image %r is not in images.sha256" %
                            (case_id, image))

        parts = op.split(":")
        word = parts[0]
        if word not in OPS:
            problems.append("%s: unknown op %r" % (case_id, word))
        elif not arity_ok(word, len(parts)):
            problems.append("%s: op %r has %d parts, expected %r" %
                            (case_id, word, len(parts), OPS[word]))

        if expected_errno not in ERRNOS:
            problems.append("%s: unknown errno %r" %
                            (case_id, expected_errno))
        if word in SUCCESS_OPS and expected_errno != "0":
            problems.append("%s: %s should expect errno 0" %
                            (case_id, word))
        if word == "erofs" and expected_errno != "EROFS":
            problems.append("%s: erofs should expect EROFS" % case_id)
        if word == "lookup_errno" and parts[-1] != expected_errno:
            problems.append("%s: op suffix %r != errno %r" %
                            (case_id, parts[-1], expected_errno))
        if word == "name_too_long" and expected_errno != "ENAMETOOLONG":
            problems.append("%s: name_too_long should expect ENAMETOOLONG" %
                            case_id)
        if word == "mount_errno":
            mount_errno_cases.add(case_id)
            if expected_errno == "0":
                problems.append("%s: mount_errno needs a failing errno" %
                                case_id)
            if len(parts) == 2 and parts[1] != expected_errno:
                problems.append("%s: mount_errno arg %r != errno %r" %
                                (case_id, parts[1], expected_errno))
        if word in ("stat_errno", "pread_errno"):
            if expected_errno == "0":
                problems.append("%s: %s needs a failing errno" %
                                (case_id, word))
            if parts[-1] != expected_errno:
                problems.append("%s: op suffix %r != errno %r" %
                                (case_id, parts[-1], expected_errno))
        if word == "readlink":
            if len(parts) == 3 and expected_errno != "0":
                problems.append("%s: readlink without an errno arg needs "
                                "errno 0" % case_id)
            if len(parts) == 4:
                if expected_errno == "0":
                    problems.append("%s: readlink errno arg needs a failing "
                                    "errno" % case_id)
                if parts[3] != expected_errno:
                    problems.append("%s: readlink arg %r != errno %r" %
                                    (case_id, parts[3], expected_errno))
        if word == "readlink_errno" and expected_errno == "0":
            problems.append("%s: readlink_errno needs a failing errno" %
                            case_id)

        if not result or not anchor or not basis:
            problems.append("%s: empty result, anchor or basis" % case_id)
        if basis not in BASIS:
            problems.append("%s: unknown basis %r" % (case_id, basis))

    covered = set()
    observed_errnos = {}
    mount_errno_rows = set()
    readlink_errno_rows = {}
    for row in expects:
        case_id, key, cmp_value, value = row[0], row[1], row[2], row[3]
        covered.add(case_id)
        if case_id not in by_id:
            problems.append("expectation names unknown case %r" % case_id)
            continue
        word = by_id[case_id][3].split(":")[0]
        if cmp_value not in ("eq", "rel"):
            problems.append("%s: unknown cmp %r for %s" %
                            (case_id, cmp_value, key))
            continue
        if cmp_value == "eq":
            if key == "mount_errno.errno":
                mount_errno_rows.add(case_id)
            if word == "readlink_errno":
                readlink_errno_rows.setdefault(case_id, []).append(value)
            if (key.endswith(".errno") or word == "erofs") and \
                    word != "readlink_errno":
                observed_errnos.setdefault(case_id, []).append((key, value))
            if word not in KEY_RE:
                problems.append("%s: no key rule for op %r" %
                                (case_id, word))
            elif re.fullmatch(KEY_RE[word], key) is None:
                problems.append("%s: key %r is not emitted by %s" %
                                (case_id, key, word))
        else:
            if value not in REL_NAMES:
                problems.append("%s: unknown relation %r" %
                                (case_id, value))
            elif REL_KEY[value].fullmatch(key) is None:
                problems.append("%s: key %r does not fit relation %r" %
                                (case_id, key, value))

    # S1: expected_errno and the errno observations in expect_*.tsv must agree.
    for case_id, pairs in observed_errnos.items():
        expected = by_id[case_id][4]
        for key, value in pairs:
            if value != expected:
                problems.append("%s: %s=%r but expected_errno=%r" %
                                (case_id, key, value, expected))

    # Multi-path readlink_errno: the case's errno is the row's failure class;
    # at least one path must report it (the other paths may still succeed).
    for case_id, values in readlink_errno_rows.items():
        expected = by_id[case_id][4]
        if expected not in values:
            problems.append("%s: readlink_errno has no path with %s" %
                            (case_id, expected))

    # R1: every mount_errno case must carry a mount_errno.errno expectation.
    for case_id in sorted(mount_errno_cases):
        if case_id not in mount_errno_rows:
            problems.append("%s: mount_errno case lacks "
                            "mount_errno.errno expectation" % case_id)

    for case_id in ids:
        if case_id not in covered:
            problems.append("%s: no expectation rows" % case_id)

    for name in ci_images:
        if name not in manifest:
            problems.append("CI image %r is not in images.sha256" % name)
        if not any(row[2] == name for row in cases):
            problems.append("CI image %r has no cases" % name)

    if problems:
        for problem in problems:
            print("FAIL: " + problem)
        return 1
    print("OK: %d cases, %d expectation rows, %d image(s), %d CI image(s)" %
          (len(cases), len(expects), len(manifest), len(ci_images)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
