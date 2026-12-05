import { LanguageDescription, type LanguageSupport } from "@codemirror/language"

/** How much of an untitled file's start detection reads. */
const SAMPLE_CHARS = 4096
const EXTENSION_LANGUAGES: Record<string, string> = {
  cu: "cpp",
  cuh: "cpp",
  excalidraw: "json",
}
/** Programs a `#!` line names, by the language they run. */
const INTERPRETERS: Record<string, string> = {
  sh: "Shell", bash: "Shell", zsh: "Shell", ksh: "Shell", dash: "Shell",
  python: "Python",
  node: "JavaScript", deno: "TypeScript", bun: "TypeScript",
  ruby: "Ruby", perl: "Perl", php: "PHP", lua: "Lua", make: "Makefile",
}
const SHEBANG = /^#!\s*(?:\S*\/)?(?:env\s+(?:-\S+\s+)*)?([\w.-]+)/
const EMACS_MODE = /-\*-\s*(?:.*?\bmode:\s*)?([\w+#-]+)\s*(?:;.*?)?-\*-/
const VIM_MODE = /\b(?:vim?|ex):.*?\b(?:ft|filetype|syntax)=([\w+#-]+)/
const MODELINE_LINES = 5
/** What a file's start says of its language, in the order detection tries them. */
const MARKERS: [RegExp, string][] = [
  [/^\s*<\?php\b/, "PHP"],
  [/^\s*<\?xml\b/, "XML"],
  [/^\s*(?:<!--[\s\S]*?-->\s*)*<!doctype\s+html\b/i, "HTML"],
  [/^\s*<html\b/i, "HTML"],
  [/^---\r?\n(?:[\w-]+:.*\r?\n)+---\r?\n\s*\S/, "Markdown"],
  [/^---\r?\n(?:[\w-]+:.*\r?\n)+/, "YAML"],
  [/^#{1,6} \S/, "Markdown"],
]
const JSON_START = /^\s*[[{]/
/** Past this, detection does not parse the whole text as JSON. */
const MAX_JSON_CHARS = 1_000_000
const VERSION_SUFFIX = /[\d.]+$/
const PLAIN_EXTENSION = "txt"
/** The extension a new file takes where a language's first one is not the usual one. */
const PREFERRED_EXTENSIONS: Record<string, string> = { Python: "py", LaTeX: "tex" }

/** Languages `@codemirror/language-data` leaves out. */
const LOCAL_LANGUAGES = [
  LanguageDescription.of({ name: "Astro", extensions: ["astro"], load: () => import("./astro").then(module => module.astro()) }),
  LanguageDescription.of({ name: "Makefile", alias: ["make", "mk"], filename: /^(?:GNUmakefile|[Mm]akefile)$/, extensions: ["mk", "mak", "make"], load: () => import("./make").then(module => module.make()) }),
  LanguageDescription.of({ name: "Typst", extensions: ["typ"], load: () => import("./typst").then(module => module.typst()) }),
]

/** Every language an editor can show, by name. */
export async function languageList(): Promise<LanguageDescription[]> {
  const { languages } = await import("@codemirror/language-data")
  return [...languages, ...LOCAL_LANGUAGES].sort((a, b) => a.name.localeCompare(b.name))
}

/** `@codemirror/language-data`'s languages, once a lookup imported them. */
let imported: readonly LanguageDescription[] | null = null

/** The language `path` suggests by its file name or extension; none when unknown. */
export async function describe(path: string): Promise<LanguageDescription | null> {
  imported ??= (await import("@codemirror/language-data")).languages
  return describeIn(imported, path)
}

function describeIn(languages: readonly LanguageDescription[], path: string): LanguageDescription | null {
  const name = path.split("/").at(-1) ?? path
  const alias = EXTENSION_LANGUAGES[name.split(".").at(-1)?.toLowerCase() ?? ""]
  const known = [...languages, ...LOCAL_LANGUAGES]
  return alias
    ? LanguageDescription.matchLanguageName(languages, alias, false)
    : LanguageDescription.matchFilename(known, name) ?? LanguageDescription.matchFilename(known, name.toLowerCase())
}

/** The syntax support for `path` by its file name or extension, loaded on demand; none when unknown. */
export async function language(path: string): Promise<LanguageSupport | null> {
  const description = await describe(path)
  return description ? await description.load() : null
}

/** The syntax support `language(path)` already loaded: null when `path` has no
 * language, undefined until its language is loaded. */
export function loadedLanguage(path: string): LanguageSupport | null | undefined {
  if (imported === null) return undefined
  const description = describeIn(imported, path)
  return description && description.support
}

/** The language named `name` or one of its aliases; none when unknown. */
export async function named(name: string): Promise<LanguageDescription | null> {
  return LanguageDescription.matchLanguageName(await languageList(), name, false)
}

/** The extension a new file in the language named `name` takes, `txt` for plain text. */
export async function extensionFor(name: string | undefined): Promise<string> {
  const description = name === undefined ? null : await named(name)
  if (description === null) return PLAIN_EXTENSION
  return PREFERRED_EXTENSIONS[description.name] ?? description.extensions.find(extension => extension === extension.toLowerCase()) ?? PLAIN_EXTENSION
}

/** The language an editor shows: the one `chosen` names, else what `path`
 * suggests; none for plain text. */
export async function editorLanguage(chosen: string | undefined, path: string): Promise<LanguageDescription | null> {
  return chosen === undefined ? await describe(path) : await named(chosen)
}

function modeline(sample: string): string | null {
  const lines = sample.split("\n")
  for (const line of [...lines.slice(0, MODELINE_LINES), ...lines.slice(-MODELINE_LINES)]) {
    const mode = EMACS_MODE.exec(line)?.[1] ?? VIM_MODE.exec(line)?.[1]
    if (mode !== undefined) return mode
  }
  return null
}

function json(text: string): boolean {
  if (text.length > MAX_JSON_CHARS || !JSON_START.test(text)) return false
  try {
    JSON.parse(text)
    return true
  } catch {
    return false
  }
}

/** The language name or alias the start of `content` gives away, by a `#!`
 * line, an editor modeline, a marker such as `<?xml`, or JSON that parses;
 * null when it gives none away. */
export function detect(content: string): string | null {
  const sample = content.slice(0, SAMPLE_CHARS)
  const program = SHEBANG.exec(sample)?.[1]
  if (program !== undefined) return INTERPRETERS[program.replace(VERSION_SUFFIX, "")] ?? null
  const mode = modeline(sample)
  if (mode !== null) return mode
  const marked = MARKERS.find(([pattern]) => pattern.test(sample))
  if (marked) return marked[1]
  return json(content) ? "JSON" : null
}
