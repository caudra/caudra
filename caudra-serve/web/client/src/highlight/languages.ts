import type { Parser } from "@lezer/common"

import { scriptTags } from "@/highlight/syntax"

/** The language a diff fence names, which colours whole lines and needs no parser. */
export const DIFF = "diff"
/** The language of shell commands, which `shell.ts` colours with no parser of its own. */
export const SHELL = "shell"

const script = (dialect: string) => () =>
  import("@lezer/javascript").then(({ parser }) => parser.configure({ dialect, props: [scriptTags] }))

/** Parsers by language, each loaded the first time a code block names it. */
const LOADERS = new Map<string, () => Promise<Parser>>(Object.entries({
  javascript: script("jsx"),
  typescript: script("ts"),
  tsx: script("ts jsx"),
  json: () => import("@lezer/json").then(({ parser }) => parser),
  python: () => import("@lezer/python").then(({ parser }) => parser),
  rust: () => import("@lezer/rust").then(({ parser }) => parser),
  go: () => import("@lezer/go").then(({ parser }) => parser),
  java: () => import("@lezer/java").then(({ parser }) => parser),
  cpp: () => import("@lezer/cpp").then(({ parser }) => parser),
  css: () => import("@lezer/css").then(({ parser }) => parser),
  scss: () => import("@lezer/sass").then(({ parser }) => parser),
  sass: () => import("@lezer/sass").then(({ parser }) => parser.configure({ dialect: "indented" })),
  html: () => import("@lezer/html").then(({ parser }) => parser),
  xml: () => import("@lezer/xml").then(({ parser }) => parser),
  yaml: () => import("@lezer/yaml").then(({ parser }) => parser),
  markdown: () => import("@lezer/markdown").then(({ GFM, parser }) => parser.configure(GFM)),
}))

/** Other names a fence uses for a language above. */
const ALIASES = new Map(Object.entries({
  js: "javascript", jsx: "javascript", mjs: "javascript", cjs: "javascript", node: "javascript",
  ts: "typescript", mts: "typescript", cts: "typescript",
  jsonc: "json", json5: "json",
  py: "python", python3: "python",
  rs: "rust",
  golang: "go",
  c: "cpp", "c++": "cpp", cc: "cpp", cxx: "cpp", h: "cpp", hpp: "cpp",
  htm: "html", xhtml: "html",
  svg: "xml",
  yml: "yaml",
  md: "markdown",
  patch: DIFF,
  sh: SHELL, bash: SHELL, zsh: SHELL, shellscript: SHELL,
}))

const loaded = new Map<string, Parser>()
const loading = new Map<string, Promise<void>>()

/** The language a fence names, if one is highlighted; none otherwise. */
export function syntaxName(fence: string | null): string | null {
  if (!fence) return null
  const name = fence.toLowerCase()
  const canonical = ALIASES.get(name) ?? name
  return canonical === DIFF || canonical === SHELL || LOADERS.has(canonical) ? canonical : null
}

/** The parser of `name` once it has loaded; none before. */
export function loadedParser(name: string): Parser | undefined {
  return loaded.get(name)
}

/** Loads the parser of `name`, once however often it is asked. */
export function loadParser(name: string): Promise<void> {
  const load = LOADERS.get(name)
  if (!load || loaded.has(name)) return Promise.resolve()
  let pending = loading.get(name)
  if (!pending) {
    pending = load().then((parser) => void loaded.set(name, parser)).finally(() => loading.delete(name))
    loading.set(name, pending)
  }
  return pending
}
