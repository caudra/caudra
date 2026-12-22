import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { afterEach, describe, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TASK_QUEUE_FEATURE } from "@/acp/controls"
import { toolKey } from "@/chat/draft"
import { emptySession, reduce } from "@/chat/reducer"
import { GUIDANCE_CAME_BACK, type ReturnedGuidance } from "@/composer/task-lanes"
import type { BatchEntry, CodeCall, ToolPreview } from "@/acp/structured"
import { STRUCTURED_OUTPUT_TOOL } from "@/chat/tools/output-schema"
import { childCallId } from "@/chat/child-calls"
import { ARGUMENTS_CHANGED, PROVENANCE_LABELS, STATE_LABELS } from "@/chat/tools/model"
import { toolEntry } from "@/chat/tools/registry"
import type { Ask, ChatEvent, ChatSession, Subagent, ToolItem } from "@/chat/types"
import { createAppStore, StoreContext, type AppStore } from "@/store"

import { DelegationCard, OPENS_CHILD, RETURNING_LINES, SHOWN_STEPS } from "./delegation-card"
import { Nest } from "#web/chat/tools/nesting"
import { applyLive, newConversation, type ChildConversation } from "@/chat/children/reconcile"
import { ParentContext } from "./source"
import { delegationKey } from "@/chat/children/session"
import { BACKGROUND_CHILD, BRIEF, CANCEL_SUBAGENT, CHILD_DETAILS, CHILD_STATES, earlierSteps, ENDINGS, GUIDANCE_QUEUED, IN_BACKGROUND, NEEDS_ANSWER, OPEN_CONVERSATION, OUTPUT_SCHEMA, PHASE_WORDS, returnsText, STOP_KEEPS, STOPPING, STRUCTURED, thinkingText, tokensText, toolCountText } from "@/chat/children/words"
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
const THOUGHT_TITLE = "Tracing the callers"
const BATCH_CALL = "batch"
const BATCH_ENTRIES: BatchEntry[] = [
  { tool: "file_read", effect: "read_only", summary: "src/chat/reducer.ts", status: "Success" },
  { tool: "shell", effect: "mutating", summary: "cargo test", status: "Error" },
  { tool: "file_grep", effect: "read_only", summary: "reduce(", status: "Running" },
]
const BATCH_VERBS = toolEntry(null, "batch").verbs!
const HOSTED_TASK: CodeCall = { server: "caudra", tool: "task", title: "Read the tests", input: {}, status: "running", hosted: { tool: "task", effect: "orchestrator" } }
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

function conversation(subagentId: string, steps: readonly (SessionUpdate | ChatEvent)[]): ChildConversation {
  return steps.reduce(
    (held, step) => applyLive(held, "sessionUpdate" in step ? { type: "update", update: step } : step, NOW),
    newConversation(subagentId, `${PARENT}/${subagentId}`, null, false),
  )
}

const readFile = (index: number) => call(`read-${index}`, "file_read", { filePath: `file-${index}.ts` })
const said = (sessionUpdate: "user_message_chunk" | "agent_message_chunk" | "agent_thought_chunk", messageId: string, text: string) => ({ sessionUpdate, messageId, content: { type: "text", text } }) as SessionUpdate
const thought = (messageId: string, title?: string) => said("agent_thought_chunk", messageId, title === undefined ? "Weighing it." : `**${title}**\n\nWeighing it.`)
const batched = (index: number, entry: BatchEntry, id = BATCH_CALL): ChatEvent => ({ type: "structured", notification: { sessionId: `${PARENT}/${CHILD}`, runId: 1, event: { type: "batch_progress", id, index, entry } } as never })
/** An open batch of `entries`, each as its progress said it. */
const batchRun = (entries: readonly BatchEntry[], id = BATCH_CALL) => [{ ...call(id, "batch", {}), status: "in_progress" } as SessionUpdate, ...entries.map((entry, index) => batched(index, entry, id))]
const nestedSteps = (row: HTMLElement) => [...row.querySelectorAll<HTMLElement>(':scope > ol[data-calls] > [data-testid="delegation-step"]')]
function toggleCalls(row: HTMLElement) {
  const button = row.querySelector<HTMLButtonElement>(":scope > button[aria-expanded]")!
  act(() => button.click())
  return nestedSteps(row)
}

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

