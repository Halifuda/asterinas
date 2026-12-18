# SPDX-License-Identifier: MPL-2.0

# The two test binaries are statically linked so the initramfs stays
# self-contained; the malformed binary reads concurrently and needs pthreads.
EXTRA_C_FLAGS := -static -lpthread

include ../../common/Makefile

# The runtime manifest names the seven attached images; each binary reads it
# from its working directory.
$(OBJ_OUTPUT_DIR)/images.sha256: images.sha256 | $(OBJ_OUTPUT_DIR)
	@cp $< $@
	@echo "CP <= $@"

all: $(OBJ_OUTPUT_DIR)/images.sha256
