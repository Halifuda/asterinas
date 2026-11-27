# SPDX-License-Identifier: MPL-2.0

# The corpus driver is included by matrix_batch.c, not linked on its own.
C_OBJS_FILTER := zero_corpus_impl

include ../common/Makefile

all: $(OBJ_OUTPUT_DIR)/matrix_cases.tsv

$(OBJ_OUTPUT_DIR)/matrix_cases.tsv: matrix_cases.tsv | $(OBJ_OUTPUT_DIR)
	@cp $< $@
	@echo "CP <= $@"
