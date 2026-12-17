import { afterEach, describe, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { listedChild } from "@/chat/children/session"
import { toolKey } from "@/chat/draft"
import { emptySession } from "@/chat/reducer"
import type { Ask, ChatSession, ToolItem } from "@/chat/types"
import { NO_HOOK_WATCH } from "@/acp/controls"
import { HOOKS_LABEL, needsApprovalText } from "@/controls/model"
import type { SessionStatus } from "@/events/stream"
import type { Task } from "@/orchestration/model"
import { NO_CONTROLS, StoreContext, type AppStore } from "@/store"
import { ownerText } from "@/chat/shell-view"
import { ActivityChips, ACTIVITY_TITLE, failedText, moreText, OpenHooks, runningText, WAITING_LABEL } from "#web/status/activity-chips"
import { quietStore } from "#web/test/seat"
import { runAt } from "@/test/transcript"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const SESSION = "parent"
const FIRST = "child-1"
const SECOND = "child-2"
const FIRST_LABEL = "Fix the parser"
const SECOND_LABEL = "Review the change"
const UNLISTED = 2
const FOREGROUND_CALL = "call-fg"
const COMMAND_LINE = "make test"
const COMMAND = `${COMMAND_LINE}\nmake lint`

let root: Root | null = null
let host: HTMLElement | null = null

afterEach(() => {
  act(() => root?.unmount())
  host?.remove()
  root = null
  host = null
})

function question(requestId: number, subagentId: string): Ask {
  return { kind: "question", requestId, nativeId: `question-${requestId}`, message: "Which?", questions: [], source: null, subagentId }
}

function status(more: Partial<SessionStatus> = {}): SessionStatus {
  return { session: SESSION, state: null, subagents: [], more: 0, holder: null, ...more }
}

function child(id: string, label: string) {
  return { ...listedChild({ task_id: id, invocation_id: id, label, state: "running", kind: "agent", created_at: 0 } as Task), id, label }
}

function shellCall(callId: string, command: string): ToolItem {
  const call = { title: command, toolName: "shell", kind: "execute" as const, ...runAt("in_progress"), content: [], rawInput: { command }, rawOutput: null, subagentId: null }
  return { type: "tool", key: toolKey(callId), id: callId, early: null, call }
}

function seeded(session: Partial<ChatSession>, told: SessionStatus = status()): AppStore {
  const store = quietStore()
  store.setState({ sessions: { [SESSION]: { ...emptySession(SESSION, null), ...session } }, statuses: { [SESSION]: told } })
  return store
}

function render(store: AppStore, openHooks: () => void = () => undefined): HTMLElement {
  host = document.createElement("div")
  document.body.append(host)
  root = createRoot(host)
  act(() =>
    root!.render(
      <StoreContext value={store}>
        <OpenHooks value={openHooks}>
          <ActivityChips sessionId={SESSION} />
        </OpenHooks>
      </StoreContext>
    )
  )
  return host
}

function byTestId(testId: string): HTMLElement {
  const found = document.querySelector<HTMLElement>(`[data-testid="${testId}"]`)
  if (found === null) throw new Error(`no ${testId}`)
  return found
}

describe("the activity chips", () => {
  test("shows nothing while the session runs and waits on nothing", () => {
    expect(render(seeded({})).querySelector('[data-testid="activity-row"]')).toBeNull()
  })

  test("counts the running subagents, lists those it can name and how many more, and opens one", async () => {
    const store = seeded({ subagents: [child(FIRST, FIRST_LABEL)] }, status({ subagents: [{ id: FIRST, name: FIRST_LABEL, started_at_ms: 1, background: true }], more: UNLISTED }))
    const openChild = mock()
    store.setState({ openChild })
    render(store)
    expect(byTestId("activity-chip-running").textContent).toContain(String(1 + UNLISTED))
    expect(byTestId("activity-summary").textContent).toContain(runningText(1 + UNLISTED))

    await act(async () => byTestId("activity-chip-running").click())
    expect(byTestId("activity-agent").textContent).toContain(FIRST_LABEL)
    expect(byTestId("activity-agent").querySelector("[data-mode]")?.getAttribute("data-mode")).toBe("background")
    expect(document.body.textContent).toContain(moreText(UNLISTED))

    act(() => byTestId("activity-agent").click())
    expect(openChild).toHaveBeenCalledWith(SESSION, FIRST)
  })

  test("lists the running shells with their mode, command, owner and state, and opens one", async () => {
    const running_shells = [{ call_id: FOREGROUND_CALL }, { call_id: "call-bg", subagent: FIRST, task: "shell-1", started_at_ms: 1 }]
    const store = seeded({ subagents: [child(FIRST, FIRST_LABEL)], entities: { [toolKey(FOREGROUND_CALL)]: shellCall(FOREGROUND_CALL, COMMAND) } }, status({ shells: 2, running_shells }))
    const openShell = mock()
    store.setState({ openShell })
    render(store)

    await act(async () => byTestId("activity-chip-shells").click())
    const [foreground, background] = document.querySelectorAll<HTMLElement>('[data-testid="activity-shell"]')
    expect(foreground.querySelector("[data-mode]")?.getAttribute("data-mode")).toBe("foreground")
    expect(foreground.querySelector(".font-mono")?.textContent).toBe(COMMAND_LINE)
    expect(background.querySelector("[data-mode]")?.getAttribute("data-mode")).toBe("background")
    expect(background.textContent).toContain(ownerText(FIRST_LABEL))

    act(() => background.click())
    expect(openShell).toHaveBeenCalledWith(SESSION, { callId: "call-bg", lane: FIRST, taskId: "shell-1" })
  })

  const asking: { name: string; asks: Ask[]; opened: string[][]; listed: number }[] = [
    { name: "one asking subagent opens from the chip", asks: [question(1, FIRST), question(2, FIRST)], opened: [[SESSION, FIRST]], listed: 0 },
    { name: "several asking subagents list first", asks: [question(1, FIRST), question(2, SECOND)], opened: [], listed: 2 },
  ]
  test.each(asking)("$name", async ({ asks, opened, listed }) => {
    const store = seeded({ subagents: [child(FIRST, FIRST_LABEL), child(SECOND, SECOND_LABEL)], asks })
    const openChild = mock()
    store.setState({ openChild })
    render(store)
    expect(byTestId("activity-chip-waiting").textContent).toContain(WAITING_LABEL)
    expect(byTestId("activity-summary").textContent).toContain(ACTIVITY_TITLE)

    await act(async () => byTestId("activity-chip-waiting").click())
    expect(openChild.mock.calls).toEqual(opened)
    expect(document.querySelectorAll('[data-testid="activity-waiting-child"]')).toHaveLength(listed)
  })

  test("names the armed hooks and failed firings not yet seen, and opens them in the controls", () => {
    const store = seeded({})
    store.setState({ sessionControls: { [SESSION]: { ...NO_CONTROLS, hooks: { ...NO_HOOK_WATCH, armed: 2, failed: ["fire-1"], seen: 0 } } } })
    const openHooks = mock()
    render(store, openHooks)
    const chip = byTestId("activity-chip-hooks")
    expect(chip.textContent).toBe(`${HOOKS_LABEL}2${failedText(1)}`)
    expect(byTestId("activity-summary").textContent).toContain(failedText(1))

    act(() => chip.click())
    expect(openHooks).toHaveBeenCalledTimes(1)
  })

  test("a hook that needs approval keeps the chip up, amber, with none armed", () => {
    const store = seeded({})
    store.setState({ sessionControls: { [SESSION]: { ...NO_CONTROLS, hooks: { ...NO_HOOK_WATCH, armed: 0, needsApproval: 1 } } } })
    render(store, mock())
    const chip = byTestId("activity-chip-hooks")
    expect(chip.textContent).toBe(`${HOOKS_LABEL}${needsApprovalText(1)}`)
    expect(chip.className).toContain("text-amber")
  })
})
