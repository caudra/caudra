import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { HOOK_CONTROL, HOOK_FEATURE } from "@/acp/controls"
import { ARM_LABEL, DISARM_LABEL, HOOK_RULE, HOOK_STATES, HOOKS_LABEL, NO_HOOKS, PAUSE_ALL_LABEL, RESUME_ALL_LABEL } from "@/controls/model"
import { StoreContext } from "@/store"
import ControlsPanel from "#web/controls/panel"
import { listing, opened, SESSION } from "#web/test/owner-agent"

const HOOK = { name: "report", description: "Report on idle", status: null }
let root: Root
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  act(() => root.unmount())
  document.body.replaceChildren()
})

async function mount(feature: string, method: string, answer: unknown) {
  const [store, agent] = await opened(listing([feature]))
  agent.answers[method] = answer
  const close = mock(() => undefined)
  root = createRoot(document.body.appendChild(document.createElement("div")))
  await act(async () => root.render(<StoreContext value={store}><ControlsPanel sessionId={SESSION} close={close} /></StoreContext>))
  return { agent, close }
}

const rows = (testId: string) => [...document.querySelectorAll<HTMLElement>(`[data-testid="${testId}"]`)]
const named = (scope: ParentNode, selector: string, label: string) => [...scope.querySelectorAll<HTMLElement>(selector)].find((node) => node.textContent === label)
const request = (action: string, fields = {}) => ({ sessionId: SESSION, request: { action, ...fields } })

async function press(node: HTMLElement) {
  await act(async () => {
    node.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }))
    node.click()
  })
}

async function menu(scope: ParentNode) {
  const trigger = scope.querySelector<HTMLElement>('[aria-haspopup="menu"]')!
  await act(async () => void trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  return document.querySelector('[role="menu"]')!
}

test("Arm and Disarm live in the hook menu, while Pause all and Resume all use the section menu", async () => {
  let armed = false
  const { agent, close } = await mount(HOOK_FEATURE, HOOK_CONTROL, ({ request }: { request: { action: string } }) => {
    if (request.action === "arm") armed = true
    if (request.action === "disarm") armed = false
    return { kind: "hooks", detail: [{ ...HOOK, armed: armed ? {} : null }] }
  })
  const [row] = rows("hook")
  const header = document.querySelector(`section[aria-label="${HOOKS_LABEL}"] h3`)!.parentElement!
  for (const [label, action, status] of [[ARM_LABEL, "arm", HOOK_STATES.off.label], [DISARM_LABEL, "disarm", HOOK_STATES.armed.label]] as const) {
    expect(row!.textContent).toContain(status)
    expect(named(row!, "button", label)).toBeUndefined()
    await press(named(await menu(row!), '[role="menuitem"]', label)!)
    expect(agent.requests(HOOK_CONTROL)).toContainEqual(request(action, { name: HOOK.name }))
  }
  for (const [label, action] of [[PAUSE_ALL_LABEL, "pause"], [RESUME_ALL_LABEL, "resume"]] as const) {
    await press(named(await menu(header), '[role="menuitem"]', label)!)
    expect(agent.requests(HOOK_CONTROL)).toContainEqual(request(action))
  }
  expect(close).not.toHaveBeenCalled()
})

test("an empty hook list says so without a field or menu", async () => {
  await mount(HOOK_FEATURE, HOOK_CONTROL, { kind: "hooks", detail: [] })
  const section = document.querySelector(`section[aria-label="${HOOKS_LABEL}"]`)!
  expect(section.textContent).toContain(NO_HOOKS)
  expect(section.textContent).toContain(HOOK_RULE)
  expect(section.querySelector('select, [aria-haspopup="menu"]')).toBeNull()
})

const STOPPED = "needs approval: armed under yolo"

test("a hook stopped for approval shows that state and why", async () => {
  await mount(HOOK_FEATURE, HOOK_CONTROL, { kind: "hooks", detail: [{ ...HOOK, armed: null, availability: { kind: "needs_approval", reason: STOPPED } }] })
  const [row] = rows("hook")
  expect(row!.textContent).toContain(HOOK_STATES.needsApproval.label)
  expect(row!.textContent).toContain(STOPPED)
})
