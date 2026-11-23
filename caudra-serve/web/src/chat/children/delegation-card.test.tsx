import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { afterEach, describe, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TASK_QUEUE_FEATURE } from "@/acp/controls"
import { toolKey } from "@/chat/draft"
import { emptySession, reduce } from "@/chat/reducer"
import { GUIDANCE_CAME_BACK, type ReturnedGuidance } from "@/composer/task-lanes"
import type { Ask, ChatSession, Subagent, ToolItem } from "@/chat/types"
import { createAppStore, StoreContext, type AppStore } from "@/store"

import { DelegationCard, SHOWN_STEPS } from "./delegation-card"
import { applyLive, newConversation, type ChildConversation } from "@/chat/children/reconcile"
import { ParentContext } from "./source"
import { delegationKey } from "@/chat/children/session"
import { BACKGROUND_CHILD, BRIEF, CANCEL_SUBAGENT, CHILD_DETAILS, CHILD_STATES, earlierSteps, ENDINGS, GUIDANCE_QUEUED, IN_BACKGROUND, NEEDS_ANSWER, OPEN_CONVERSATION, STOP_KEEPS, STOPPING, thinkingText, tokensText, toolCountText } from "@/chat/children/words"
import { fixedTranscript, ServicesContext, TranscriptContext, type ChatServices } from "@/chat/transcript"
import { BACKGROUND_FEATURE } from "@/orchestration/model"

const PARENT = "parent"
const CHILD = "tsk_find-the-callers"
const GRANDCHILD = "read-the-tests"
const DELEGATING_CALL = "delegate"
const NESTED_CALL = "delegate-deeper"
const MODEL = "scripted/scripted"
const THINKING = "high"
const TOKENS = 1_200
const LONG_CHILD_STEPS = 200
const ERROR = "The model refused the request."
const RESULT = "Three callers, all in `src/chat`."
const REPORT = "Halfway through the callers."
const BRIEF_TEXT = "List every caller of `reduce`."
const GUIDANCE = "Look in the tests too."
const ASKED_CALL = "edit"
const ACTIVITY = "Reading the callers"
const NOW = 1_000
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const subagent = (overrides: Partial<Subagent> = {}): Subagent => ({
  id: CHILD,
  label: "Find the callers",
  state: "working",
  tokens: TOKENS,
  activity: null,
  error: null,
  model: MODEL,
  thinking: THINKING,
  startedAt: NOW,
  childSessionId: `${PARENT}/${CHILD}`,
  parentToolCallId: DELEGATING_CALL,
  ...overrides,
})

function call(id: string, toolName: string, rawInput: Record<string, unknown>): SessionUpdate {
  return { sessionUpdate: "tool_call", toolCallId: id, title: toolName, status: "completed", rawInput, _meta: { caudra: { toolName } } } as SessionUpdate
}

function conversation(subagentId: string, calls: readonly SessionUpdate[]): ChildConversation {
  return calls.reduce(
    (held, update) => applyLive(held, { type: "update", update }, NOW),
    newConversation(subagentId, `${PARENT}/${subagentId}`, null, false),
  )
}

const readFile = (index: number) => call(`read-${index}`, "file_read", { filePath: `file-${index}.ts` })

function appStore() {
  return createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
  })
}

function cardTree(store: AppStore, child: Subagent, conversations: Record<string, ChildConversation>, others: Subagent[] = [], delegations: Record<string, string> = {}, asks: Ask[] = [], item?: ToolItem) {
  const session: ChatSession = { ...emptySession(PARENT, null), subagents: [child, ...others], childConversations: conversations, delegations: { [DELEGATING_CALL]: child.id, ...delegations }, asks }
  const parent = { sessionId: PARENT, subscribe: () => () => undefined, get: () => session }
  return (
    <StoreContext value={store}>
      <ParentContext value={parent}>
        <DelegationCard subagentId={child.id} item={item} />
      </ParentContext>
    </StoreContext>
  )
}

/** Shows `tree` live, and the card it draws. */
function mounted(tree: ReactNode): HTMLElement {
  const host = document.createElement("div")
  document.body.append(host)
  const root = createRoot(host)
  roots.push(root)
  act(() => root.render(tree))
  return host.querySelector<HTMLElement>('[data-testid="delegation-card"]')!
}

