import { expect, test } from "bun:test"

import {
  HOOK_FIRED,
  HOOKS_LISTED,
  CANCEL_IDLE_TEXT,
  CANCEL_NOT_ISSUED_TEXT,
  CANCEL_STALE_TEXT,
  DEFERRED_ANSWER,
  MAX_FAILED_FIRINGS,
  NO_HOOK_WATCH,
  NO_RUNTIME,
  QUESTION_DECLINED_REPLY,
  QUESTION_DEFERRED_REPLY,
  QUESTION_DISMISSED_REPLY,
  QUEUE_EDITING_TEXT,
  QUEUE_REFUSAL_TEXTS,
  QUEUE_UNCHANGED_TEXT,
  QUEUE_STALE_TEXT,
  TASK_QUEUE_REFUSAL_TEXTS,
  TASK_QUEUE_STALE_TEXT,
  answeredText,
  applyRuntimeEvent,
  hookList,
  hookState,
  cancelOutcome,
  cancelText,
  controllerLabel,
  controllerOf,
  forkOffer,
  goalText,
  heardFiring,
  listedHooks,
  hookChanged,
  firingLine,
  firingList,
  HOOK_NOTICE,
  HOOK_FIRINGS,
  nativeQuestionSchema,
  ownerQueueChangedSchema,
  queueMutationSchema,
  queueOutcomeText,
  questionReply,
  restoreText,
  sawFailures,
  runIdOf,
  secretReply,
  hubSecretReply,
  sessionFeatureList,
  taskQueueChangedSchema,
  taskQueueMutationSchema,
  taskQueueOutcomeText,
  unseenFailures,
  type QueueOutcome,
  type TaskQueueOutcome,
} from "@/acp/controls"

const SESSION = "ses_0vkjvr2phecyyz4a0pmkzqbyq8"
const RUN = 7
const NEXT_RUN = 8
const REVISION = 3
const WEB = { id: "web-1", label: "Web" }
const TITLE = "Pick a deploy target"
const SECRET_NAME = "DEPLOY_TOKEN"
const MODEL = "anthropic/claude-sonnet"
const GOAL = "ship the release"
const PROMPT_QUEUE_ADOPTED_LISTING_CHANGED = {
  sessionId: SESSION,
  revision: REVISION,
  delivery: "batch",
  items: [
    { id: 1, messageId: "m1", lane: "submitted", controller: null, summary: "fix the build", editing: false },
    { id: 2, messageId: "m2", lane: "steer", controller: WEB, summary: "use the cache", editing: true },
    { id: 3, messageId: null, lane: "compact", controller: null, summary: "/compact", editing: false },
  ],
}
const SESSION_NATIVE_QUESTION = {
  sessionId: SESSION,
  question: {
    request_id: "q-1",
    questions: [
      { question: TITLE, header: "", options: [], multiple: false, answer: { kind: "secret", name: SECRET_NAME } },
      {
        question: TITLE,
        header: "",
        options: [],
        multiple: false,
        answer: { kind: "boolean" },
        optional: true,
      },
    ],
    source: { source: "mcp", server: "shell", message: TITLE },
    delivery: { kind: "deferrable" },
  },
  subagentId: null,
}
const TASK = "task-1"
const CALL = "call-question-1"
const REPLY_NOTE = "use the staging cluster"
const TASK_GUIDANCE_CHANGED = {
  sessionId: SESSION,
  taskId: TASK,
  revision: REVISION,
  delivery: "separate",
  items: [
    { id: "g1", text: "stop after the tests", editing: false, lane: "replacing", fromAgent: false },
    { id: "g2", text: "check the docs", editing: true, lane: "steer", fromAgent: false },
    { id: "g3", text: "report back", editing: false, lane: "steer", fromAgent: true },
  ],
}
const STRUCTURED_RUNTIME_EVENTS = {
  autopilotEngaged: { type: "autopilot", event: "engaged", engagement: 1, goal: GOAL },
  goalEvaluating: { type: "goal_evaluating", evaluation: 2 },
  goalWaiting: { type: "goal_waiting", evaluations: 2, attempt: 1, limit: 3, delay_ms: 1000 },
  settingsChanged: { type: "settings_changed", model: MODEL },
  memoryChanged: { type: "memory_changed" },
}

