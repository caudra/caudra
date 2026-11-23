import { describe, expect, test } from "bun:test"
import type { ReactNode } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import { CodeBlock } from "#web/chat/code-block"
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
