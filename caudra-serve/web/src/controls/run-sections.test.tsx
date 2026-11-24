import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { AUTOMATION_CONTROL, AUTOMATION_FEATURE } from "@/acp/controls"
import { ARM_LABEL, AUTOMATIONS_LABEL, DISARM_LABEL, PAUSE_ALL_LABEL, RESUME_ALL_LABEL } from "@/controls/model"
import { StoreContext } from "@/store"
import { AUTOMATION_STATES, NO_AUTOMATIONS } from "#web/controls/model"
import ControlsPanel from "#web/controls/panel"
import { listing, opened, SESSION } from "#web/test/owner-agent"

const AUTOMATION = { name: "report", description: "Report on idle", status: null }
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

test("Arm and Disarm live in the automation menu, while Pause all and Resume all use the section menu", async () => {
  let armed = false
  const { agent, close } = await mount(AUTOMATION_FEATURE, AUTOMATION_CONTROL, ({ request }: { request: { action: string } }) => {
    if (request.action === "arm") armed = true
    if (request.action === "disarm") armed = false
    return { kind: "automations", detail: [{ ...AUTOMATION, armed: armed ? {} : null }] }
  })
  const [row] = rows("automation")
  const header = document.querySelector(`section[aria-label="${AUTOMATIONS_LABEL}"] h3`)!.parentElement!
  for (const [label, action, status] of [[ARM_LABEL, "arm", AUTOMATION_STATES.off], [DISARM_LABEL, "disarm", AUTOMATION_STATES.armed]] as const) {
    expect(row!.textContent).toContain(status)
    expect(named(row!, "button", label)).toBeUndefined()
    await press(named(await menu(row!), '[role="menuitem"]', label)!)
    expect(agent.requests(AUTOMATION_CONTROL)).toContainEqual(request(action, { name: AUTOMATION.name }))
  }
  for (const [label, action] of [[PAUSE_ALL_LABEL, "pause"], [RESUME_ALL_LABEL, "resume"]] as const) {
    await press(named(await menu(header), '[role="menuitem"]', label)!)
    expect(agent.requests(AUTOMATION_CONTROL)).toContainEqual(request(action))
  }
  expect(close).not.toHaveBeenCalled()
})

test("an empty automation list says so without a field or menu", async () => {
  await mount(AUTOMATION_FEATURE, AUTOMATION_CONTROL, { kind: "automations", detail: [] })
  const section = document.querySelector(`section[aria-label="${AUTOMATIONS_LABEL}"]`)!
  expect(section.textContent).toContain(NO_AUTOMATIONS)
  expect(section.querySelector('select, [aria-haspopup="menu"]')).toBeNull()
})
