import { beforeAll, describe, expect, spyOn, test } from "bun:test"
import { createHighlighterCore } from "shiki/core"
import { createJavaScriptRegexEngine } from "shiki/engine/javascript"
import { bundledLanguages, type BundledLanguage } from "shiki/langs"
import type { ThemedTokenWithVariants } from "shiki"

import { HIGHLIGHT_BATCH_LINES, HIGHLIGHT_CACHE_CHARS, HIGHLIGHT_CACHE_ENTRIES, highlight, incrementalHighlight } from "#web/chat/highlight"

const SOURCES: [BundledLanguage, string][] = [
  ["typescript", "/* a comment\n continued */\nconst text = `hello\n${1 + 2}`\nconsole.log(text)\n"],
  ["python", 'text = """hello\nworld"""\n# a comment\nprint(text)\n'],
  ["rust", '/* nested /* comment */\ncontinued */\nlet text = r#"hello\nworld"#;\n'],
  ["html", '<script>\nconst text = "hello"\n</script>\n<style>\na { color: red }\n</style>'],
  ["shellscript", "cat <<EOF\nhello\nEOF\necho done\n"],
  ["json", '{\n  "ok": true,\n  "number": 42\n}'],
  ["typst", '/* a comment\n continued */\n= Results\n#let total(xs) = xs.sum()\n$ sum_(i=1)^n x_i $\n'],
]
const CUDA_SOURCE = "__global__ void k() {}"
const TYPST_SOURCE = '#let title = "Report"'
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

describe("heredocs", () => {
  const PYTHON_BODY = "import os\nprint(os.sep)\n"
  const PYTHON_HEREDOC = `python3 - <<'PY'\n${PYTHON_BODY}PY\necho done\n`
  const colours = (lines: ThemedTokenWithVariants[][]) => lines.map((line) => line.map(({ content, variants }) => ({ content, variants })))
  const shellOnly = async (code: string) => (await reference).codeToTokensWithThemes(code, { lang: "shellscript", themes: { light: "github-light", dark: "github-dark" }, tokenizeMaxLineLength: 2000 })

  beforeAll(() => compile("shellscript", PYTHON_HEREDOC), GRAMMAR_COMPILE_TIMEOUT_MS)

  test("a body is coloured in the language it feeds and the delimiter returns to shell", async () => {
    const lines = await highlight(PYTHON_HEREDOC, "shellscript")
    const shell = await shellOnly(PYTHON_HEREDOC)
    expect(colours(lines.slice(1, 3))).toEqual(colours((await highlight(PYTHON_BODY, "python")).slice(0, 2)))
    expect(colours(lines.slice(1, 3))).not.toEqual(colours(shell.slice(1, 3)))
    expect([lines[0], ...lines.slice(3)]).toEqual([shell[0], ...shell.slice(3)])
  })

  test("the shell reads the body it does not colour", async () => {
    const code = 'python3 - <<PY\nx = "$(date\nPY\n)"\necho done\n'
    expect((await highlight(code, "bash")).slice(2)).toEqual((await shellOnly(code)).slice(2))
  })

  test("a tab-stripped delimiter ends the body", async () => {
    const code = "python3 - <<-PY\n\timport os\n\tPY\necho done\n"
    const lines = await highlight(code, "sh")
    expect(colours([lines[1]!])).toEqual(colours(await highlight("\timport os\n", "python")).slice(0, 1))
    expect(lines.slice(2)).toEqual((await shellOnly(code)).slice(2))
  })

  test.each([
    ["a command with no language", "cat <<EOF > notes.md\nimport os\nEOF\n"],
    ["a heredoc written inside one", "cat <<EOF\npython3 - <<PY\nimport os\nPY\nEOF\n"],
    ["a here-string", "python3 - <<<'import os'\nimport os\n"],
  ])("%s stays shell", async (_name, code) => {
    expect(await highlight(code, "shellscript")).toEqual(await shellOnly(code))
  })

  test("other languages never open one", async () => {
    const code = `x = 1 <<PY\n${PYTHON_BODY}`
    expect(colours(await highlight(code, "python"))).toEqual(colours((await reference).codeToTokensWithThemes(code, { lang: "python", themes: { light: "github-light", dark: "github-dark" } })))
  })

  test("a streamed body keeps its language before the delimiter arrives, at every split", async () => {
    const whole = await highlight(PYTHON_HEREDOC, "shellscript")
    for (let split = 0; split <= PYTHON_HEREDOC.length; split++) {
      const stream = await incrementalHighlight("shellscript")
      await stream.append(PYTHON_HEREDOC.slice(0, split))
      expect(await stream.append(PYTHON_HEREDOC)).toEqual(whole)
    }
    const open = (await (await incrementalHighlight("shellscript")).append(`python3 - <<'PY'\n${PYTHON_BODY}`))!
    expect(colours(open.slice(1, 3))).toEqual(colours(whole.slice(1, 3)))
  })

  test.each([
    ["LF", "\n"],
    ["CRLF", "\r\n"],
  ])("lines and text survive the stitching with %s endings", async (_name, ending) => {
    const code = [
      "python3 - <<'EOF'",
      "p='src/components/app-sidebar.tsx'",
      "s=open(p).read()",
      "open(p,'w').write(s)",
      "EOF",
      'grep -n "use-hover-cards\\|^import" src/components/app-sidebar.tsx | head -20; sed -n 470,492p src/orchestration/panel.tsx',
      "",
    ].join(ending)
    const lines = await highlight(code, "shellscript")
    expect(lines.map((line) => line.map((token) => token.content).join(""))).toEqual(code.split(ending))
    for (const line of lines) for (const token of line) expect(code.startsWith(token.content, token.offset)).toBe(true)
    expect(lines[2]!.length).toBeGreaterThan(1)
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

test("mk code fences use Makefile colors", async () => {
  const source = "all: $(OBJECTS)"
  const tokens = await highlight(source, "mk")
  expect(tokens[0]!.length).toBeGreaterThan(1)
  expect(tokens).toEqual(await highlight(source, "make"))
})

describe("Typst", () => {
  beforeAll(() => compile("typst", TYPST_SOURCE), GRAMMAR_COMPILE_TIMEOUT_MS)

  test.each(["typst", "typ"])("%p code blocks get Typst colors", async (language) => {
    const [line] = await highlight(TYPST_SOURCE, language)
    expect(line.length).toBeGreaterThan(1)
  })
})
