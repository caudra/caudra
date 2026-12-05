import { afterEach, expect, spyOn, test } from "bun:test"
import { ensureSyntaxTree, getIndentation, indentUnit, syntaxTree } from "@codemirror/language"
import { EditorState } from "@codemirror/state"

import { indentation } from "./indentation"
import { make } from "./make"

const PARSE_TIMEOUT_MS = 5_000
const PLAIN = "Document"
const TAB = "\t"
const TAB_SIZE = 4
const SAMPLE = [
  "# Build everything",
  "include config.mk",
  "-include $(DEPS)",
  "CC ?= gcc",
  "CFLAGS := -O2 \\",
  "\t-Wall",
  "OBJS = $(patsubst %.c,%.o,$(wildcard src/*.c))",
  "override export PATH += ${HOME}/bin",
  "ifeq ($(OS),Windows_NT)",
  "EXE := .exe",
  "else ifdef CROSS",
  "EXE ::= .elf",
  "endif",
  "define banner =",
  "echo \"$(1)\" $$x",
  "endef",
  ".PHONY: all clean",
  "all: app$(EXE) | build",
  "app%: $(OBJS)",
  "\t@echo \"linking $@ from $^\"",
  "\t-$(CC) -o $@ $^ && echo ok || exit 1 # done",
  "\tfor f in $$FILES; do \\",
  "\t  echo \"$${f}\"; done",
  "%.o: %.c ; $(CC) -c $< -o $@",
  "a b &: c",
  "\ttouch a b",
  "clean:: CFLAGS += -g",
  "vpath %.h include",
  "undefine CROSS",
].join("\n")

afterEach(() => {
  spyOn(console, "warn").mockRestore()
})

function parsed(doc: string): EditorState {
  const state = EditorState.create({ doc, extensions: make() })
  ensureSyntaxTree(state, doc.length, PARSE_TIMEOUT_MS)
  return state
}

function nodeAt(doc: string, needle: string): string {
  const at = doc.indexOf(needle)
  expect(at).toBeGreaterThanOrEqual(0)
  return syntaxTree(parsed(doc)).resolveInner(at, 1).name
}

test("every style names a highlighting tag", () => {
  const warn = spyOn(console, "warn")
  nodeAt(SAMPLE, "undefine")
  expect(warn).not.toHaveBeenCalled()
})