test("a session lists its own controls, and one that lists none reads as null", () => {
  expect(sessionFeatureList({ caudra: { features: ["queue/lanes", "session/cancel"] } })).toEqual(["queue/lanes", "session/cancel"])
  expect(sessionFeatureList({ caudra: {} })).toBeNull()
  expect(sessionFeatureList({ caudra: { features: "queue" } })).toBeNull()
  expect(sessionFeatureList(undefined)).toBeNull()
})

test("an update names its run and the controller that sent it", () => {
  const meta = { caudra: { runId: RUN, controller: WEB } }

  expect(runIdOf(meta)).toBe(RUN)
  expect(controllerOf(meta)).toEqual(WEB)
  expect(runIdOf({ caudra: { runId: -1 } })).toBeNull()
  expect(controllerOf({ caudra: { controller: { id: WEB.id } } })).toBeNull()
})

test("an owner's queue change parses every lane and who queued each entry", () => {
  const parsed = ownerQueueChangedSchema.parse(PROMPT_QUEUE_ADOPTED_LISTING_CHANGED)

  expect(parsed).toEqual(PROMPT_QUEUE_ADOPTED_LISTING_CHANGED as typeof parsed)
  expect(parsed.items.map((item) => controllerLabel(item.controller))).toEqual(["TUI", WEB.label, "TUI"])
})

test("a client queue change reads as no owner queue", () => {
  expect(ownerQueueChangedSchema.safeParse({ sessionId: SESSION, items: [] }).success).toBe(false)
})

test.each<[QueueOutcome, string | null]>([
  [{ status: "applied" }, null],
  [{ status: "stale", expectedRevision: REVISION, actualRevision: REVISION + 1 }, QUEUE_STALE_TEXT],
  [{ status: "notApplied", reason: "beingEdited", id: 2 }, QUEUE_EDITING_TEXT],
  [{ status: "notApplied", reason: "crossesCompact" }, QUEUE_REFUSAL_TEXTS.crossesCompact],
  [{ status: "notApplied", reason: "worktreeRemoved" }, QUEUE_UNCHANGED_TEXT],
  [{ status: "notApplied" }, null],
  [{ status: "notApplied", reason: null }, null],
])("a queue mutation answered %p shows %p", (outcome, text) => {
  const parsed = queueMutationSchema.parse({ outcome, queue: { revision: REVISION, delivery: "separate", items: [] } })

  expect(queueOutcomeText(parsed.outcome)).toBe(text)
})

test.each([
  ["a listing", TASK_GUIDANCE_CHANGED],
  ["an ended task giving guidance back", { ...TASK_GUIDANCE_CHANGED, items: [], ended: true, withdrawn: [{ id: "g2", text: "check the docs" }] }],
])("a task guidance change parses as %s", (_, changed) => {
  expect(taskQueueChangedSchema.parse(changed)).toEqual(changed as ReturnType<typeof taskQueueChangedSchema.parse>)
})

test.each([
  ["a lane only the owner's queue has", { ...TASK_GUIDANCE_CHANGED, items: [{ ...TASK_GUIDANCE_CHANGED.items[0], lane: "queue" }] }],
  ["a number for an id", { ...TASK_GUIDANCE_CHANGED, items: [{ ...TASK_GUIDANCE_CHANGED.items[0], id: 1 }] }],
  ["no task", { ...TASK_GUIDANCE_CHANGED, taskId: undefined }],
])("a task guidance change with %s reads as none", (_, changed) => {
  expect(taskQueueChangedSchema.safeParse(changed).success).toBe(false)
})

