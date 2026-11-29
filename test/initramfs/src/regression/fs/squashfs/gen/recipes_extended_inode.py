#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Image recipes and input tree for the extended_inode group.

gen_images.py adds the fixed options (noappend, all-root, one processor, the
frozen timestamps, the pseudo file and no progress). prepare() writes the old
slice-2.5 special tree; post_build() derives the three bad25_* images from
twofive_basic.sqfs. -xattrs-add security.sqfs=1 makes mksquashfs write the
extended record forms 10-14 in twofive_ext.sqfs.
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))

LONG_TARGET = 4000
LONG_LINKS = 8
NON_UTF8_TARGET = b"/bin/raw-\xff\xfe\x80-1"

PSEUDO = """\
bd0 b 644 0 0 8 1
bd1 b 644 0 0 8 300
cd0 c 644 0 0 1 3
cd1 c 644 0 0 4095 1048575
fifo0 i 644 0 0 f
sock0 i 644 0 0 s
"""


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_mutate = _load("sqfs_mutate", os.path.join(HERE, "mutate.py"))


def prepare(tree):
    """Writes the special tree and its pseudo file."""
    src = os.path.join(tree, "special")
    os.makedirs(src, exist_ok=True)
    os.chmod(src, 0o755)

    path = os.path.join(src, "f_plain.txt")
    with open(path, "wb") as handle:
        handle.write(b"plain-file-bytes\n")
    os.chmod(path, 0o644)

    sub = os.path.join(src, "sub")
    os.makedirs(sub, exist_ok=True)
    os.chmod(sub, 0o755)

    os.symlink(b"t/plain/target", os.fsencode(os.path.join(src, "s_basic")))
    os.symlink(NON_UTF8_TARGET, os.fsencode(os.path.join(src, "s_nonutf8")))
    for index in range(LONG_LINKS):
        target = b"/s/" + bytes([0x30 + index]) + b"x" * (LONG_TARGET - 4)
        os.symlink(target, os.fsencode(os.path.join(src, "s_l%d" % index)))

    with open(os.path.join(tree, "special.pseudo"), "w",
              encoding="ascii") as handle:
        handle.write(PSEUDO)


IMAGES = {
    "twofive_basic.sqfs": {
        "source": "special",
        "pseudo": "special.pseudo",
        "options": ["-comp", "gzip", "-noI"],
    },
    "twofive_ext.sqfs": {
        "source": "special",
        "pseudo": "special.pseudo",
        "options": ["-comp", "gzip", "-noI",
                    "-xattrs-add", "security.sqfs=1"],
    },
    "bad25_symlink_too_long.sqfs": {"derived": True},
    "bad25_symlink_target_meta.sqfs": {"derived": True},
    "bad25_inode_meta_badgzip.sqfs": {"derived": True},
}


def post_build(out, names):
    """Derives the bad25_* images selected for this build."""
    selected = {name for name in names if IMAGES.get(name, {}).get("derived")}
    if not selected:
        return
    if _mutate.TWO_FIVE_BASE not in names:
        raise SystemExit("twofive base %s is not selected" %
                         _mutate.TWO_FIVE_BASE)
    _mutate.make_twofive_variants(out)
