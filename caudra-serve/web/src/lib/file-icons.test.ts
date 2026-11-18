import { expect, test } from "bun:test"
import { file, fileExtensions, fileNames, folder, folderExpanded, folderNames, folderNamesExpanded, light } from "material-icon-theme/dist/material-icons.json"

import { fileIcon, folderIcon, iconUrl } from "#web/lib/file-icons"

test.each([
  ["Cargo.toml", "toml"],
  ["web/package.json", "nodejs"],
  ["README.md", "readme"],
  ["Makefile", "makefile"],
  ["src/types.d.ts", "typescript-def"],
  ["src/main.rs", "rust"],
  ["notes.unknownextension", "file"],
  ["LICENSE", "license"],
])("%p shows the %p icon", (path, icon) => {
  expect(fileIcon(path).dark).toBe(icon)
})

test.each([
  ["src", false, "folder-src"],
  ["web/src", true, "folder-src-open"],
  [".github", false, "folder-github"],
  ["unknownfolder", false, "folder"],
  ["unknownfolder", true, "folder-open"],
])("folder %p open %p shows the %p icon", (path, open, icon) => {
  expect(folderIcon(path, open).dark).toBe(icon)
})

test("a light background gets the light variant where the theme has one", () => {
  expect(fileIcon("SConstruct")).toEqual({ dark: "scons", light: "scons_light" })
  expect(folderIcon("jinja", false)).toEqual({ dark: "folder-jinja", light: "folder-jinja_light" })
  expect(fileIcon("main.rs")).toEqual({ dark: "rust", light: "rust" })
})

test("every mapped icon has an SVG", async () => {
  const maps: Record<string, string>[] = [fileNames, fileExtensions, folderNames, folderNamesExpanded, ...Object.values(light)]
  const icons = [file, folder, folderExpanded, ...maps.flatMap(map => Object.values(map))]
  for (const icon of new Set(icons)) expect({ icon, exists: await Bun.file(new URL(iconUrl(icon))).exists() }).toEqual({ icon, exists: true })
})

test.each([
  ["rust", "/icons/rust.svg"],
  ["latex", "/icons/latex.clone.svg"],
])("%p loads from %p", (icon, path) => {
  expect(iconUrl(icon)).toEndWith(path)
})
