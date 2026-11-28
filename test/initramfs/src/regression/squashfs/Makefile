# SPDX-License-Identifier: MPL-2.0

# The corpus drivers are included by the batch drivers, not linked on their own.
C_OBJS_FILTER := zero_corpus_impl squashfs_frag_driver two_corpus_driver \
	twofive_corpus_driver three_corpus_driver four_corpus_driver

include ../common/Makefile

all: $(OBJ_OUTPUT_DIR)/matrix_cases.tsv \
	$(OBJ_OUTPUT_DIR)/matrix_cases_frag.tsv \
	$(OBJ_OUTPUT_DIR)/matrix_cases_two.tsv \
	$(OBJ_OUTPUT_DIR)/matrix_cases_twofive.tsv \
	$(OBJ_OUTPUT_DIR)/matrix_cases_three.tsv \
	$(OBJ_OUTPUT_DIR)/matrix_cases_four.tsv

$(OBJ_OUTPUT_DIR)/matrix_cases.tsv: matrix_cases.tsv | $(OBJ_OUTPUT_DIR)
	@cp $< $@
	@echo "CP <= $@"

$(OBJ_OUTPUT_DIR)/matrix_cases_frag.tsv: matrix_cases_frag.tsv | $(OBJ_OUTPUT_DIR)
	@cp $< $@
	@echo "CP <= $@"

$(OBJ_OUTPUT_DIR)/matrix_cases_two.tsv: matrix_cases_two.tsv | $(OBJ_OUTPUT_DIR)
	@cp $< $@
	@echo "CP <= $@"

$(OBJ_OUTPUT_DIR)/matrix_cases_twofive.tsv: matrix_cases_twofive.tsv | $(OBJ_OUTPUT_DIR)
	@cp $< $@
	@echo "CP <= $@"

$(OBJ_OUTPUT_DIR)/matrix_cases_three.tsv: matrix_cases_three.tsv | $(OBJ_OUTPUT_DIR)
	@cp $< $@
	@echo "CP <= $@"

$(OBJ_OUTPUT_DIR)/matrix_cases_four.tsv: matrix_cases_four.tsv | $(OBJ_OUTPUT_DIR)
	@cp $< $@
	@echo "CP <= $@"
