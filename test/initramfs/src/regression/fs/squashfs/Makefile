# SPDX-License-Identifier: MPL-2.0

# The group binaries are statically linked so the initramfs stays
# self-contained; the concurrency group needs pthreads.
EXTRA_C_FLAGS := -static -lpthread

# Shared code is linked into each group binary, not built as an executable.
C_OBJS_FILTER := sqfs_common sqfs_ops sqfs_sha256

include ../../common/Makefile

SQFS_SHARED_OBJS := $(OBJ_OUTPUT_DIR)/sqfs_common.o \
	$(OBJ_OUTPUT_DIR)/sqfs_ops.o \
	$(OBJ_OUTPUT_DIR)/sqfs_sha256.o

# Every *_test.c is a group binary and every cases_*/expect_*.tsv is a runtime
# input; the wildcards keep adding a group to a one-line change.
SQFS_GROUP_TESTS := \
	$(addprefix $(OBJ_OUTPUT_DIR)/,$(patsubst %.c,%,$(wildcard *_test.c)))
SQFS_TABLES := $(wildcard cases_*.tsv) $(wildcard expect_*.tsv)

# Listing the group binaries makes the link rule explicit; common/Makefile's
# earlier generic "%: %.c" pattern would otherwise win and link a group source
# without the shared objects.
all: $(SQFS_GROUP_TESTS) \
	$(addprefix $(OBJ_OUTPUT_DIR)/,$(SQFS_TABLES)) \
	$(OBJ_OUTPUT_DIR)/images.sha256

# common/Makefile compiles one source per binary. The shared objects and the
# group binaries that link them need rules of their own.
$(OBJ_OUTPUT_DIR)/%.o: %.c | $(OBJ_OUTPUT_DIR) $(DEP_OUTPUT_DIR)
	@$(CC) $(C_FLAGS) -c $< -o $@ \
		-MMD -MF $(DEP_OUTPUT_DIR)/$*.d
	@echo "CC <= $@"

$(SQFS_GROUP_TESTS): $(OBJ_OUTPUT_DIR)/%_test: %_test.c $(SQFS_SHARED_OBJS) \
		| $(OBJ_OUTPUT_DIR) $(DEP_OUTPUT_DIR)
	@$(CC) $(C_FLAGS) $< $(SQFS_SHARED_OBJS) -o $@ $(EXTRA_C_FLAGS) \
		-MMD -MF $(DEP_OUTPUT_DIR)/$(basename $(@F)).d
	@echo "CC <= $@"

$(OBJ_OUTPUT_DIR)/%.tsv: %.tsv | $(OBJ_OUTPUT_DIR)
	@cp $< $@
	@echo "CP <= $@"

$(OBJ_OUTPUT_DIR)/images.sha256: images.sha256 | $(OBJ_OUTPUT_DIR)
	@cp $< $@
	@echo "CP <= $@"