test.each<[TaskQueueOutcome, string | null]>([
  [{ status: "applied" }, null],
  [{ status: "stale", expectedRevision: REVISION, actualRevision: REVISION + 1 }, TASK_QUEUE_STALE_TEXT],
  [{ status: "notApplied", reason: "fromAgent" }, TASK_QUEUE_REFUSAL_TEXTS.fromAgent],
  [{ status: "notApplied", reason: "beingEdited", id: "g2" }, TASK_QUEUE_REFUSAL_TEXTS.beingEdited],
  [{ status: "notApplied", reason: "gone" }, TASK_QUEUE_REFUSAL_TEXTS.gone],
  [{ status: "notApplied", reason: "otherLane" }, TASK_QUEUE_REFUSAL_TEXTS.otherLane],
  [{ status: "notApplied", reason: "worktreeRemoved" }, QUEUE_UNCHANGED_TEXT],
])("a task guidance change answered %p shows %p", (outcome, text) => {
  const parsed = taskQueueMutationSchema.parse({ outcome, queue: null })

  expect(taskQueueOutcomeText(parsed.outcome)).toBe(text)
})

test.each([
  [{ status: "cancelled", runId: RUN }, null],
  [{ status: "stale", currentRunId: NEXT_RUN }, CANCEL_STALE_TEXT],
  [{ status: "stale", currentRunId: null }, CANCEL_STALE_TEXT],
  [{ status: "notIssued" }, CANCEL_NOT_ISSUED_TEXT],
  [{ status: "idle" }, CANCEL_IDLE_TEXT],
])("a fenced cancel answered %p shows %p", (cancel, text) => {
  const outcome = cancelOutcome({ _meta: { caudra: { cancel } } })

  expect(outcome).toEqual(cancel as typeof outcome)
  expect(cancelText(outcome!)).toBe(text)
})

test("a cancel answered without an outcome reads as none", () => {
  expect(cancelOutcome({})).toBeNull()
  expect(cancelOutcome(null)).toBeNull()
})

test("a fork hands its child the draft and the warning", () => {
  const draft = [{ type: "text", text: "try again" }]

  expect(forkOffer({ caudra: { fork: { draft, warning: "files differ", loadRequired: true } } })).toEqual({
    draft: draft as never,
    warning: "files differ",
    loadRequired: true,
  })
  expect(forkOffer({ caudra: { features: [] } })).toBeNull()
})

test("a native question parses as the owner sends it", () => {
  const parsed = nativeQuestionSchema.parse(SESSION_NATIVE_QUESTION)

  expect(parsed.question.questions.map((question) => question.answer?.kind)).toEqual(["secret", "boolean"])
  expect(parsed.question.questions[1].optional).toBe(true)
  expect(parsed.question.source?.server).toBe("shell")
})

test("a native question carries its call and how the agent waits for it", () => {
  const deferred = { kind: "deferred" as const, task_id: TASK, docked: false }
  const parsed = nativeQuestionSchema.parse({ ...SESSION_NATIVE_QUESTION, question: { ...SESSION_NATIVE_QUESTION.question, call_id: CALL, delivery: deferred } })

  expect(parsed.question.call_id).toBe(CALL)
  expect(parsed.question.delivery).toEqual(deferred)
})

test("a delivery this page does not know reads as none, and the question still parses", () => {
  const parsed = nativeQuestionSchema.parse({ ...SESSION_NATIVE_QUESTION, question: { ...SESSION_NATIVE_QUESTION.question, delivery: { kind: "someday" } } })

  expect(parsed.question.delivery).toBeUndefined()
  expect(parsed.question.questions).toHaveLength(2)
})

/** The shapes `QuestionReply::encode` in caudra-agent/src/types.rs writes,
 * as its `answers_with_a_note` and `a_dismissal_with_a_note` cases pin them. */
