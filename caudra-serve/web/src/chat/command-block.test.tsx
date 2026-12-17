import { afterEach, expect, spyOn, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { COPY_CODE, FORMAT_COMMAND } from "#web/chat/code-block"
import { CommandBlock } from "#web/chat/command-block"
import { COMMAND_FORMAT_KEY } from "#web/chat/command-format-setting"
import { Streaming } from "@/chat/streaming"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const COMMAND = "cd web && bun install && bun run build"
const LAID_OUT = "cd web &&\n  bun install &&\n  bun run build"
const SHORT = "ls -la"
const FORMAT_BUTTON = `button[aria-label="${FORMAT_COMMAND}"]`
const COPY_BUTTON = `button[aria-label="${COPY_CODE}"]`

let root: Root | null = null

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
  localStorage.removeItem(COMMAND_FORMAT_KEY)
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
  localStorage.setItem(COMMAND_FORMAT_KEY, "off")
  expect(codes(mount(<CommandBlock command={COMMAND} />))).toEqual([COMMAND])
})

test("turned off in one block, shows every command as written and is remembered", () => {
  const host = mount(<><CommandBlock command={COMMAND} /><CommandBlock command={`${COMMAND} && bun test`} /></>)
  const button = host.querySelector<HTMLButtonElement>(FORMAT_BUTTON)!
  expect(button.getAttribute("aria-pressed")).toBe("true")
  act(() => button.click())
  expect(codes(host)).toEqual([COMMAND, `${COMMAND} && bun test`])
  expect(localStorage.getItem(COMMAND_FORMAT_KEY)).toBe("off")
})

test.each<[string, ReactNode]>([
  ["one that reads well already", <CommandBlock command={SHORT} />],
  ["one the model is still writing", <Streaming value><CommandBlock command={COMMAND} /></Streaming>],
])("%s shows as written with no switch", (_name, block) => {
  const host = mount(block)
  expect(host.querySelector(FORMAT_BUTTON)).toBeNull()
  expect(codes(host)[0]).not.toContain("\n")
})

test("copying a laid out command copies it as written", async () => {
  const write = spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined)
  try {
    const host = mount(<CommandBlock command={COMMAND} />)
    await act(async () => host.querySelector<HTMLButtonElement>(COPY_BUTTON)!.click())
    expect(write).toHaveBeenCalledWith(COMMAND)
  } finally {
    write.mockRestore()
  }
})
