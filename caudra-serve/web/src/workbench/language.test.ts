import { expect, test } from "bun:test"

import { detect, extensionFor, language, loadedLanguage, named } from "#web/workbench/language"

test.each([
  ["Cargo.toml", "toml"],
  ["a/b/config.yml", "yaml"],
  ["run.sh", "shell"],
  ["pkg/PKGBUILD", "shell"],
  ["web/src/App.tsx", "typescript"],
  ["src/main.rs", "rust"],
  ["NOTES.TOML", "toml"],
  ["kernels/add.cu", "cpp"],
  ["include/add.cuh", "cpp"],
  ["KERNEL.CU", "cpp"],
  ["src/pages/index.astro", "astro"],
  ["A.ASTRO", "astro"],
  ["paper/report.typ", "typst"],
  ["Makefile", "make"],
  ["GNUmakefile", "make"],
  ["lib/makefile", "make"],
  ["scripts/cargo-cache.mk", "make"],
  ["rules.mak", "make"],
  ["rules.make", "make"],
  ["docs/flow.excalidraw", "json"],
  ["FLOW.EXCALIDRAW", "json"],
  ["file.unknownextension", null],
])("%p loads the %p syntax", async (path, name) => {
  expect((await language(path))?.language.name ?? null).toBe(name)
})

test.each([
  ["tools/build.py", "setup.py", "python"],
  ["notes.unknownextension", "file.unknownextension", null],
])("once %p loaded, %p reads the %p syntax without waiting", async (loaded, path, name) => {
  await language(loaded)
  expect(loadedLanguage(path)?.language.name ?? null).toBe(name)
})

test.each([
  ["#!/bin/bash\necho hi", "Shell"],
  ["#!/usr/bin/make -f", "Makefile"],
  ["# vim: ft=make", "make"],
  ["#!/usr/bin/env python3\nprint(1)", "Python"],
  ["#!/usr/bin/env -S deno run\nconsole.log(1)", "TypeScript"],
  ["#!/usr/bin/env unknown-tool\nrun", null],
  ["// -*- mode: rust -*-\nfn main() {}", "rust"],
  ["x = 1\n# vim: set ft=python:", "python"],
  ["<?php echo 1;", "PHP"],
  ['<?xml version="1.0"?>\n<a/>', "XML"],
  ["<!-- page -->\n<!DOCTYPE html>\n<p>", "HTML"],
  ["<html lang=en>", "HTML"],
  ["---\ntitle: Notes\n---\n# Notes", "Markdown"],
  ["---\nname: build\non: push\n", "YAML"],
  ["# Notes\n\nSome text", "Markdown"],
  ['{"a": [1, 2]}', "JSON"],
  ['{"a": ', null],
  ["#include <stdio.h>", null],
  ["just some words", null],
  ["", null],
])("%p reads as %p", (content, name) => {
  expect(detect(content)).toBe(name)
})

test("every name detection gives away is a language the editor knows", async () => {
  for (const name of ["Shell", "Python", "TypeScript", "JavaScript", "Ruby", "Perl", "PHP", "Lua", "XML", "HTML", "YAML", "Markdown", "JSON", "rust", "Makefile", "make"]) {
    expect(await named(name)).not.toBeNull()
  }
})

test.each([
  ["Python", "py"],
  ["LaTeX", "tex"],
  ["Rust", "rs"],
  ["Markdown", "md"],
  ["R", "r"],
  ["Typst", "typ"],
  ["Makefile", "mk"],
  ["Plain text", "txt"],
  ["Dockerfile", "txt"],
  [undefined, "txt"],
])("a new %p file takes .%s", async (name, extension) => {
  expect(await extensionFor(name)).toBe(extension)
})