test.each<[string[][] | null, string, string]>([
  [null, "", QUESTION_DISMISSED_REPLY],
  [[["Yes"], []], "", '[["Yes"],[]]'],
  [[["Yes"], []], "   ", '[["Yes"],[]]'],
  [[["Yes"]], REPLY_NOTE, `{"answers":[["Yes"]],"note":"${REPLY_NOTE}"}`],
  [null, REPLY_NOTE, `{"answers":null,"note":"${REPLY_NOTE}"}`],
  [null, ` ${REPLY_NOTE}\n`, `{"answers":null,"note":"${REPLY_NOTE}"}`],
])("answers %p with note %p reply %p", (answers, note, reply) => {
  expect(questionReply(answers, note)).toEqual({ reply })
})

test("putting a form off replies the deferral", () => {
  expect(DEFERRED_ANSWER).toEqual({ reply: QUESTION_DEFERRED_REPLY })
})

test.each([
  ["tok", false, { request_secret: "session", value: "tok" }],
  ["tok", true, { request_secret: "all_sessions", value: "tok" }],
])("a secret %p kept everywhere %p replies the vault's shape", (value, everywhere, expected) => {
  expect(JSON.parse(secretReply(value, everywhere).reply)).toEqual(expected)
})

test("a secret kept on the hub replies its entry and digest and no value", () => {
  expect(JSON.parse(hubSecretReply("env_1", "d1").reply)).toEqual({ request_secret: "hub", entry: "env_1", digest: "d1" })
})

test("a declined secret replies the decline", () => {
  expect(secretReply(null, true)).toEqual({ reply: QUESTION_DECLINED_REPLY })
})

test.each([
  ["user" as const, "Question answered in the TUI."],
  ["autopilot" as const, "Question answered by autopilot."],
  [{ controller: { label: "Phone" } }, "Question answered from Phone."],
  [null, "Question closed without an answer."],
])("a question answered by %p says %p", (by, text) => {
  expect(answeredText(by, "question")).toBe(text)
})

test.each([
  [{ status: "started" as const, runId: RUN }, "Goal set. A run started on it."],
  [{ status: "pending" as const }, "Goal set. It runs once the current turn ends."],
  [{ status: "refused" as const, reason: "held", detail: null }, "Goal refused: prompts are held."],
  [{ status: "refused" as const, reason: "busy", detail: "a plan is open" }, "Goal refused: a plan is open."],
])("a goal admission %p says %p", (admission, text) => {
  expect(goalText(admission)).toBe(text)
})

test("a revert the TUI previews says nothing changed yet", () => {
  expect(restoreText("preview")).toContain("Nothing changed yet")
})

test.each([
  [STRUCTURED_RUNTIME_EVENTS.settingsChanged, { settings: { model: MODEL, thinking: null } }],
  [STRUCTURED_RUNTIME_EVENTS.autopilotEngaged, { autopilot: true }],
  [{ type: "autopilot", event: "ended" }, { autopilot: false }],
  [STRUCTURED_RUNTIME_EVENTS.goalEvaluating, { goal: "Checking the goal" }],
  [STRUCTURED_RUNTIME_EVENTS.goalWaiting, { goal: "Waiting before checking the goal again" }],
  [{ type: "retry", attempt: 2, message: "overloaded", delay_ms: 4000 }, { retry: { attempt: 2, delayMs: 4000, message: "overloaded" } }],
])("the runtime event %p updates the controls", (event, change) => {
  expect(applyRuntimeEvent(NO_RUNTIME, event)).toEqual({ ...NO_RUNTIME, ...change })
})

test.each([
  [STRUCTURED_RUNTIME_EVENTS.memoryChanged],
  ["not an event"],
])("the runtime event %p leaves the controls as they were", (event) => {
  expect(applyRuntimeEvent(NO_RUNTIME, event)).toBe(NO_RUNTIME)
})

test("a hook answer lists one or many", () => {
  const hook = { name: "nightly", description: "Runs at night", armed: null, status: "idle" }

  expect(hookList({ kind: "hooks", detail: [hook] })).toHaveLength(1)
  expect(hookList({ kind: "hook", detail: hook })).toHaveLength(1)
  expect(hookList({ kind: "history", detail: [] })).toEqual([])
})

