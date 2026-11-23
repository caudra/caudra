import { afterEach, describe, expect, test } from "bun:test"
import { act, useState } from "react"
import { createRoot, type Root } from "react-dom/client"

import { emptySession } from "@/chat/reducer"
import type { Readiness, Subagent } from "@/chat/types"
import { BACKGROUND_FEATURE, type BackgroundAnswer } from "@/orchestration/model"
import { createAppStore, StoreContext } from "@/store"
import { listing, opened, SESSION, until } from "#web/test/owner-agent"

import { useBackgroundAction } from "./background-child"
import { BACKGROUND_CHILD, BACKGROUND_FAILED, BACKGROUND_WHILE_STOPPING, BACKGROUNDING_CHILD, CHILD_STATES, ENDINGS, notRunningText } from "@/chat/children/words"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PARENT = "parent"
const REFUSED = "only an agent task moves to the background"
const BACKGROUND_METHOD = "_caudra/task/background"
const SPAWNED = "_caudra/subagent/spawned"
const CHILD: Subagent = { id: "tsk_find-the-callers", label: "Find the callers", state: "working", tokens: null, activity: null, error: null }

const mounted: Root[] = []
afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function Said({ sessionId, subagentId }: { sessionId: string; subagentId: string }) {
  const [said, say] = useState<string | null>(null)
  const action = useBackgroundAction(sessionId, subagentId, say)
  return (
    <>
      {action && (
        <button type="button" disabled={action.disabled} onClick={action.onSelect}>
          {action.label}
        </button>
      )}
      {said && <p role="alert">{said}</p>}
    </>
  )
}

function shown({ row = {}, features = [BACKGROUND_FEATURE], readiness = "ready", answered = () => Promise.resolve({ outcome: "backgrounded" }) }: {
  row?: Partial<Subagent>
  features?: string[]
  readiness?: Readiness
  answered?: () => Promise<BackgroundAnswer | null>
}) {
  const store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
  const asks: string[][] = []
  store.setState({
    sessionControls: { [PARENT]: { features } },
    sessions: { [PARENT]: { ...emptySession(PARENT, null), readiness, subagents: [{ ...CHILD, ...row }] } },
    backgroundChild: (...args: string[]) => {
      asks.push(args)
      return answered()
    },
  } as never)
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <StoreContext value={store}>
        <Said sessionId={PARENT} subagentId={CHILD.id} />
      </StoreContext>,
    ),
  )
  const button = () => container.querySelector("button")
  const alert = () => container.querySelector('[role="alert"]')?.textContent ?? null
  return { button, alert, asks }
}

describe("moving a child to the background", () => {
  test.each<[string, Parameters<typeof shown>[0], boolean]>([
    ["is offered for a running child of a session that can", {}, true],
    ["is not offered by a session without the feature", { features: [] }, false],
    ["is not offered for a child already in the background", { row: { background: true } }, false],
    ["is not offered for a child asked to stop", { row: { stopping: true } }, false],
    ["is not offered for a child that ended", { row: { state: "completed" } }, false],
    ["is not offered by a session that takes no requests yet", { readiness: "loading" }, false],
  ])("%s", (_name, setup, offered) => {
    expect(shown(setup).button()?.textContent ?? null).toBe(offered ? BACKGROUND_CHILD : null)
  })

  test.each<[string, () => Promise<BackgroundAnswer | null>, string | null]>([
    ["a move", () => Promise.resolve({ outcome: "backgrounded" }), null],
    ["a stop under way", () => Promise.resolve({ outcome: "cancelling" }), BACKGROUND_WHILE_STOPPING],
    ["a child that ended", () => Promise.resolve({ outcome: "not_running", status: "succeeded" }), notRunningText(CHILD_STATES.completed)],
    ["a child that ended blocked", () => Promise.resolve({ outcome: "not_running", status: "blocked" }), notRunningText(ENDINGS.blocked)],
    ["a child that was stopped", () => Promise.resolve({ outcome: "not_running", status: "cancelled" }), notRunningText(CHILD_STATES.stopped)],
    ["a child left in its turn", () => Promise.resolve({ outcome: "not_running", status: "running" }), BACKGROUND_FAILED],
    ["an earlier ask still out", () => Promise.resolve(null), null],
    ["a refusal", () => Promise.reject(new Error(REFUSED)), REFUSED],
    ["a refusal without a reason", () => Promise.reject("gone"), BACKGROUND_FAILED],
  ])("asks the parent's session once, and after %s says so", async (_name, answered, said) => {
    const { button, alert, asks } = shown({ answered })

    await act(async () => button()!.click())

    expect(asks).toEqual([[PARENT, CHILD.id]])
    expect(alert()).toBe(said)
  })

  test("while the ask is out it says so and takes no second click", () => {
    const { button } = shown({ row: { backgrounding: true } })

    expect(button()!.textContent).toBe(BACKGROUNDING_CHILD)
    expect(button()!.disabled).toBe(true)
  })
})

describe("the store's ask to move a child", () => {
  async function working(answer?: unknown) {
    const agent = listing([BACKGROUND_FEATURE])
    if (answer !== undefined) agent.answers[BACKGROUND_METHOD] = answer
    const [store] = await opened(agent)
    agent.push({ method: SPAWNED, params: { sessionId: SESSION, subagentId: CHILD.id, description: CHILD.label } })
    const row = () => store.getState().sessions[SESSION]!.subagents.find((candidate) => candidate.id === CHILD.id)
    await until(() => row() !== undefined)
    return { store, agent, row }
  }

  test("is sent once while it is out, and the answer settles the child", async () => {
    const { store, agent, row } = await working()

    const first = store.getState().backgroundChild(SESSION, CHILD.id)
    await until(() => row()?.backgrounding === true)
    const second = await store.getState().backgroundChild(SESSION, CHILD.id)
    const asked = agent.received.find((request) => request.method === BACKGROUND_METHOD)!
    agent.push({ id: asked.id, result: { outcome: "backgrounded" } })
    await first
    await until(() => row()?.backgrounding === undefined)

    expect(second).toBeNull()
    expect(agent.requests(BACKGROUND_METHOD)).toEqual([{ sessionId: SESSION, taskId: CHILD.id }])
    expect(row()?.background).toBe(true)
  })

  test.each<[string, unknown]>([
    ["a stop under way", { outcome: "cancelling" }],
    ["a child that ended", { outcome: "not_running", status: "succeeded" }],
  ])("after %s, leaves the child as it was", async (_name, answer) => {
    const { store, row } = await working(answer)

    await store.getState().backgroundChild(SESSION, CHILD.id)
    await until(() => row()?.backgrounding === undefined)

    expect(row()?.background).toBeUndefined()
    expect(row()?.state).toBe("working")
  })
})
