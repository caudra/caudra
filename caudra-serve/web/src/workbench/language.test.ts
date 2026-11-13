import { expect, test } from "bun:test"

import { language } from "@/workbench/language"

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
  ["file.unknownextension", null],
])("%p loads the %p syntax", async (path, name) => {
  expect((await language(path))?.language.name ?? null).toBe(name)
})
