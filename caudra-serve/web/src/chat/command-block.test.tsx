import { afterEach, expect, spyOn, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { COPY_CODE, FORMAT_CODE } from "#web/chat/code-block"
import { CommandBlock, SnippetBlock } from "#web/chat/command-block"
import { LaidOutSnippets } from "@/chat/laid-out"
import { CODE_FORMAT_KEY } from "#web/chat/code-format-setting"
import { Streaming } from "@/chat/streaming"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const COMMAND = "cd web && bun install && bun run build"
const LAID_OUT = "cd web &&\n  bun install &&\n  bun run build"
const SHORT = "ls -la"
const SNIPPET = "const n = await count({ open: true }); return n"
const LAID_OUT_SNIPPET = "const n = await count({ open: true });\nreturn n;"
const SNIPPETS = { [SNIPPET]: LAID_OUT_SNIPPET }
const FORMAT_BUTTON = `button[aria-label="${FORMAT_CODE}"]`
const COPY_BUTTON = `button[aria-label="${COPY_CODE}"]`

let root: Root | null = null

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
  localStorage.removeItem(CODE_FORMAT_KEY)
})

function mount(node: ReactNode): HTMLElement {
  const host = document.body.appendChild(document.createElement("div"))
  root = createRoot(host)
  act(() => root!.render(node))
  return host
}

const codes = (host: HTMLElement) => [...host.querySelectorAll("code")].map((code) => [...code.children].map((line) => line.textContent).join("\n"))

test("a command shows laid out unless this browser turned that off", () => {
  expect(codes(mount(<CommandBlock command={COMMAND} />))).toEqual([LAID_OUT])
  act(() => root!.unmount())
  localStorage.setItem(CODE_FORMAT_KEY, "off")
  expect(codes(mount(<CommandBlock command={COMMAND} />))).toEqual([COMMAND])
})

test("turned off in one block, shows every command as written and is remembered", () => {
  const host = mount(<><CommandBlock command={COMMAND} /><CommandBlock command={`${COMMAND} && bun test`} /></>)
  const button = host.querySelector<HTMLButtonElement>(FORMAT_BUTTON)!
  expect(button.getAttribute("aria-pressed")).toBe("true")
  act(() => button.click())
  expect(codes(host)).toEqual([COMMAND, `${COMMAND} && bun test`])
  expect(localStorage.getItem(CODE_FORMAT_KEY)).toBe("off")
})

test.each<[string, ReactNode]>([
  ["one that reads well already", <CommandBlock command={SHORT} />],
  ["one the model is still writing", <Streaming value><CommandBlock command={COMMAND} /></Streaming>],
])("%s shows as written with no switch", (_name, block) => {
  const host = mount(block)
  expect(host.querySelector(FORMAT_BUTTON)).toBeNull()
  expect(codes(host)[0]).not.toContain("\n")
})

test.each<[string, ReactNode, string]>([
  ["command", <CommandBlock command={COMMAND} />, COMMAND],
  ["snippet", <LaidOutSnippets value={SNIPPETS}><SnippetBlock source={SNIPPET} /></LaidOutSnippets>, SNIPPET],
])("copying a laid out %s copies it as written", async (_name, block, written) => {
  const write = spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined)
  try {
    const host = mount(block)
    await act(async () => host.querySelector<HTMLButtonElement>(COPY_BUTTON)!.click())
    expect(write).toHaveBeenCalledWith(written)
  } finally {
    write.mockRestore()
  }
})

test("a snippet shows as the server laid it out, under the switch commands share", () => {
  localStorage.setItem(CODE_FORMAT_KEY, "off")
  const host = mount(<LaidOutSnippets value={SNIPPETS}><SnippetBlock source={SNIPPET} /><CommandBlock command={COMMAND} /></LaidOutSnippets>)
  expect(codes(host)).toEqual([SNIPPET, COMMAND])
  act(() => host.querySelector<HTMLButtonElement>(FORMAT_BUTTON)!.click())
  expect(codes(host)).toEqual([LAID_OUT_SNIPPET, LAID_OUT])
})

test.each<[string, ReactNode]>([
  ["the server did not lay out", <SnippetBlock source={SNIPPET} />],
  ["is still being written", <LaidOutSnippets value={SNIPPETS}><Streaming value><SnippetBlock source={SNIPPET} /></Streaming></LaidOutSnippets>],
  ["names an inherited key", <LaidOutSnippets value={SNIPPETS}><SnippetBlock source="constructor" /></LaidOutSnippets>],
])("a snippet the server %s shows as written with no switch", (_name, block) => {
  const host = mount(block)
  expect(host.querySelector(FORMAT_BUTTON)).toBeNull()
  expect(codes(host)[0]).not.toContain("\n")
})
