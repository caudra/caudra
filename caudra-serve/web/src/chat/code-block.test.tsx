import { describe, expect, test } from "bun:test"
import type { ReactNode } from "react"
import { renderToStaticMarkup } from "react-dom/server"
import type { ThemedTokenWithVariants } from "shiki"

import { CodeBlock, grownLines } from "#web/chat/code-block"
import { COMMAND_LANGUAGE, PLAIN } from "@/chat/tools/output"

const LANGUAGE = '[data-testid="code-language"]'
const LINES = "code"
const SHELL_NAME = "shell"

function shown(node: ReactNode): HTMLElement {
  const host = document.createElement("div")
  host.innerHTML = renderToStaticMarkup(node)
  return host
}

describe("a code block's language", () => {
  test.each<[string, string, string | null]>([
    ["a command", COMMAND_LANGUAGE, SHELL_NAME],
    ["plain text", PLAIN, null],
    ["rust", "rust", "rust"],
  ])("%s (%s) is labelled %p", (_name, language, name) => {
    expect(shown(<CodeBlock text="x" language={language} />).querySelector(LANGUAGE)?.textContent ?? null).toBe(name)
  })
})

const KEYWORD = "#d73a49"

function token(content: string, color?: string) {
  return { content, offset: 0, variants: color ? { light: { color } } : {} } as ThemedTokenWithVariants
}

const colours = (lines: ThemedTokenWithVariants[][]) =>
  lines.map((line) => line.map(({ content, variants }) => [content, variants.light?.color ?? null]))

describe("a growing code block's colours", () => {
  const highlighted = { text: "echo hi\nls", lines: [[token("echo", KEYWORD), token(" hi")], [token("ls", KEYWORD)]] }

  test.each<[string, string, [string, string | null][][]]>([
    ["the highlighted text", "echo hi\nls", [[["echo", KEYWORD], [" hi", null]], [["ls", KEYWORD]]]],
    ["text appended to the last line", "echo hi\nls -l", [[["echo", KEYWORD], [" hi", null]], [["ls", KEYWORD], [" -l", null]]]],
    ["a new line", "echo hi\nls\npwd", [[["echo", KEYWORD], [" hi", null]], [["ls", KEYWORD]], [["pwd", null]]]],
    ["text that no longer starts with it", "cat x", [[["cat x", null]]]],
  ])("keeps colour for %s", (_name, text, expected) => {
    expect(colours(grownLines(highlighted, text))).toEqual(expected)
  })
})

describe("a code block's line numbers", () => {
  test.each<[string, ReactNode, string | null, string | null]>([
    ["one numbered line", <CodeBlock text="ls" numbered />, null, null],
    ["several numbered lines", <CodeBlock text={"cd web\nls"} numbered />, "code-line 0", "1ch"],
    ["a read from line 9", <CodeBlock text={"a\nb\nc"} startLine={9} />, "code-line 8", "2ch"],
    ["unnumbered lines", <CodeBlock text={"cd web\nls"} />, null, null],
  ])("%s", (_name, block, counter, gutter) => {
    const lines = shown(block).querySelector<HTMLElement>(LINES)!
    expect(lines.style.counterReset || null).toBe(counter)
    expect(lines.style.getPropertyValue("--code-gutter") || null).toBe(gutter)
  })
})