/** The card of `child`, over a parent that knows these children and conversations. */
function card(child: Subagent, conversations: Record<string, ChildConversation>, others: Subagent[] = [], delegations: Record<string, string> = {}, asks: Ask[] = []): HTMLElement {
  return mounted(cardTree(appStore(), child, conversations, others, delegations, asks))
}

/** Opens the card's Details, and returns what it folds. */
function unfold(shown: HTMLElement): HTMLElement {
  const fold = shown.querySelector<HTMLDetailsElement>(":scope > .delegation-body > details")!
  expect(fold.querySelector("summary")!.textContent).toBe(CHILD_DETAILS)
  act(() => {
    fold.open = true
    fold.dispatchEvent(new Event("toggle"))
  })
  return fold
}

/** The card of `child`, shown live over a session that lists `waiting` guidance for it. */
function guidedCard(child: Subagent, waiting: string[], returned: ReturnedGuidance[] = []): HTMLElement {
  const store = appStore()
  store.getState().patchControls(PARENT, { features: [TASK_QUEUE_FEATURE] })
  const items = waiting.map((id) => ({ id, text: GUIDANCE, editing: false, lane: "steer" as const, fromAgent: false }))
  store.getState().receiveTaskQueues(PARENT, [{ taskId: child.id, revision: 1, delivery: "separate", items }])
  store.getState().returnGuidance(PARENT, child.id, returned)
  return mounted(cardTree(store, child, {}))
}

/** The card of `child`, shown live over a ready session that can move children to the background, whose stops it records, under the call `item` where given. */
function liveCard(child: Subagent, conversations: Record<string, ChildConversation> = {}, item?: ToolItem): { shown: HTMLElement; stops: string[][] } {
  const store = appStore()
  const stops: string[][] = []
  const session = { ...emptySession(PARENT, null), readiness: "ready", subagents: [child] } as const
  store.setState({ sessionControls: { [PARENT]: { features: [BACKGROUND_FEATURE] } }, sessions: { [PARENT]: session } } as never)
  const services: ChatServices = {
    sessionId: PARENT,
    stopChild: async (...args) => void stops.push(args),
  }
  const transcript = fixedTranscript(item === undefined ? session : { ...session, entities: { [item.key]: item } })
  const shown = mounted(<ServicesContext value={services}><TranscriptContext value={transcript}>{cardTree(store, child, conversations, [], {}, [], item)}</TranscriptContext></ServicesContext>)
  return { shown, stops }
}