test("a listed hook's state reads its arming, pause and availability", () => {
  const hook = { name: "nightly", description: "Runs at night", armed: null, status: { kind: "idle" } }
  const stopped = "needs approval: armed under yolo"
  expect(hookState({ ...hook, armed: "manual" })).toEqual({ kind: "armed", reason: null })
  expect(hookState({ ...hook, armed: "manual", status: { kind: "paused" } })).toEqual({ kind: "paused", reason: null })
  expect(hookState(hook)).toEqual({ kind: "off", reason: null })
  expect(hookState({ ...hook, availability: { kind: "needs_approval", reason: stopped } })).toEqual({ kind: "needsApproval", reason: stopped })
  expect(hookState({ ...hook, availability: { kind: "invalid", reason: "bad" } })).toEqual({ kind: "invalid", reason: "bad" })
})

const firing = (fireId: string, status = "failed") => ({ type: HOOK_FIRED, hook: "nightly", fire_id: fireId, status })

test("a failed firing counts once, and showing them leaves none unseen until the next", () => {
  let watch = heardFiring(NO_HOOK_WATCH, firing("fire-1"))
  watch = heardFiring(watch, firing("fire-1"))
  watch = heardFiring(watch, firing("fire-2", "succeeded"))
  expect(unseenFailures(watch)).toBe(1)

  watch = sawFailures(watch)
  expect(unseenFailures(watch)).toBe(0)
  expect(sawFailures(watch)).toBe(watch)

  expect(unseenFailures(heardFiring(watch, firing("fire-3")))).toBe(1)
})

test("failed firings past the cap drop the oldest, seen ones first", () => {
  let watch = NO_HOOK_WATCH
  for (let fire = 0; fire < MAX_FAILED_FIRINGS; fire++) watch = heardFiring(watch, firing(`fire-${fire}`))
  watch = heardFiring(sawFailures(watch), firing("newest"))

  expect(watch.failed).toHaveLength(MAX_FAILED_FIRINGS)
  expect(unseenFailures(watch)).toBe(1)
})

test("a listing counts the armed hooks, and failures count with none armed", () => {
  const nightly = { name: "nightly", description: "Runs at night", status: "idle" }
  const watch = listedHooks(NO_HOOK_WATCH, [{ ...nightly, armed: { at: "02:00" } }, { ...nightly, name: "weekly", armed: null }])

  expect(watch.armed).toBe(1)
  expect(unseenFailures(heardFiring(listedHooks(watch, []), firing("fire-1")))).toBe(1)
})

test("a listing keeps its hooks and counts those that need approval", () => {
  const stopped = { name: "nightly", description: "Runs at night", status: "idle", armed: null, availability: { kind: "needs_approval", reason: "armed under yolo" } }
  const watch = listedHooks(NO_HOOK_WATCH, [stopped])

  expect(watch.entries).toEqual([stopped])
  expect(watch.needsApproval).toBe(1)
  expect(watch.armed).toBe(0)
})

test.each([
  [{ type: HOOK_FIRED, fire_id: "fire-1", status: "completed" }, true],
  [{ type: HOOK_NOTICE, hook: "nightly", text: "needs approval" }, true],
  [{ type: "goal" }, false],
])("event %j says hooks changed: %p", (event, changed) => {
  expect(hookChanged(event)).toBe(changed)
})

test("a history answer lists firings, each with its event and outcome", () => {
  const [firing] = firingList({ kind: HOOK_FIRINGS, detail: [{ fire_id: "fire-1", trigger: "goal_finished", status: "cancelled", reason: "paused by the user", queued_at: 0, finished_at: null }] })

  expect(firingLine(firing!)).toEndWith("goal finished · cancelled: paused by the user")
  expect(firingList({ kind: HOOKS_LISTED, detail: [] })).toEqual([])
})
