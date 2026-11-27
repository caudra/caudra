#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <tree_sitter/api.h>

#define MAX_INSERTED 64

const TSLanguage *GRAMMAR_FN(void);

static TSParser *parser;
static volatile uintptr_t sink;

int LLVMFuzzerInitialize(int *argc, char ***argv) {
  (void)argc;
  (void)argv;
  const TSLanguage *language = GRAMMAR_FN();
  parser = ts_parser_new();
  if (!ts_parser_set_language(parser, language)) {
    fprintf(stderr, "grammar-fuzz: unsupported ABI %u, runtime accepts %u..%u\n",
            ts_language_abi_version(language),
            TREE_SITTER_MIN_COMPATIBLE_LANGUAGE_VERSION,
            TREE_SITTER_LANGUAGE_VERSION);
    abort();
  }
  return 0;
}

static TSPoint point_at(const char *text, size_t offset) {
  TSPoint point = {0, 0};
  for (size_t index = 0; index < offset; index++) {
    if (text[index] == '\n') {
      point.row++;
      point.column = 0;
    } else {
      point.column++;
    }
  }
  return point;
}

static void walk(TSTree *tree, size_t length) {
  TSTreeCursor cursor = ts_tree_cursor_new(ts_tree_root_node(tree));
  for (;;) {
    TSNode node = ts_tree_cursor_current_node(&cursor);
    uint32_t start = ts_node_start_byte(node), end = ts_node_end_byte(node);
    if (start > end || end > length) abort();
    sink ^= (uintptr_t)ts_node_type(node) ^ ts_node_symbol(node) ^
            (uintptr_t)ts_tree_cursor_current_field_name(&cursor) ^
            ts_node_is_missing(node) ^ ts_node_has_error(node);
    if (ts_tree_cursor_goto_first_child(&cursor)) continue;
    while (!ts_tree_cursor_goto_next_sibling(&cursor)) {
      if (!ts_tree_cursor_goto_parent(&cursor)) {
        ts_tree_cursor_delete(&cursor);
        return;
      }
    }
  }
}

int LLVMFuzzerTestOneInput(const uint8_t *data, size_t size) {
  const char *text = (const char *)data;
  TSTree *tree = ts_parser_parse_string(parser, NULL, text, size);
  walk(tree, size);

  uint64_t mix = 0;
  size_t tail = size < sizeof mix ? size : sizeof mix;
  memcpy(&mix, data + size - tail, tail);
  size_t start = mix % (size + 1);
  size_t old_end = start + (mix >> 16) % (size - start + 1);
  size_t source = (mix >> 32) % (size + 1);
  size_t inserted = (mix >> 48) % (MAX_INSERTED + 1);
  if (inserted > size - source) inserted = size - source;

  size_t edited_size = start + inserted + (size - old_end);
  char *edited_text = malloc(edited_size + 1);
  memcpy(edited_text, text, start);
  memcpy(edited_text + start, text + source, inserted);
  memcpy(edited_text + start + inserted, text + old_end, size - old_end);

  TSInputEdit edit = {
      .start_byte = start,
      .old_end_byte = old_end,
      .new_end_byte = start + inserted,
      .start_point = point_at(text, start),
      .old_end_point = point_at(text, old_end),
      .new_end_point = point_at(edited_text, start + inserted),
  };
  TSTree *edited = ts_tree_copy(tree);
  ts_tree_edit(edited, &edit);
  TSTree *reparsed = ts_parser_parse_string(parser, edited, edited_text, edited_size);
  walk(reparsed, edited_size);

  uint32_t range_count = 0;
  TSRange *ranges = ts_tree_get_changed_ranges(edited, reparsed, &range_count);
  free(ranges);
  ts_tree_delete(reparsed);
  ts_tree_delete(edited);
  ts_tree_delete(tree);
  free(edited_text);
  return 0;
}
