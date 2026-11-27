# SPDX-License-Identifier: MPL-2.0

# The corpus drivers are included by the batch drivers, not linked on their own.
C_OBJS_FILTER := zero_corpus_impl squashfs_frag_driver

include ../common/Makefile

all: $(OBJ_OUTPUT_DIR)/matrix_cases.tsv $(OBJ_OUTPUT_DIR)/matrix_cases_frag.tsv

$(OBJ_OUTPUT_DIR)/matrix_cases.tsv: matrix_cases.tsv | $(OBJ_OUTPUT_DIR)
	@cp $< $@
	@echo "CP <= $@"

$(OBJ_OUTPUT_DIR)/matrix_cases_frag.tsv: matrix_cases_frag.tsv | $(OBJ_OUTPUT_DIR)
	@cp $< $@
	@echo "CP <= $@"
