import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { AUTOMATION_CONTROL, AUTOMATION_FEATURE, WORKFLOW_CONTROL, WORKFLOW_FEATURE } from "@/acp/controls"
import { ARM_LABEL, AUTOMATIONS_LABEL, DISARM_LABEL, PAUSE_ALL_LABEL, RESUME_ALL_LABEL, RUN_ACTION_LABELS, WORKFLOWS_LABEL } from "@/controls/model"
import { StoreContext } from "@/store"
import { AUTOMATION_STATES, CANCEL_RUN, NO_AUTOMATIONS, NO_WORKFLOWS } from "#web/controls/model"
import ControlsPanel from "#web/controls/panel"
import { listing, opened, SESSION } from "#web/test/owner-agent"

const PAUSED = { run_id: "run-1", display_name: "Review", status: "paused", revision: 4, pause_message: "Waiting for input" }
const FAILED = { run_id: "run-2", display_name: "Publish", status: "failed", revision: 8, error: "No output", outbox_pending: true }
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

test("Cancel in the run menu asks first; dismissing sends nothing and confirming cancels only that run", async () => {
  const { agent, close } = await mount(WORKFLOW_FEATURE, WORKFLOW_CONTROL, { kind: "runs", detail: [PAUSED] })
  const [row] = rows("workflow-run")
  const cancel = request("cancel", { runId: PAUSED.run_id })
  expect(named(row!, "button", RUN_ACTION_LABELS.cancel)).toBeUndefined()

  for (const choice of [RUN_ACTION_LABELS.cancel, CANCEL_RUN]) {
    await press(named(await menu(row!), '[role="menuitem"]', RUN_ACTION_LABELS.cancel)!)
    expect(agent.requests(WORKFLOW_CONTROL)).not.toContainEqual(cancel)
    await press(named(document.querySelector('[role="alertdialog"]')!, "button", choice)!)
  }
  expect(agent.requests(WORKFLOW_CONTROL)).toContainEqual(cancel)
  expect(close).not.toHaveBeenCalled()
})

test("Resume and Acknowledge are direct actions, and acknowledgement sends the displayed revision", async () => {
  const { agent } = await mount(WORKFLOW_FEATURE, WORKFLOW_CONTROL, { kind: "runs", detail: [PAUSED, FAILED] })
  const [paused, failed] = rows("workflow-run")
  expect(paused!.textContent).toContain(PAUSED.pause_message)
  expect(failed!.textContent).toContain(FAILED.error)
  await press(named(paused!, "button", RUN_ACTION_LABELS.resume)!)
  await press(named(failed!, "button", RUN_ACTION_LABELS.ack)!)
  expect(agent.requests(WORKFLOW_CONTROL)).toContainEqual(request("resume", { runId: PAUSED.run_id }))
  expect(agent.requests(WORKFLOW_CONTROL)).toContainEqual(request("ack", { runId: FAILED.run_id, revision: FAILED.revision }))
})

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

test.each([
  [WORKFLOWS_LABEL, WORKFLOW_FEATURE, WORKFLOW_CONTROL, { kind: "runs", detail: [] }, NO_WORKFLOWS],
  [AUTOMATIONS_LABEL, AUTOMATION_FEATURE, AUTOMATION_CONTROL, { kind: "automations", detail: [] }, NO_AUTOMATIONS],
])("%s with nothing listed says so in one line, with no field or menu", async (title, feature, method, answer, empty) => {
  await mount(feature, method, answer)
  const section = document.querySelector(`section[aria-label="${title}"]`)!
  expect(section.textContent).toContain(empty)
  expect(section.querySelector('select, [aria-haspopup="menu"]')).toBeNull()
})
