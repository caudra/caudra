import { beforeAll, describe, expect, spyOn, test } from "bun:test"
import { createHighlighterCore } from "shiki/core"
import { createJavaScriptRegexEngine } from "shiki/engine/javascript"
import { bundledLanguages, type BundledLanguage } from "shiki/langs"

import { HIGHLIGHT_BATCH_LINES, HIGHLIGHT_CACHE_CHARS, HIGHLIGHT_CACHE_ENTRIES, highlight, incrementalHighlight } from "@/chat/highlight"

const SOURCES: [BundledLanguage, string][] = [
  ["typescript", "/* a comment\n continued */\nconst text = `hello\n${1 + 2}`\nconsole.log(text)\n"],
  ["python", 'text = """hello\nworld"""\n# a comment\nprint(text)\n'],
  ["rust", '/* nested /* comment */\ncontinued */\nlet text = r#"hello\nworld"#;\n'],
  ["html", '<script>\nconst text = "hello"\n</script>\n<style>\na { color: red }\n</style>'],
  ["shellscript", "cat <<EOF\nhello\nEOF\necho done\n"],
  ["json", '{\n  "ok": true,\n  "number": 42\n}'],
]
const CUDA_SOURCE = "__global__ void k() {}"
/** Compiling took about 1 s unloaded and up to 11 s under three busy loops per core: three times that. */
const GRAMMAR_COMPILE_TIMEOUT_MS = 30_000
const PREFIX_LINES = 1000
/** Whole-block highlighting tokenizes every line once per theme. */
const THEME_COUNT = 2
const reference = createHighlighterCore({
  engine: createJavaScriptRegexEngine(),
  langs: SOURCES.map(([lang]) => bundledLanguages[lang]()),
  themes: [import("shiki/themes/github-light.mjs"), import("shiki/themes/github-dark.mjs")]
})

/** Compiles `lang`'s grammar ahead of the tests, so they time tokenizing alone. */
async function compile(lang: string, text: string) {
  await (await incrementalHighlight(lang)).append(text)
}

describe("incremental highlighting", () => {
  beforeAll(async () => {
    const whole = await reference
    for (const [lang, text] of SOURCES) {
      whole.codeToTokensWithThemes(text, { lang, themes: { light: "github-light", dark: "github-dark" } })
      await compile(lang, text)
    }
  }, GRAMMAR_COMPILE_TIMEOUT_MS)

  test.each(SOURCES)("%s equals whole-block highlighting for every two-chunk split", async (lang, text) => {
    const expected = (await reference).codeToTokensWithThemes(text, { lang, themes: { light: "github-light", dark: "github-dark" }, tokenizeMaxLineLength: 2000 })
    for (let split = 0; split <= text.length; split++) {
      const stream = await incrementalHighlight(lang)
      await stream.append(text.slice(0, split))
      expect(await stream.append(text)).toEqual(expected)
    }
    const stream = await incrementalHighlight(lang)
    for (let end = 1; end < text.length; end++) await stream.append(text.slice(0, end))
    expect(await stream.append(text)).toEqual(expected)
  })

  test("finished lines retain identity and a thousand-line prefix costs only one tail tokenization", async () => {
    const stream = await incrementalHighlight("typescript")
    const prefix = "const answer = 42\n".repeat(PREFIX_LINES)
    const before = (await stream.append(prefix))!
    const count = stream.tokenizations
    const after = (await stream.append(`${prefix}const next =`))!
    expect(stream.tokenizations - count).toBe(1)
    for (let line = 0; line < before.length - 1; line++) expect(after[line]).toBe(before[line])
    const whole = await reference
    const calls = spyOn(whole.getLanguage("typescript"), "tokenizeLine2")
    try {
      whole.codeToTokensWithThemes(`${prefix}const next =`, { lang: "typescript", themes: { light: "github-light", dark: "github-dark" } })
      expect(calls).toHaveBeenCalledTimes(THEME_COUNT * (PREFIX_LINES + 1))
    } finally {
      calls.mockRestore()
    }
  })

  test("cancelled batches keep their completed work and stop before the next batch", async () => {
    const stream = await incrementalHighlight("typescript")
    const text = "const answer = 42\n".repeat(100)
    expect(await stream.append(text, () => stream.tokenizations < HIGHLIGHT_BATCH_LINES)).toBeNull()
    expect(stream.tokenizations).toBe(HIGHLIGHT_BATCH_LINES)
    expect(await stream.append(text)).toEqual(await highlight(text, "typescript"))
    expect(stream.tokenizations).toBe(101)
  })

  test("replacement text resets state, unknown languages remain plain, and CRLF carries offsets", async () => {
    const stream = await incrementalHighlight("typescript")
    await stream.append("/* open\n")
    const text = "const x = 1\r\nconst y = 2"
    expect(await stream.append(text)).toEqual((await reference).codeToTokensWithThemes(text, { lang: "typescript", themes: { light: "github-light", dark: "github-dark" } }))
    expect((await highlight("hello\nworld", "unknown-language")).flat().map((token) => token.content)).toEqual(["hello", "world"])
  })
})

describe("settled highlight cache", () => {
  test("hits reuse tokens and the least-recent entry is evicted at the entry bound", async () => {
    const first = await highlight("cache entry first", "text")
    expect(await highlight("cache entry first", "text")).toBe(first)
    for (let i = 0; i < HIGHLIGHT_CACHE_ENTRIES; i++) await highlight(`cache entry ${i}`, "text")
    expect(await highlight("cache entry first", "text")).not.toBe(first)
  })

  test("the character bound evicts even below the entry bound", async () => {
    const source = "x".repeat(HIGHLIGHT_CACHE_CHARS / 2)
    const first = await highlight(source, "text")
    await highlight(source + "y", "text")
    expect(await highlight(source, "text")).not.toBe(first)
  })
})

describe("CUDA", () => {
  beforeAll(() => compile("cpp", CUDA_SOURCE), GRAMMAR_COMPILE_TIMEOUT_MS)

  test.each(["cuda", "cu", "cuh"])("%p code blocks get C++ colors", async (language) => {
    const [line] = await highlight(CUDA_SOURCE, language)
    expect(line.length).toBeGreaterThan(1)
  })
})