function panel(shown: HTMLElement, name: string): HTMLElement {
  const selected = shown.querySelector('[role="tab"][aria-selected="true"]')!
  expect(selected.textContent).toBe(name)
  const active = shown.querySelector<HTMLElement>('[role="tabpanel"]:not([hidden])')!
  expect(selected.getAttribute("aria-controls")).toBe(active.id)
  expect(active.getAttribute("aria-labelledby")).toBe(selected.id)
  return active
}

function selectTab(shown: HTMLElement, name: string): HTMLElement {
  const tab = [...shown.querySelectorAll<HTMLElement>('[role="tab"]')].find((item) => item.textContent === name)!
  act(() => tab.focus())
  return panel(shown, name)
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

function facts(child: Subagent, conversations: Record<string, ChildConversation> = {}): (string | null)[] {
  const { shown } = liveCard(child, conversations)
  return [...selectTab(shown, CHILD_DETAILS).querySelectorAll(".child-facts > span")].map((fact) => fact.textContent)
}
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
const delegation = (input: Record<string, unknown>) =>
  reduce(emptySession(PARENT, null), [{ type: "update", update: call(DELEGATING_CALL, "task", { description: "Find the callers", ...input }) }]).entities[toolKey(DELEGATING_CALL)] as ToolItem
const OUTPUT_SCHEMA_VALUE = { type: "object", properties: { answer: { type: "string" }, files: { type: "array" } }, required: ["answer"] }
const SCHEMA_FIELDS = "answer*, files[]"
const RESULT_CALL = "returned"
const RESULT_LINES = Array.from({ length: RETURNING_LINES + 2 }, (_, index) => `  "line${index}": ${index},`)
const NO_PREVIEW: ToolPreview = { preview: null, size: null, body: null, roster: null, todos: null, patch: null, delegations: [], complete: false }
const resultUpdate = (meta: Record<string, unknown>, sessionUpdate: "tool_call" | "tool_call_update" = "tool_call_update", status?: string) =>
  ({ sessionUpdate, toolCallId: RESULT_CALL, ...(status === undefined ? {} : { status }), _meta: { caudra: { toolName: STRUCTURED_OUTPUT_TOOL, ...meta } } }) as SessionUpdate
const returningSteps = [resultUpdate({ stage: "drafting" }, "tool_call"), resultUpdate({ preview: { ...NO_PREVIEW, body: RESULT_LINES.join("\n") } })]
const returned = resultUpdate({ stage: null, output: { Plain: { text: "Result recorded." } } }, "tool_call_update", "completed")

describe("a delegation card", () => {
  test("a running child shows state, clock, model and recent calls, with thinking and usage in Details", () => {
    const shown = card(subagent(), { [CHILD]: conversation(CHILD, [readFile(1), readFile(2)]) })

    expect(shown.dataset.state).toBe("working")
    expect(standing(shown)).toBe(CHILD_STATES.working)
    expect(shown.querySelector('[data-testid="clock"]')).not.toBeNull()
    expect(shown.querySelector(".delegation-model")!.textContent).toBe(MODEL)
    expect(shown.querySelector(".child-facts")).toBeNull()
    expect(facts(subagent(), { [CHILD]: conversation(CHILD, [readFile(1), readFile(2)]) })).toEqual([thinkingText(THINKING), toolCountText(2), tokensText(TOKENS)])
    expect(steps(shown).map((step) => step.querySelector(".tool-target")!.textContent)).toEqual(["file-1.ts", "file-2.ts"])
  })

  test.each<[string, Partial<Subagent>, string | null]>([
    ["says what it says it does", { activity: ACTIVITY }, ACTIVITY],
    ["says nothing once it ended", { activity: ACTIVITY, state: "completed" }, null],
  ])("a child with an activity of its own %s", (_, overrides, said) => {
    expect(activity(card(subagent(overrides), { [CHILD]: conversation(CHILD, [readFile(1)]) }))).toBe(said)
  })

  test("a nested card shows a batch and its calls in Activity and summarizes it in Details", () => {
    const shown = mounted(<Nest>{cardTree(appStore(), subagent(), { [CHILD]: conversation(CHILD, batchRun(BATCH_ENTRIES)) })}</Nest>)
    expect(shown.dataset.nested).toBe("true")
    expect(toggleCalls(steps(panel(shown, "Activity"))[0])).toHaveLength(BATCH_ENTRIES.length)
    expect(activity(shown)).toBeNull()
    selectTab(shown, CHILD_DETAILS)
    expect(activity(shown)).toContain(BATCH_VERBS.present)
    expect(steps(shown)).toEqual([])
    expect(steps(selectTab(shown, "Activity"))).toHaveLength(1)
  })

  test("the focusable task name opens its conversation without changing tabs", () => {
    const store = appStore()
    const child = subagent()
    const shown = mounted(cardTree(store, child, {}))
    const title = shown.querySelector<HTMLButtonElement>(`button[${OPENS_CHILD}="${CHILD}"]`)!
    expect(title.textContent).toBe(child.label)
    expect(title.getAttribute("aria-label")).toBe(OPEN_CONVERSATION)
    title.focus()
    expect(document.activeElement).toBe(title)
    expect(shown.hasAttribute("aria-current")).toBe(false)
    act(() => title.click())
    expect(shown.getAttribute("aria-current")).toBe("true")
    panel(shown, "Activity")
  })

  test.each(["off", "none"])("a child whose thinking is %s leaves thinking unsaid", (thinking) => {
    expect(facts(subagent({ thinking }))).toEqual([tokensText(TOKENS)])
  })

  test("a running child whose start the page never learned shows no time rather than a clock from zero", () => {
    const shown = card(subagent({ startedAt: undefined, durationMs: 40 }), {})

    expect(shown.querySelector('[data-testid="clock"]')).toBeNull()
    expect(shown.querySelector(".delegation-head .tool-clock")!.textContent).toBe("")
  })

  test.each([[40, ""], [1_200, "1.2s"]])("a child that ran %d ms says %p", (durationMs, said) => {
    expect(card(subagent({ state: "completed", durationMs }), {}).querySelector(".delegation-head .tool-clock")!.textContent).toBe(said)
  })

  test("the four tabs show empty states when the child has no data", () => {
    const shown = card(subagent({ thinking: undefined, tokens: 0 }), {})
    expect([...shown.querySelectorAll('[role="tab"]')].map((tab) => tab.textContent)).toEqual(["Activity", BRIEF, CHILD_DETAILS, "Results"])
    expect(panel(shown, "Activity").textContent).toBe("No steps yet.")
    expect(selectTab(shown, BRIEF).textContent).toBe("No brief available.")
    expect(selectTab(shown, CHILD_DETAILS).textContent).toBe("No details available.")
    expect(selectTab(shown, "Results").textContent).toBe("No results yet.")
  })

  test.each(["Activity", BRIEF, CHILD_DETAILS])("completion from %s follows Activity but preserves inspection", (tab) => {
    const store = appStore()
    const child = subagent({ prompt: BRIEF_TEXT })
    const shown = mounted(cardTree(store, child, {}))
    const root = roots.at(-1)!
    expect(selectTab(shown, BRIEF).querySelector("code")!.textContent).toBe("reduce")
    selectTab(shown, tab)
    act(() => root.render(cardTree(store, { ...child, state: "completed", output: RESULT }, {})))
    panel(shown, tab === "Activity" ? "Results" : tab)
    expect(selectTab(shown, "Results").querySelector("code")!.textContent).toBe("src/chat")
    expect(selectTab(shown, "Activity").textContent).toBe("No steps recorded.")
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
    const badge = shown.querySelector('.delegation-head .tool-mark > .tool-state[role="img"]')!
    expect(badge.getAttribute("aria-label")).toBe(word)
    expect(badge.querySelector(word === NEEDS_ANSWER ? ".lucide-hand" : word === STOPPING ? ".lucide-square" : ".tool-spinner")).not.toBeNull()
  })

  test("Activity shows the delivered guidance between calls, not the initial brief", () => {
    const child = subagent({ state: "working" })
    const steps = conversation(child.id, [said("user_message_chunk", "initial", "Brief"), readFile(1), said("user_message_chunk", "guide", GUIDANCE), readFile(2)])
    const shown = card(child, { [child.id]: steps })
    const rows = panel(shown, "Activity").querySelectorAll('[data-testid="delegation-step"]')
    expect(rows.length).toBe(3)
    expect(rows[1].textContent).toContain(PHASE_WORDS.guidance.done)
    expect(rows[1].textContent).toContain(GUIDANCE)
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

  test("a finished child mounts with one rendered Markdown result and usage in Details", () => {
    const shown = card(subagent({ state: "completed", output: RESULT, durationMs: 2_000 }), {})

    expect(standing(shown)).toBe(CHILD_STATES.completed)
    expect(shown.querySelector(".delegation-model")!.textContent).toBe(MODEL)
    const ending = panel(shown, "Results").querySelector('[data-testid="delegation-ending"]')!
    expect(ending.getAttribute("data-ending")).toBe(ENDINGS.result)
    expect(ending.querySelector("code")!.textContent).toBe("src/chat")
    expect(shown.textContent!.split("Three callers")).toHaveLength(2)
    expect(selectTab(shown, CHILD_DETAILS).textContent).toContain(tokensText(TOKENS))
  })

  test("the delegating call's decision stays visible across tabs", () => {
    const item = delegation({})
    const { shown } = liveCard(subagent(), {}, {
      ...item,
      decisions: [{ subject: item.id, feature: "task", label: "check", chip: "checking", state: "pending", since: NOW }],
    })
    for (const tab of ["Activity", BRIEF, CHILD_DETAILS, "Results"]) {
      selectTab(shown, tab)
      expect(shown.querySelectorAll(".delegation-progress .decision-chips")).toHaveLength(1)
    }
  })

  test("a blocker stays visible exactly once on every tab", () => {
    const shown = card(subagent({ state: "completed", blocked: true, output: RESULT }), { [CHILD]: conversation(CHILD, [readFile(1)]) })

    expect(standing(shown)).toBe(ENDINGS.blocked)
    expect(shown.querySelector(".delegation-head .tool-state[data-problem] .lucide-triangle-alert")).not.toBeNull()
    expect(shown.querySelector(".delegation-head")!.getAttribute("data-tone")).toBe("warning")
    for (const tab of ["Results", "Activity", BRIEF, CHILD_DETAILS]) {
      selectTab(shown, tab)
      expect(shown.querySelectorAll('[data-testid="delegation-ending"] code')).toHaveLength(1)
    }
  })

  test("a working child shows its latest report as an update in Results", () => {
    const shown = card(subagent({ reports: ["Started.", REPORT] }), {})

    const update = selectTab(shown, "Results").querySelector('[data-testid="delegation-ending"]')!
    expect(update.getAttribute("data-ending")).toBe(ENDINGS.update)
    expect(update.textContent).toContain(REPORT)
  })

  test("a failed child shows its error even outside Results", () => {
    const shown = card(subagent({ state: "failed", error: ERROR, durationMs: 2_000 }), { [CHILD]: conversation(CHILD, [readFile(1)]) })
    expect(panel(shown, "Results").textContent).toBe("No results returned.")
    selectTab(shown, BRIEF)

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
    expect(steps(shown)).toHaveLength(10)
    expect(shown.querySelector(".delegation-earlier")!.textContent).toBe(earlierSteps(count - SHOWN_STEPS))
    expect(steps(shown)[0].querySelector(".tool-target")!.textContent).toBe(`file-${count - SHOWN_STEPS}.ts`)
  })

  test.each<[string, Partial<Subagent>, string]>([
    ["a working child draws the phase it is in last, in the present", {}, PHASE_WORDS.thought.now],
    ["an ended child draws every phase in the past", { state: "completed", durationMs: 2_000 }, PHASE_WORDS.thought.done],
  ])("%s, after its thoughts, calls and replies in order", (_, overrides, last) => {
    const history = [thought("first", THOUGHT_TITLE), readFile(1), said("agent_message_chunk", "reply", RESULT), thought("second")]
    const shown = card(subagent(overrides), { [CHILD]: conversation(CHILD, history) })
    selectTab(shown, "Activity")
    const rows = steps(shown).map((step) => [step.dataset.phase ?? null, step.querySelector(".tool-verb")!.textContent, step.querySelector(".tool-target")!.textContent])
    expect(rows.map(([kind]) => kind)).toEqual(["thought", null, "reply", "thought"])
    expect(rows.map(([, verb]) => verb).filter((_, index) => index !== 1)).toEqual([PHASE_WORDS.thought.done, PHASE_WORDS.reply.done, last])
    expect(rows.map(([, , target]) => target)).toEqual([THOUGHT_TITLE, "file-1.ts", "", ""])
    expect(steps(shown).filter((step) => step.dataset.now !== undefined)).toHaveLength(last === PHASE_WORDS.thought.now ? 1 : 0)
  })

  test("ten large batches take ten rows until the reader opens one", () => {
    const entries = Array.from({ length: 8 }, () => BATCH_ENTRIES[0])
    const events = Array.from({ length: SHOWN_STEPS + 1 }, (_, index) => batchRun(entries, `batch-${index}`)).flat()
    const shown = card(subagent(), { [CHILD]: conversation(CHILD, events) })
    const rows = shown.querySelectorAll('[data-testid="delegation-step"]')
    expect(rows).toHaveLength(SHOWN_STEPS)
    expect(toggleCalls(steps(shown)[0])).toHaveLength(entries.length)
    expect(shown.querySelectorAll("ol[data-calls]")).toHaveLength(1)
  })

  test("a batch lists each call it runs under it, with how each stands", () => {
    const shown = card(subagent(), { [CHILD]: conversation(CHILD, batchRun(BATCH_ENTRIES)) })
    const [row] = steps(shown)
    expect(row.dataset.displaced).toBeUndefined()
    expect(nestedSteps(row)).toHaveLength(0)
    expect(row.textContent).toContain("3 calls")
    expect(row.textContent).toContain("1 failed")
    expect(row.textContent).toContain("1 running")
    expect(toggleCalls(row).map((step) => step.querySelector(".tool-mark > .tool-state")?.getAttribute("aria-label"))).toEqual([STATE_LABELS.succeeded, STATE_LABELS.failed, STATE_LABELS.running])
    expect(row.querySelector(":scope > .tool-header .tool-verb")!.textContent).toBe(BATCH_VERBS.present)
    expect(nestedSteps(row).map((step) => [step.dataset.status, step.querySelector(".tool-target")!.textContent])).toEqual([
      ["succeeded", BATCH_ENTRIES[0].summary],
      ["failed", BATCH_ENTRIES[1].summary],
      ["running", BATCH_ENTRIES[2].summary],
    ])
    expect(toggleCalls(row)).toHaveLength(0)
  })

  test("an open batch a thought took the place of says it in the past with no state, and its calls keep theirs", () => {
    const shown = card(subagent(), { [CHILD]: conversation(CHILD, [...batchRun(BATCH_ENTRIES), thought("after")]) })
    const [batch, latest] = steps(shown)
    expect(batch.dataset.displaced).toBe("true")
    expect(batch.querySelector(":scope > .tool-header .tool-verb")!.textContent).toBe(BATCH_VERBS.past)
    expect(batch.querySelector(":scope > .tool-header .tool-mark > .tool-icon:only-child")).not.toBeNull()
    expect(latest.querySelector(".tool-mark > .tool-icon + .tool-state .tool-spinner")).not.toBeNull()
    expect(toggleCalls(batch).map((step) => step.dataset.status)).toEqual(["succeeded", "failed", "running"])
    expect([latest.dataset.now, latest.querySelector(".tool-verb")!.textContent]).toEqual(["true", PHASE_WORDS.thought.now])
  })

  test.each<[string, BatchEntry, (string | null)[]]>([
    ["started early carries its chip", { ...BATCH_ENTRIES[0], provenance: "early" }, ["succeeded", PROVENANCE_LABELS.early, null]],
    ["kept with changed arguments says so, and that how it ended is not known", { ...BATCH_ENTRIES[1], provenance: "adopted", revised: true }, ["unknown", null, ARGUMENTS_CHANGED]],
  ])("a call of a batch %s", (_, entry, said) => {
    const shown = card(subagent(), { [CHILD]: conversation(CHILD, batchRun([entry])) })
    const [nested] = toggleCalls(steps(shown)[0])
    expect([nested.dataset.status ?? null, nested.querySelector('[data-chip="early"]')?.textContent ?? null, nested.querySelector(".tool-qualifier")?.textContent ?? null]).toEqual(said)
  })

  test.each<[string, BatchEntry, string]>([
    ["a batch", { tool: "task", effect: "orchestrator", summary: "Read the tests", status: "Running" }, childCallId(BATCH_CALL, 0)],
    ["a snippet in a batch", { tool: "code", effect: "orchestrator", summary: "Read the tests", status: "Running", output: { Code: { code: "await task()", outcome: { status: "running" }, calls: [HOSTED_TASK] } } }, childCallId(childCallId(BATCH_CALL, 0), 0)],
  ])("a child that %s started lists its steps under the call that started it", (_, entry, startedBy) => {
    const conversations = { [CHILD]: conversation(CHILD, batchRun([entry, BATCH_ENTRIES[0]])), [GRANDCHILD]: conversation(GRANDCHILD, [readFile(1)]) }
    const shown = card(subagent(), conversations, [subagent({ id: GRANDCHILD, label: "Read the tests" })], { [startedBy]: GRANDCHILD })
    const [delegating, sibling] = toggleCalls(steps(shown)[0])
    const starter = entry.tool === "task" ? delegating : toggleCalls(delegating)[0]
    expect(starter.querySelector(':scope > ol[data-depth="1"] [data-testid="delegation-step"] .tool-target')!.textContent).toBe("file-1.ts")
    expect(sibling.querySelector('ol[data-depth="1"]')).toBeNull()
  })

  test("a reply and a compaction draw no icon of their own, as in the TUI", () => {
    const compacted: ChatEvent = { type: "structured", notification: { sessionId: `${PARENT}/${CHILD}`, runId: 1, event: { type: "compaction_done" } } as never }
    const shown = card(subagent(), { [CHILD]: conversation(CHILD, [thought("first"), said("agent_message_chunk", "reply", RESULT), compacted]) })
    expect(steps(shown).map((step) => [step.dataset.phase, !!step.querySelector(".tool-mark")!.querySelector(".tool-icon")])).toEqual([["thought", true], ["reply", false], ["compaction", false]])
  })

  test("the window counts every earlier step, while the facts count only calls", () => {
    const history = Array.from({ length: SHOWN_STEPS }, (_, index) => [thought(`thought-${index}`), readFile(index)]).flat()
    const conversations = { [CHILD]: conversation(CHILD, history) }
    const shown = card(subagent(), conversations)
    expect(steps(shown)).toHaveLength(SHOWN_STEPS)
    expect(shown.querySelector(".delegation-earlier")!.textContent).toBe(earlierSteps(SHOWN_STEPS))
    expect(facts(subagent(), conversations)).toContain(toolCountText(SHOWN_STEPS))
  })

  test("lists the steps of a child its child started under the call that started it", () => {
    const nested = call(NESTED_CALL, "task", { description: "Read the tests" })
    const conversations = { [CHILD]: conversation(CHILD, [nested]), [GRANDCHILD]: conversation(GRANDCHILD, [readFile(1)]) }
    const shown = card(subagent(), conversations, [subagent({ id: GRANDCHILD, label: "Read the tests" })], { [NESTED_CALL]: GRANDCHILD })
    const [delegating] = steps(shown)
    expect(delegating.querySelector('ol[data-depth="1"] [data-testid="delegation-step"] .tool-target')!.textContent).toBe("file-1.ts")
  })

  test.each<[string, Partial<Subagent>, string[]]>([
    ["a running child keeps its stop and its move to the background in its menu", {}, [CANCEL_SUBAGENT, BACKGROUND_CHILD]],
    ["a child asked to stop offers neither again", { stopping: true }, []],
    ["a child that ended has no menu", { state: "completed" }, []],
  ])("%s", async (_, overrides, offered) => {
    const { shown } = liveCard(subagent(overrides))

    expect(shown.querySelector(`button[${OPENS_CHILD}]`)!.getAttribute("aria-label")).toBe(OPEN_CONVERSATION)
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

  test.each<[string, Record<string, unknown>, string | null]>([
    ["a child asked for a structured result wears a badge and names its fields", { output_schema: OUTPUT_SCHEMA_VALUE }, returnsText(SCHEMA_FIELDS)],
    ["a child asked for no shape has neither", {}, null],
  ])("%s", (_, input, returns) => {
    const { shown } = liveCard(subagent(), {}, delegation(input))

    expect(shown.querySelector('[data-testid="delegation-returns"]')).toBeNull()
    const details = selectTab(shown, CHILD_DETAILS)
    expect(details.querySelector(`[data-chip="${STRUCTURED}"]`)?.textContent ?? null).toBe(returns && STRUCTURED)
    expect(details.querySelector('[data-testid="delegation-returns"]')?.textContent ?? null).toBe(returns)
    if (returns) expect(details.querySelector('[data-testid="output-schema"]')!.textContent).toContain(OUTPUT_SCHEMA)
  })

  test.each<[string, Partial<Subagent>, readonly SessionUpdate[], string | null]>([
    ["a running child shows the last lines of the result it writes", {}, returningSteps, RESULT_LINES.slice(-RETURNING_LINES).join("")],
    ["an ended child shows none", { state: "completed" }, returningSteps, null],
    ["a returned result shows none", {}, [...returningSteps, returned], null],
  ])("%s", (_, overrides, steps, tail) => {
    const shown = card(subagent(overrides), { [CHILD]: conversation(CHILD, steps) })

    expect(shown.querySelector('[data-testid="delegation-returning"]')).toBeNull()
    expect(selectTab(shown, "Results").querySelector('[data-testid="delegation-returning"] code')?.textContent ?? null).toBe(tail)
  })

  test("a call that is not a delegation never nests a child, even one sharing its id", () => {
    const conversations = { [CHILD]: conversation(CHILD, [readFile(1)]), [GRANDCHILD]: conversation(GRANDCHILD, [readFile(2)]) }
    const shown = card(subagent(), conversations, [], { "read-1": GRANDCHILD })

    expect(shown.querySelector('ol[data-depth="1"]')).toBeNull()
  })
})
