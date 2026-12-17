import { afterEach, describe, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"
import type { ThemedTokenWithVariants } from "shiki"

import { CodeBlock, grownLines, WRAP_LINES } from "#web/chat/code-block"
import { COMMAND_LANGUAGE, PLAIN } from "@/chat/tools/output"
import { WORD_WRAP_KEY } from "#web/workbench/word-wrap-setting"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const LANGUAGE = '[data-testid="code-language"]'
const LINES = "code"
const SHELL_NAME = "shell"
const WRAPPING = "whitespace-pre-wrap"
const WRAP_BUTTON = `button[aria-label="${WRAP_LINES}"]`

let root: Root | null = null

afterEach(() => {
  act(() => root?.unmount())
  root = null
  localStorage.removeItem(WORD_WRAP_KEY)
})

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

describe("a code block's line wrap", () => {
  test.each<[string | null, boolean]>([
    [null, false],
    ["off", false],
    ["on", true],
  ])("follows the browser's word wrap setting %p", (stored, wraps) => {
    if (stored !== null) localStorage.setItem(WORD_WRAP_KEY, stored)
    const block = shown(<CodeBlock text="ls" />)
    expect(block.querySelector("pre")!.classList.contains(WRAPPING)).toBe(wraps)
    expect(block.querySelector(WRAP_BUTTON)!.getAttribute("aria-pressed")).toBe(String(wraps))
  })

  test("turned over in one block, wraps every block and is remembered", () => {
    const host = document.body.appendChild(document.createElement("div"))
    root = createRoot(host)
    act(() => root!.render(<><CodeBlock text="ls" /><CodeBlock text="pwd" language={COMMAND_LANGUAGE} /></>))
    act(() => host.querySelector<HTMLButtonElement>(WRAP_BUTTON)!.click())
    expect([...host.querySelectorAll("pre")].map((pre) => pre.classList.contains(WRAPPING))).toEqual([true, true])
    expect(localStorage.getItem(WORD_WRAP_KEY)).toBe("on")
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