/** What the card's menu offers, opening it where it has one. */
async function menuItems(shown: HTMLElement): Promise<string[]> {
  const trigger = shown.querySelector<HTMLElement>('[data-testid="child-menu"]')
  if (trigger === null) return []
  await act(async () => void trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  return [...document.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent ?? "")
}

/** What the card of `child` says it runs on and used, under its summary or, unfolded, its details. */
function facts(child: Subagent, conversations: Record<string, ChildConversation> = {}): (string | null)[] {
  const { shown } = liveCard(child, conversations)
  unfold(shown)
  return [...shown.querySelectorAll(":scope > .delegation-body .child-facts > span")].map((fact) => fact.textContent)
}
const summaryFacts = (root: HTMLElement) => root.querySelector(".delegation-summary > .child-facts")?.textContent ?? null
const standing = (root: HTMLElement) => root.querySelector('.delegation-head [data-testid="delegation-status"]')!.textContent
const activity = (root: HTMLElement) => root.querySelector('[data-testid="delegation-activity"]')?.textContent ?? null
const permission = (childSessionId?: string): Ask => ({
  kind: "permission",
  requestId: "asked",
  toolCall: { toolCallId: ASKED_CALL, title: "Edit the build" },
  options: [],
  ...(childSessionId === undefined ? {} : { childSessionId }),
})
const steps = (root: HTMLElement) => [...root.querySelectorAll<HTMLElement>('ol[data-depth="0"] > [data-testid="delegation-step"]')]

describe("a delegation card", () => {
  test("a running child says its state, a clock, and what it does now, and folds its model, thinking, calls and tokens with a row per call naming what it worked on", () => {
    const shown = card(subagent(), { [CHILD]: conversation(CHILD, [readFile(1), readFile(2)]) })

    expect(shown.dataset.state).toBe("working")
    expect(standing(shown)).toBe(CHILD_STATES.working)
    expect(shown.querySelector('[data-testid="clock"]')).not.toBeNull()
    expect(steps(shown)).toEqual([])
    expect(facts(subagent(), { [CHILD]: conversation(CHILD, [readFile(1), readFile(2)]) })).toEqual([MODEL, thinkingText(THINKING), toolCountText(2), tokensText(TOKENS)])
    unfold(shown)
    expect(steps(shown).map((step) => step.querySelector(".tool-target")!.textContent)).toEqual(["file-1.ts", "file-2.ts"])
  })

  test.each<[string, Partial<Subagent>, string | null]>([
    ["says what it says it does", { activity: ACTIVITY }, ACTIVITY],
    ["says nothing once it ended", { activity: ACTIVITY, state: "completed" }, null],
  ])("a child with an activity of its own %s", (_, overrides, said) => {
    expect(activity(card(subagent(overrides), { [CHILD]: conversation(CHILD, [readFile(1)]) }))).toBe(said)
  })

  test.each<[string, Partial<Subagent>, boolean]>([
    ["a running child folds what it runs on and used", {}, false],
    ["an ended child says what it ran on and used in place of what it did", { state: "completed", durationMs: 2_000 }, true],
  ])("%s", (_, overrides, said) => {
    const shown = card(subagent(overrides), { [CHILD]: conversation(CHILD, [readFile(1)]) })

    expect(summaryFacts(shown) !== null).toBe(said)
  })

  test("a running child that says nothing of what it does names its latest call", () => {
    expect(activity(card(subagent(), { [CHILD]: conversation(CHILD, [readFile(1), readFile(2)]) }))).toEndWith("file-2.ts")
  })

  test("what it does now and the way to the conversation lead the card, and the rest stays folded", () => {
    const { shown } = liveCard(subagent(), { [CHILD]: conversation(CHILD, [readFile(1)]) })
    const body = [...shown.querySelector(".delegation-body")!.children].map((part) => part.className.split(" ")[0])

    expect(body).toEqual(["delegation-summary", "tool-details"])
    expect(shown.querySelector(".delegation-summary button")!.textContent).toBe(OPEN_CONVERSATION)
    expect(shown.querySelector(".child-facts")).toBeNull()
  })

  test.each(["off", "none"])("a child whose thinking is %s leaves thinking unsaid", (thinking) => {
    expect(facts(subagent({ thinking }))).toEqual([MODEL, tokensText(TOKENS)])
  })

  test("a running child whose start the page never learned shows no time rather than a clock from zero", () => {
    const shown = card(subagent({ startedAt: undefined, durationMs: 40 }), {})

    expect(shown.querySelector('[data-testid="clock"]')).toBeNull()
    expect(shown.querySelector(".delegation-head .tool-clock")!.textContent).toBe("")
  })

  test("the brief folds under its name", () => {
    const brief = unfold(card(subagent({ prompt: BRIEF_TEXT }), {})).querySelector(".delegation-brief details")!

    expect(brief.querySelector("summary")!.textContent).toBe(BRIEF)
    expect(brief.hasAttribute("open")).toBe(false)
  })

  test.each([
    ["an ask of the child", [permission(`${PARENT}/${CHILD}`)], {}, NEEDS_ANSWER],
    ["an ask at the call that started it", [permission()], { parentToolCallId: ASKED_CALL }, NEEDS_ANSWER],
    ["a stop it has not answered", [], {}, STOPPING],
    ["guidance it has not taken", [], { stopping: undefined }, GUIDANCE_QUEUED],
    ["a move to the background", [], { stopping: undefined, queuedGuidance: undefined, background: true }, IN_BACKGROUND],
  ] as const)("a working child with %s says so before anything below it", (_, asks, overrides, word) => {
    const shown = card(subagent({ stopping: true, queuedGuidance: [{ id: 1, text: GUIDANCE }], ...overrides }), {}, [], {}, [...asks])

    expect(standing(shown)).toBe(word)
  })

  test.each<[string, Partial<Subagent>, string[], string]>([
    ["guidance its task lists", {}, ["g1"], GUIDANCE_QUEUED],
    ["none left once its task read what was queued", { queuedGuidance: [{ id: 1, text: GUIDANCE }] }, [], CHILD_STATES.working],
  ])("a working child of a session that lists task guidance says so by %s", (_, overrides, waiting, word) => {
    expect(standing(guidedCard(subagent(overrides), waiting))).toBe(word)
  })

  test.each<[string, ReturnedGuidance[], string | null]>([
    ["says so", [{ id: "g1", text: GUIDANCE, edited: false }], GUIDANCE_CAME_BACK],
    ["says nothing", [], null],
  ])("a child whose unread guidance came back %s", (_, returned, note) => {
    const shown = guidedCard(subagent({ state: "stopped" }), [], returned)

    expect(shown.querySelector('[data-testid="guidance-came-back"]')?.textContent ?? null).toBe(note)
  })

  test.each<[string, string | undefined]>([
    ["names no session", undefined],
    ["names the delegating child's session", `${PARENT}/${CHILD}`],
  ])("an ask of a child its child started is an ask the card waits on, where the server %s", (_name, parentSessionId) => {
    const nested = call(NESTED_CALL, "task", { description: "Read the tests" })
    const conversations = { [CHILD]: conversation(CHILD, [nested]), [GRANDCHILD]: conversation(GRANDCHILD, []) }
    const grandchild = subagent({ id: GRANDCHILD, label: "Read the tests", childSessionId: `${PARENT}/${GRANDCHILD}`, parentToolCallId: NESTED_CALL, parentSessionId })

    const shown = card(subagent(), conversations, [grandchild], { [delegationKey(PARENT, parentSessionId, NESTED_CALL)]: GRANDCHILD }, [permission(`${PARENT}/${GRANDCHILD}`)])

    expect(standing(shown)).toBe(NEEDS_ANSWER)
    expect(shown.querySelector(".delegation-head")!.getAttribute("data-tone")).toBe("attention")
  })

  test.each<[string, string | undefined, string | undefined, string]>([
    ["at its call in the delegating child's session", `${PARENT}/${CHILD}`, `${PARENT}/${CHILD}`, NEEDS_ANSWER],
    ["at a call of the same id on the root", `${PARENT}/${CHILD}`, undefined, CHILD_STATES.working],
    ["on the root, from a server that names no session", undefined, undefined, NEEDS_ANSWER],
  ])("a nested child waits on a fallback ask %s as its server places it", (_name, parentSessionId, askedIn, word) => {
    const grandchild = subagent({ id: GRANDCHILD, childSessionId: `${PARENT}/${GRANDCHILD}`, parentToolCallId: ASKED_CALL, parentSessionId })

    expect(standing(card(grandchild, {}, [subagent()], {}, [permission(askedIn)]))).toBe(word)
  })

  test("a finished child folds its result under Details, under the name of its ending, with what it used", () => {
    const shown = card(subagent({ state: "completed", output: RESULT, durationMs: 2_000 }), {})

    expect(standing(shown)).toBe(CHILD_STATES.completed)
    expect(shown.querySelector('[data-testid="delegation-ending"]')).toBeNull()
    const ending = unfold(shown).querySelector('[data-testid="delegation-ending"]')!
    expect(ending.getAttribute("data-ending")).toBe(ENDINGS.result)
    expect(ending.querySelector("summary")!.textContent).toBe(ENDINGS.result)
    expect(ending.querySelector("details")!.hasAttribute("open")).toBe(false)
    expect(facts(subagent({ state: "completed", output: RESULT, durationMs: 2_000 })).at(-1)).toEqual(tokensText(TOKENS))
  })

  test("a child that ended on a blocker says so in a warning, its blocker open above the fold", () => {
    const shown = card(subagent({ state: "completed", blocked: true, output: RESULT }), {})

    expect(standing(shown)).toBe(ENDINGS.blocked)
    expect(shown.querySelector(".delegation-head")!.getAttribute("data-tone")).toBe("warning")
    expect(shown.querySelector(':scope > .delegation-body > [data-testid="delegation-ending"] details')!.hasAttribute("open")).toBe(true)
  })

  test("a working child folds the latest report it sent as an update", () => {
    const shown = card(subagent({ reports: ["Started.", REPORT] }), {})

    expect(unfold(shown).querySelector('[data-testid="delegation-ending"]')!.getAttribute("data-ending")).toBe(ENDINGS.update)
  })

  test("a failed child reads as failed and shows its error without unfolding", () => {
    const shown = card(subagent({ state: "failed", error: ERROR, durationMs: 2_000 }), {})

    expect(standing(shown)).toBe(CHILD_STATES.failed)
    expect(shown.querySelector(".delegation-head")!.getAttribute("data-tone")).toBe("failed")
    expect(shown.querySelector(':scope > .delegation-body > [data-testid="delegation-error"]')!.textContent).toBe(ERROR)
  })

  test("a stopped child is stopped, never failed", () => {
    const shown = card(subagent({ state: "stopped", durationMs: 2_000 }), {})

    expect(standing(shown)).toBe(CHILD_STATES.stopped)
    expect(shown.querySelector(".delegation-head")!.hasAttribute("data-tone")).toBe(false)
    expect(shown.querySelector('[data-testid="clock"]')).toBeNull()
  })

  test.each([SHOWN_STEPS + 2, LONG_CHILD_STEPS])("of %d steps, lists only the latest and counts the earlier ones", (count) => {
    const calls = Array.from({ length: count }, (_, index) => readFile(index))
    const shown = card(subagent(), { [CHILD]: conversation(CHILD, calls) })
    unfold(shown)

    expect(steps(shown)).toHaveLength(SHOWN_STEPS)
    expect(shown.querySelector(".delegation-earlier")!.textContent).toBe(earlierSteps(count - SHOWN_STEPS))
    expect(steps(shown)[0].querySelector(".tool-target")!.textContent).toBe(`file-${count - SHOWN_STEPS}.ts`)
  })

  test("lists the steps of a child its child started under the call that started it", () => {
    const nested = call(NESTED_CALL, "task", { description: "Read the tests" })
    const conversations = { [CHILD]: conversation(CHILD, [nested]), [GRANDCHILD]: conversation(GRANDCHILD, [readFile(1)]) }
    const shown = card(subagent(), conversations, [subagent({ id: GRANDCHILD, label: "Read the tests" })], { [NESTED_CALL]: GRANDCHILD })
    unfold(shown)

    const [delegating] = steps(shown)
    expect(delegating.querySelector('ol[data-depth="1"] [data-testid="delegation-step"] .tool-target')!.textContent).toBe("file-1.ts")
  })

  test.each<[string, Partial<Subagent>, string[]]>([
    ["a running child keeps its stop and its move to the background in its menu", {}, [CANCEL_SUBAGENT, BACKGROUND_CHILD]],
    ["a child asked to stop offers neither again", { stopping: true }, []],
    ["a child that ended has no menu", { state: "completed" }, []],
  ])("%s", async (_, overrides, offered) => {
    const { shown } = liveCard(subagent(overrides))

    expect(shown.querySelector(".delegation-actions > button")!.textContent).toBe(OPEN_CONVERSATION)
    expect(await menuItems(shown)).toEqual(offered)
  })

  test("a card in place of its call keeps one menu, the call's, led by stopping the child and moving it to the background", async () => {
    const item = reduce(emptySession(PARENT, null), [{ type: "update", update: call(DELEGATING_CALL, "task", { description: "Find the callers" }) }]).entities[toolKey(DELEGATING_CALL)] as ToolItem
    const { shown } = liveCard(subagent(), {}, item)

    expect(shown.querySelectorAll('[data-testid="child-menu"]')).toHaveLength(1)
    expect((await menuItems(shown)).slice(0, 2)).toEqual([CANCEL_SUBAGENT, BACKGROUND_CHILD])
  })

  test("stopping a child from its card asks first, and stops it only once confirmed", async () => {
    const { shown, stops } = liveCard(subagent())
    await menuItems(shown)

    act(() => document.querySelector<HTMLElement>('[data-testid="stop-child"]')!.click())
    expect(stops).toEqual([])
    expect(document.querySelector('[role="alertdialog"]')!.textContent).toContain(STOP_KEEPS.subagent)

    await act(async () => document.querySelector<HTMLElement>('[data-testid="confirm-stop-child"]')!.click())
    expect(stops).toEqual([[CHILD, "subagent"]])
  })

  test("a call that is not a delegation never nests a child, even one sharing its id", () => {
    const conversations = { [CHILD]: conversation(CHILD, [readFile(1)]), [GRANDCHILD]: conversation(GRANDCHILD, [readFile(2)]) }
    const shown = card(subagent(), conversations, [], { "read-1": GRANDCHILD })

    expect(shown.querySelector('ol[data-depth="1"]')).toBeNull()
  })
})
