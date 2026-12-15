import { afterEach, beforeEach, expect, mock, test } from "bun:test"
import { act, useState } from "react"
import { toast } from "sonner"

import { SELF_NODE } from "@/lib/node"
import type { TerminalInfo } from "@/terminal/api"
import { toastsFromNow } from "#web/test/toasts"
import { mountInApp, unmountAll } from "#web/workbench/source-control/testing"
import { NO_COMPUTER_DROPS, useTerminalDrop } from "./use-terminal-drop"

const TERMINAL_ID = 5
const SCREEN = '[data-testid="drop-screen"]'
const OVERLAY_TITLE = "Drop to upload here"
const GUEST: TerminalInfo = { id: TERMINAL_ID, cwd: "/home/ubuntu", command: null, exited: false, computer: "dev" }
const HOST: TerminalInfo = { id: TERMINAL_ID, cwd: "/srv/elsewhere", command: null, exited: false }

let shown = toastsFromNow()
beforeEach(() => { shown = toastsFromNow() })
afterEach(() => { unmountAll(); toast.dismiss() })

function Screen({ typed }: { typed: (text: string) => void }) {
  const [screen, setScreen] = useState<HTMLElement | null>(null)
  const drop = useTerminalDrop(screen, TERMINAL_ID, SELF_NODE, typed)
  return <div ref={setScreen} data-testid="drop-screen">{drop}</div>
}

/** Dispatches a drag event of `type` carrying a file on the terminal's screen, and answers whether the page took it. */
function drag(type: string): boolean {
  const event = new Event(type, { bubbles: true, cancelable: true })
  Object.defineProperty(event, "dataTransfer", { value: { types: ["Files"], dropEffect: "none", files: [], items: [] } })
  act(() => void document.querySelector(SCREEN)!.dispatchEvent(event))
  return event.defaultPrevented
}

test.each([
  ["a computer's terminal turns files away, keeping the browser from opening them", GUEST, false],
  ["a terminal of this server offers to upload them", HOST, true],
])("%s", async (_, terminal, offered) => {
  const typed = mock((_text: string) => undefined)
  await mountInApp(<Screen typed={typed} />, (store) => store.setState({ terminals: [terminal] }))

  expect(drag("dragenter")).toBe(true)
  expect(document.body.textContent?.includes(OVERLAY_TITLE)).toBe(offered)
  expect(drag("drop")).toBe(true)
  await act(async () => undefined)

  expect(shown().some((entry) => "title" in entry && entry.title === NO_COMPUTER_DROPS)).toBe(!offered)
  expect(typed).not.toHaveBeenCalled()
})