test.each<[string, string, string, string]>([
  ["a target", "all: app", "all", "variableName.function.definition"],
  ["a rule colon", "all: app", ":", "operator"],
  ["a prerequisite", "all: app", "app", PLAIN],
  ["a special target", ".PHONY: all", ".PHONY", "keyword"],
  ["a target named after a directive", "include: all", "include", "variableName.function.definition"],
  ["a double-colon rule", "clean:: tidy", "::", "operator"],
  ["a grouped target colon", "a b &: c", "&:", "operator"],
  ["a grouped target", "a b &: c", "b", "variableName.function.definition"],
  ["a pattern stem in a target", "%.o: %.c", "%", "variableName.special"],
  ["a pattern target suffix", "%.o: %.c", ".o", "variableName.function.definition"],
  ["a pattern stem in a prerequisite", "%.o: %.c", "%.c", "variableName.special"],
  ["an order-only bar", "all: app | build", "|", "operator"],
  ["a static pattern colon", "$(OBJS): %.o: %.c", ": %.c", "operator"],
  ["a target that is a reference", "$(OBJS): %.o: %.c", "OBJS", "variableName"],
  ["a comment after prerequisites", "all: app # the app", "the", "lineComment"],
  ["a recursive assignment", "CC = gcc", "CC", "variableName.definition"],
  ["the = operator", "CC = gcc", "=", "operator"],
  ["an assigned value", "CC = gcc", "gcc", PLAIN],
  ["the := operator", "CC := gcc", ":=", "operator"],
  ["the ::= operator", "CC ::= gcc", "::=", "operator"],
  ["the :::= operator", "CC :::= gcc", ":::=", "operator"],
  ["the += operator", "CC += gcc", "+=", "operator"],
  ["the ?= operator", "CC ?= gcc", "?=", "operator"],
  ["the != operator", "CC != which gcc", "!=", "operator"],
  ["an assignment without spaces", "CC:=gcc", "CC", "variableName.definition"],
  ["a colon in an assigned value", "URL = http://host", "host", PLAIN],
  ["a computed variable name", "$(PREFIX)_FLAGS = -g", "_FLAGS", "variableName.definition"],
  ["a target-specific variable", "debug: CFLAGS += -g", "CFLAGS", "variableName.definition"],
  ["a target-specific operator", "debug: CFLAGS += -g", "+=", "operator"],
  ["a target-specific export", "debug: export DEBUG = 1", "export", "keyword"],
  ["an include", "include config.mk", "include", "keyword"],
  ["an optional include", "-include $(DEPS)", "-include", "keyword"],
  ["an include path", "include config.mk", "config", PLAIN],
  ["an exported assignment", "export PATH := /bin", "PATH", "variableName.definition"],
  ["stacked qualifiers", "override export X = 1", "export", "keyword"],
  ["a variable after stacked qualifiers", "override export X = 1", "X", "variableName.definition"],
  ["an unexport", "unexport X", "unexport", "keyword"],
  ["a vpath", "vpath %.h include", "vpath", "keyword"],
  ["an undefine", "undefine X", "X", "variableName.definition"],
  ["an ifeq", "ifeq ($(A),b)\nendif", "ifeq", "controlKeyword"],
  ["an ifeq separator", "ifeq ($(A),b)\nendif", ",", "separator"],
  ["an ifeq reference", "ifeq ($(A),b)\nendif", "A", "variableName"],
  ["a quoted ifeq argument", "ifeq \"$(A)\" \"b\"\nendif", "\"b\"", "string"],
  ["an else with a conditional", "else ifdef X", "ifdef", "controlKeyword"],
  ["an else", "else ifdef X", "else", "controlKeyword"],
  ["an endif", "ifdef X\nendif", "endif", "controlKeyword"],
  ["a define", "define banner =\necho hi\nendef", "define", "keyword"],
  ["a defined name", "define banner =\necho hi\nendef", "banner", "variableName.definition"],
  ["a define body", "define banner =\necho: hi\nendef", "echo", PLAIN],
  ["a reference in a define body", "define banner =\necho $(1)\nendef", "1", "variableName"],
  ["an escaped dollar in a define body", "define banner =\necho $$x\nendef", "$$", "escape"],
  ["a comment-like line in a define body", "define banner =\n# kept\nendef", "kept", PLAIN],
  ["an endef", "define banner =\necho hi\nendef", "endef", "keyword"],
  ["a nested define body", "define a\ndefine b\nx: y\nendef\nendef\nafter: z", "x", PLAIN],
  ["a rule after nested defines", "define a\ndefine b\nx: y\nendef\nendef\nafter: z", "after", "variableName.function.definition"],
  ["a reference opener", "X = $(CC)", "$(", "punctuation"],
  ["a reference closer", "X = $(CC)", ")", "punctuation"],
  ["a parenthesized reference", "X = $(CC)", "CC", "variableName"],
  ["a braced reference", "X = ${CC}", "CC", "variableName"],
  ["a single-character reference", "X = $Y", "$Y", "variableName"],
  ["a built-in variable", "X = $(MAKE) $(CURDIR)", "CURDIR", "variableName.standard"],
  ["a built-in dotted variable", ".DEFAULT_GOAL := $(.DEFAULT_GOAL)", "DEFAULT_GOAL)", "variableName.standard"],
  ["a function call", "X = $(wildcard *.c)", "wildcard", "variableName.function"],
  ["a function named like a variable", "X = $(info)", "info", "variableName"],
  ["a function argument separator", "X = $(subst a,b,c)", ",", "separator"],
  ["a nested function call", "X = $(patsubst %.c,%.o,$(wildcard src/*.c))", "wildcard", "variableName.function"],
  ["a reference as a function argument", "X = $(subst a,b,$(Y))", "Y", "variableName"],
  ["a reference nested in a name", "X = $($(NAME)_FLAGS)", "NAME", "variableName"],
  ["text after nested references", "X = $(foo $(bar)) baz", "baz", PLAIN],
  ["parentheses inside a call", "X = $(if (a),b)", "b)", PLAIN],
  ["the closer after inner parentheses", "X = $(if (a),b) tail", "tail", PLAIN],
  ["a substitution reference", "X = $(SRCS:.c=.o)", "SRCS", "variableName"],
  ["an automatic variable", "X = $@ $< $^", "$<", "variableName.special"],
  ["a parenthesized automatic variable", "X = $(@D) $(<F)", "<F", "variableName.special"],
  ["an escaped dollar outside a recipe", "X = $$HOME", "$$", "escape"],
  ["an escaped comment", "X = a\\#b", "\\#", "escape"],
  ["a comment", "# a note", "note", "lineComment"],
  ["a comment after a value", "X = 1 # a note", "note", "lineComment"],
  ["a continued comment", "# a note \\\nstill: comment", "still", "lineComment"],
  ["a line after a continued comment", "# a \\\nb\nall: x", "all", "variableName.function.definition"],
  ["a continued value", "SRCS = a.c \\\n  b.c: c", "c", PLAIN],
  ["a continued reference", "X = $(addprefix src/, \\\n  a.c)\nall: x", "all", "variableName.function.definition"],
  ["targets continued from a plain line", "a b \\\nc: d", "c", "variableName.function.definition"],
  ["a recipe line", "all:\n\techo hi", "echo", PLAIN],
  ["a silent modifier", "all:\n\t@echo hi", "@", "modifier"],
  ["stacked modifiers", "all:\n\t-+@echo hi", "-+@", "modifier"],
  ["a dash later in a recipe", "all:\n\techo -n hi", "-n", PLAIN],
  ["a reference in a recipe", "all:\n\t$(CC) -c", "CC", "variableName"],
  ["an automatic variable in a recipe", "all:\n\techo $@", "$@", "variableName.special"],
  ["a shell variable", "all:\n\techo $$HOME", "$$HOME", "variableName"],
  ["a braced shell variable", "all:\n\techo $${HOME}", "$${HOME}", "variableName"],
  ["a shell exit status", "all:\n\techo $$?", "$$?", "variableName"],
  ["a double-quoted string", "all:\n\techo \"hi there\"", "there", "string"],
  ["a single-quoted string", "all:\n\techo 'hi there'", "there", "string"],
  ["a reference inside a string", "all:\n\techo \"cc: $(CC) done\"", "CC", "variableName"],
  ["a string after a reference", "all:\n\techo \"cc: $(CC) done\"", "done", "string"],
  ["a shell variable inside a string", "all:\n\techo \"$$HOME/x\"", "$$HOME", "variableName"],
  ["an escaped dollar inside single quotes", "all:\n\techo '$$HOME'", "HOME", "string"],
  ["an escaped quote inside a string", "all:\n\techo \"a \\\" b\" c", "b", "string"],
  ["text after a string", "all:\n\techo \"a\" c", "c", PLAIN],
  ["a string continued over lines", "all:\n\techo \"a \\\n\tb\" c", "b", "string"],
  ["text after a continued string", "all:\n\techo \"a \\\n\tb\" c", "c", PLAIN],
  ["a reference inside a continued string", "all:\n\techo \"a \\\n\t$(B)\" c", "B", "variableName"],
  ["a shell keyword", "all:\n\tfor f in a; do echo $$f; done", "for", "keyword"],
  ["a shell done", "all:\n\tfor f in a; do echo $$f; done", "done", "keyword"],
  ["a keyword-like word", "all:\n\techo done.txt", "done", PLAIN],
  ["a shell and", "all:\n\ta && b", "&&", "operator"],
  ["a shell or", "all:\n\ta || b", "||", "operator"],
  ["a shell pipe", "all:\n\ta | b", "|", "operator"],
  ["a shell redirect", "all:\n\ta >> log", ">>", "operator"],
  ["a shell semicolon", "all:\n\ta; b", ";", "operator"],
  ["a shell comment", "all:\n\techo hi # note", "note", "lineComment"],
  ["a hash inside a shell word", "all:\n\techo a#b", "b", PLAIN],
  ["a hash inside a string", "all:\n\techo \"#x\"", "x", "string"],
  ["a trailing backslash in a recipe", "all:\n\ta \\\n\tb", "\\", "escape"],
  ["a continued recipe line", "all:\n\techo a \\\nb: c", "b", PLAIN],
  ["a keyword on a continued recipe line", "all:\n\tfor f in a; do \\\n\t  echo; done", "done", "keyword"],
  ["a modifier-like dash on a continued recipe line", "all:\n\techo \\\n\t-n", "-n", PLAIN],
  ["a second recipe line", "all:\n\techo a\n\t@echo b", "@", "modifier"],
  ["a recipe after a blank line", "all:\n\techo a\n\n\techo b", "b", PLAIN],
  ["a recipe after a comment line", "all:\n\techo a\n# note\n\t@echo b", "@", "modifier"],
  ["a recipe inside a conditional", "all:\nifdef V\n\t@echo b\nendif", "@", "modifier"],
  ["a tab-led line ending the recipe block", "all:\n\techo a\nX = 1\n\t@b", "@b", PLAIN],
  ["an assignment after a recipe", "all:\n\techo a\nX = 1", "X", "variableName.definition"],
  ["a rule after a recipe", "all:\n\techo a\nclean: x", "clean", "variableName.function.definition"],
  ["a tab-led line outside a rule", "X = 1\n\tY = 2", "Y", "variableName.definition"],
  ["an inline recipe separator", "all: ; @echo hi", ";", "operator"],
  ["an inline recipe modifier", "all: ; @echo hi", "@", "modifier"],
  ["an inline recipe reference", "%.o: %.c ; $(CC) -c $<", "CC", "variableName"],
  ["an inline recipe string", "all: x; echo 'a = b'", "b'", "string"],
  ["a recipe after an inline recipe", "all: ; true\n\t@echo hi", "@", "modifier"],
])("highlights %s", (_, doc, needle, expected) => {
  expect(nodeAt(doc, needle)).toBe(expected)
})

test.each<[string, string]>([
  ["a space-indented file", "X = 1\n    Y = 2\n        Z = 3\n"],
  ["a new file", ""],
])("indents %s with tabs", (_, doc) => {
  const state = EditorState.create({ doc, extensions: [indentation, make()] })
  expect(state.facet(indentUnit)).toBe(TAB)
  expect(state.facet(EditorState.tabSize)).toBe(TAB_SIZE)
})

test("indents a line after a rule with a tab", () => {
  const doc = "all: app\n"
  const state = parsed(doc)
  expect(getIndentation(state, doc.length)).toBe(state.facet(EditorState.tabSize))
})

test("leaves a line after an assignment unindented", () => {
  const doc = "X = 1\n"
  expect(getIndentation(parsed(doc), doc.length)).toBeNull()
})
