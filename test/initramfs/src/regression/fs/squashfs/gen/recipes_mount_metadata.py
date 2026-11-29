#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Image recipes for the mount_metadata group.

gen_images.py adds the fixed options (noappend, all-root, one processor, the
frozen timestamps, the pseudo file and no progress); an entry here lists only
the per-image switches. Phase 2 builds the single gzip, fragment-free image.
"""

IMAGES = {
    "base_gzip_nofrag.sqfs": ["-comp", "gzip", "-no-fragments"],
}
