/**
 * The native session controls a shared session offers: which ones it lists
 * in `_meta.caudra.features`, the requests that drive them, and the shapes
 * the owner answers with. Anything malformed reads as absent.
 */
import type { ContentBlock } from "@agentclientprotocol/sdk"
import { z } from "zod"

import { promptSchema } from "@/acp/composer"

export const WORKFLOW_FEATURE = "workflow"
export const AUTOMATION_FEATURE = "automation"
export const GOAL_FEATURE = "goal"
export const AUTOPILOT_FEATURE = "autopilot"
export const GOAL_STATE_FEATURE = "goal/state"
export const REVERT_FEATURE = "session/revert"
export const REVERT_AT_FEATURE = "session/revertAt"
export const UNREVERT_FEATURE = "session/unrevert"
export const LIVE_SWITCH_FEATURE = "session/liveSwitch"
export const RETRY_NOW_FEATURE = "session/retryNow"
export const COMPACT_FEATURE = "session/compact"
export const CANCEL_FEATURE = "session/cancel"
export const QUEUE_LANES_FEATURE = "queue/lanes"
export const QUEUE_PLACE_FEATURE = "queue/place"
export const QUEUE_SEND_FEATURE = "queue/send"
export const QUEUE_REPLACE_FEATURE = "queue/replace"
export const QUEUE_CONTENT_FEATURE = "queue/content"
export const BTW_TASKS_FEATURE = "btw/tasks"
export const BTW_NEW_THREAD_FEATURE = "btw/newThread"
export const BTW_CATCHUP_FEATURE = "btw/catchUp"
export const BTW_CLARIFY_FEATURE = "btw/clarify"
/** Listed only to a client that announced `caudra/taskQueue`, so never an initialize feature. */
export const TASK_QUEUE_FEATURE = "task/queue"

export const WORKFLOW_CONTROL = "_caudra/workflow/control"
export const AUTOMATION_CONTROL = "_caudra/automation/control"
export const GOAL_CONTROL = "_caudra/goal/control"
export const AUTOPILOT_CONTROL = "_caudra/autopilot/control"
export const GOAL_STATE = "_caudra/goal/state"
export const SESSION_REVERT = "_caudra/session/revert"
export const REVERT_PENDING = "_caudra/session/revertPending"
export const revertPendingSchema = z.object({ sessionId: z.string(), pending: z.boolean() })
/** The `_caudra/event` that tells a firing once it ended. */
export const AUTOMATION_FIRED = "automation_fired"
const FAILED_FIRING = "failed"
/** The kind of an automation answer that lists them all. */
export const AUTOMATIONS_LISTED = "automations"
export const MAX_FAILED_FIRINGS = 100
export const revertAnchorSchema = z.union([
  z.strictObject({ messageId: z.string(), role: z.enum(["user", "agent"]) }),
  z.strictObject({ messageId: z.string(), role: z.literal("thought"), part: z.number().int().nonnegative() }),
  z.strictObject({ toolCallId: z.string() }),
])
export type RevertAnchor = z.infer<typeof revertAnchorSchema>
export const SESSION_UNREVERT = "_caudra/session/unrevert"
export const LIVE_SWITCH = "_caudra/session/liveSwitch"
export const RETRY_NOW = "_caudra/session/retryNow"
export const SESSION_CANCEL = "_caudra/session/cancel"
export const SESSION_BOUNDARY = "_caudra/session/boundary"
export const SESSION_FORKED = "_caudra/session/forked"
export const QUEUE_LIST = "_caudra/queue/list"
export const QUEUE_CHANGED = "_caudra/queue/changed"
export const QUEUE_GET = "_caudra/queue/get"
export const TASK_QUEUE_LIST = "_caudra/task/queue/list"
export const TASK_QUEUE_CHANGED = "_caudra/task/queue/changed"
export const NATIVE_QUESTION = "_caudra/question"
export const QUESTION_RESOLVED = "_caudra/question/resolved"
export const PERMISSION_RESOLVED = "_caudra/permission/resolved"
export const COMPACT_PROMPT = "/compact"

export const QUEUE_STALE_TEXT = "The queue changed first. It now shows the latest, so try again."
export const QUEUE_EDITING_TEXT = "That prompt is open in the TUI editor, so it was left as it was."
export const QUEUE_UNCHANGED_TEXT = "That change did not apply. The queue shows its current state."
export const QUEUE_REFUSALS = ["beingEdited", "otherLane", "crossesCompact", "gone", "planChoice", "notHeld", "closed", "busy"] as const
export type QueueRefusal = (typeof QUEUE_REFUSALS)[number]
export const QUEUE_REFUSAL_TEXTS: Record<QueueRefusal, string> = {
  beingEdited: QUEUE_EDITING_TEXT,
  otherLane: "That prompt cannot move there.",
  crossesCompact: "A prompt cannot move past a waiting /compact.",
  gone: "That prompt already started or was deleted.",
  planChoice: "That prompt needs a choice between Plan and Build, so it stays in the queue. To choose, delete it and send it again from the message box.",
  notHeld: "That prompt is no longer held.",
  closed: "This session takes no more prompts.",
  busy: "Another prompt is already replacing the current run.",
}
export const CANCEL_STALE_TEXT = "That run had already ended, so nothing was stopped."
export const CANCEL_IDLE_TEXT = "Nothing was running, so nothing was stopped."
export const CANCEL_NOT_ISSUED_TEXT = "No run has that id yet, so nothing was stopped."
export const TUI_CONTROLLER = "TUI"
export const QUESTION_DISMISSED_REPLY = "dismissed"
export const QUESTION_DECLINED_REPLY = "declined"
export const QUESTION_ACCEPTED_REPLY = "accepted"
export const QUESTION_DEFERRED_REPLY = "deferred"
const SECRET_REPLY_KEY = "request_secret"

type Json = Record<string, unknown>

const count = z.number().int().nonnegative()

function caudraOf(meta: unknown): Json | null {
  const outer = typeof meta === "object" && meta !== null ? (meta as Json).caudra : null
  return typeof outer === "object" && outer !== null && !Array.isArray(outer) ? (outer as Json) : null
}

/** The controls a session's new, load, resume, or fork response lists, or
 * null from a server that lists none per session. */
export function sessionFeatureList(meta: unknown): string[] | null {
  const parsed = z.array(z.string()).safeParse(caudraOf(meta)?.features)
  return parsed.success ? parsed.data : null
}

export function pendingRevertOf(meta: unknown): boolean {
  return z.boolean().catch(false).parse(caudraOf(meta)?.pendingRevert)
}

/** The run an update or response names in `_meta.caudra.runId`. */
export function runIdOf(meta: unknown): number | null {
  const parsed = count.safeParse(caudraOf(meta)?.runId)
  return parsed.success ? parsed.data : null
}

const controllerSchema = z.object({ id: z.string(), label: z.string() })
export type Controller = z.infer<typeof controllerSchema>

/** The other controller that sent a prompt, from `_meta.caudra.controller`. */
export function controllerOf(meta: unknown): Controller | null {
  const parsed = controllerSchema.safeParse(caudraOf(meta)?.controller)
  return parsed.success ? parsed.data : null
}

export const QUEUE_LANES = ["submitted", "queue", "steer", "interrupt", "held", "compact"] as const
export const ADMISSIONS = ["queue", "steer", "interrupt"] as const
export const DELIVERIES = ["separate", "batch"] as const
export const QUEUED_MODES = ["build", "plan"] as const
export type QueueLane = (typeof QUEUE_LANES)[number]
export type Admission = (typeof ADMISSIONS)[number]
export type QueueDelivery = (typeof DELIVERIES)[number]
/** How a prompt sent while a turn runs waits in the owner's queue. */
export type QueuedDelivery = Exclude<Admission, "steer">

export const PLAN_CHOICE_FEATURE = "prompt/planChoice"
/** The `error.data.kind` of a prompt refused until it says how it runs in Plan behind Build work. */
export const PLAN_CHOICE_KIND = "planChoice"
/** The JSON-RPC code (Invalid Request) a refusal for a Plan choice comes with. */
export const PLAN_CHOICE_CODE = -32600
/** The `error.data.kind` of a Plan prompt whose start could not stop the work outside Plan, which left nothing of it queued. */
export const STOP_FAILED_KIND = "stopFailed"
export const stopFailedText = (details: string) =>
  `The running work did not stop, so the Plan prompt did not run: ${details}. Send it again to retry.`
/** Implements the plan a session finished in Plan, in it or in a fresh session. */
export const SESSION_IMPLEMENT_PLAN = "_caudra/session/implementPlan"
export const IMPLEMENT_PLAN_FEATURE = "session/implementPlan"
/** What implementing a plan answers: for a fresh session, the session and why the plan did not come over whole. */
export const implementedSchema = z.object({ sessionId: z.string().optional(), warning: z.string().optional() })
/** The words of the TUI's own Plan complete form, so both offer the same choices. */
export const PLAN_READY_TEXTS = {
  title: "Plan complete",
  implement: "Implement plan",
  implementHint: "Keeps this conversation",
  clear: "Clear context and implement",
  clearHint: "New session with only the plan",
  refine: "Refine plan",
  refineHint: "Keep editing the plan",
  failed: "Could not implement the plan",
} as const
/** How a prompt that would plan behind Build work goes in: next in the queue, or in place of that work. */
export type PlanChoice = "queue" | "stop"
/** The words of the TUI's own Plan choice, so both ask the same question. */
export const PLAN_CHOICE_TEXTS = {
  title: "Submit in Plan",
  body: [
    "Current Build work continues until you choose.",
    "Queue waits for work and result processing.",
    "Stop cancels session tasks, shells, and workflows and suppresses late automatic results. It does not undo edits.",
  ],
  keepEditing: "Keep editing",
  queue: "Queue in Plan",
  stop: "Stop work and submit in Plan",
} as const

export const queueAttachmentsSchema = z.object({ images: count, documents: count, commits: count, mentions: count })
export type QueueAttachments = z.infer<typeof queueAttachmentsSchema>

/** `mode` and `attachments` come with `queue/details`; a `/compact` entry has no mode. */
const ownerQueueItemSchema = z.object({
  id: count,
  messageId: z.string().nullable(),
  lane: z.enum(QUEUE_LANES),
  controller: controllerSchema.nullable(),
  summary: z.string(),
  editing: z.boolean(),
  mode: z.enum(QUEUED_MODES).nullable().optional(),
  attachments: queueAttachmentsSchema.optional(),
})
export const ownerQueueSchema = z.object({
  revision: count,
  delivery: z.enum(DELIVERIES),
  items: z.array(ownerQueueItemSchema),
})
export const ownerQueueChangedSchema = ownerQueueSchema.extend({ sessionId: z.string() })
export type OwnerQueue = z.infer<typeof ownerQueueSchema>
export type OwnerQueueItem = z.infer<typeof ownerQueueItemSchema>

const queueOutcomeSchema = z.discriminatedUnion("status", [
  z.object({ status: z.literal("applied") }),
  z.object({ status: z.literal("notApplied"), reason: z.string().nullish(), id: count.optional() }),
  z.object({ status: z.literal("stale"), expectedRevision: count, actualRevision: count }),
])
export const queueMutationSchema = z.object({ outcome: queueOutcomeSchema, queue: ownerQueueSchema })
export type QueueOutcome = z.infer<typeof queueOutcomeSchema>
export type QueueMutation = z.infer<typeof queueMutationSchema>

/** `_caudra/queue/get`: the entry's whole content, or null once it no longer waits. */
export const queueEntrySchema = z.object({ prompt: promptSchema.nullable() })

/** `edit` with `replaceAttachments` sends the entry's whole content; without
 * it, a text-only prompt keeps the entry's attachments. `place` puts an entry
 * before another of its lane, or with `null` at the end of its lane. */
export type OwnerQueueChange =
  | { kind: "edit"; id: number; prompt: ContentBlock[]; replaceAttachments?: boolean }
  | { kind: "remove"; id: number }
  | { kind: "move"; id: number; up: boolean }
  | { kind: "place"; id: number; before: number | null }
  | { kind: "send"; id: number }
  | { kind: "admission"; id: number; admission: Admission }
  | { kind: "delivery"; delivery: QueueDelivery }

function isRefusal(reason: string): reason is QueueRefusal {
  return (QUEUE_REFUSALS as readonly string[]).includes(reason)
}

/** The one line a mutation the owner did not apply shows, or null once it
 * applied or had nothing to change: `notApplied` without a reason. */
export function queueOutcomeText(outcome: QueueOutcome): string | null {
  switch (outcome.status) {
    case "applied":
      return null
    case "stale":
      return QUEUE_STALE_TEXT
    case "notApplied":
      if (outcome.reason == null) return null
      return isRefusal(outcome.reason) ? QUEUE_REFUSAL_TEXTS[outcome.reason] : QUEUE_UNCHANGED_TEXT
  }
}

export const TASK_QUEUE_STALE_TEXT = "The waiting guidance changed first. The list now shows the latest, so try again."
export const TASK_QUEUE_REFUSALS = ["fromAgent", "beingEdited", "gone", "otherLane"] as const
export type TaskQueueRefusal = (typeof TASK_QUEUE_REFUSALS)[number]
export const TASK_QUEUE_REFUSAL_TEXTS: Record<TaskQueueRefusal, string> = {
  fromAgent: "The agent queued that guidance, so it stays as it is.",
  beingEdited: "That guidance is open in the TUI editor, so it was left as it was.",
  gone: "The subagent already read that guidance, or it stopped.",
  otherLane: "That guidance cannot move there.",
}

const taskQueueItemSchema = z.object({
  id: z.string(),
  text: z.string(),
  editing: z.boolean(),
  lane: z.enum(["steer", "replacing"]),
  fromAgent: z.boolean(),
})
export const taskQueueSchema = z.object({
  taskId: z.string(),
  revision: count,
  delivery: z.enum(DELIVERIES),
  items: z.array(taskQueueItemSchema),
})
export const taskQueueListSchema = z.object({ tasks: z.array(taskQueueSchema) })
/** `ended` drops the task; `withdrawn` is guidance this page sent that the task never read. */
export const taskQueueChangedSchema = taskQueueSchema.extend({
  sessionId: z.string(),
  ended: z.literal(true).optional(),
  withdrawn: z.array(z.object({ id: z.string(), text: z.string() })).optional(),
})
export type TaskQueue = z.infer<typeof taskQueueSchema>
export type TaskQueueItem = z.infer<typeof taskQueueItemSchema>
export type TaskQueueChanged = z.infer<typeof taskQueueChangedSchema>

const taskQueueOutcomeSchema = z.discriminatedUnion("status", [
  z.object({ status: z.literal("applied") }),
  z.object({ status: z.literal("notApplied"), reason: z.string(), id: z.string().optional() }),
  z.object({ status: z.literal("stale"), expectedRevision: count, actualRevision: count }),
])
/** `queue` is null once the task holds no queue. */
export const taskQueueMutationSchema = z.object({ outcome: taskQueueOutcomeSchema, queue: taskQueueSchema.nullable() })
export type TaskQueueOutcome = z.infer<typeof taskQueueOutcomeSchema>
export type TaskQueueMutation = z.infer<typeof taskQueueMutationSchema>

/** Each is `_caudra/task/queue/<kind>`. `replace` makes the entry the one that replaces the task's turn. */
export type TaskQueueChange =
  | { kind: "edit"; id: string; text: string }
  | { kind: "remove"; id: string }
  | { kind: "move"; id: string; up: boolean }
  | { kind: "replace"; id: string }
  | { kind: "delivery"; delivery: QueueDelivery }

function isTaskRefusal(reason: string): reason is TaskQueueRefusal {
  return (TASK_QUEUE_REFUSALS as readonly string[]).includes(reason)
}

/** The one line a task queue change the owner did not apply shows, or null once it applied. */
export function taskQueueOutcomeText(outcome: TaskQueueOutcome): string | null {
  switch (outcome.status) {
    case "applied":
      return null
    case "stale":
      return TASK_QUEUE_STALE_TEXT
    case "notApplied":
      return isTaskRefusal(outcome.reason) ? TASK_QUEUE_REFUSAL_TEXTS[outcome.reason] : QUEUE_UNCHANGED_TEXT
  }
}

/** Who queued an entry: the owner itself when no controller is named. */
export function controllerLabel(controller: Controller | null): string {
  return controller?.label ?? TUI_CONTROLLER
}

const cancelSchema = z.discriminatedUnion("status", [
  z.object({ status: z.literal("cancelled"), runId: count }),
  z.object({ status: z.literal("stale"), currentRunId: count.nullable() }),
  z.object({ status: z.literal("notIssued") }),
  z.object({ status: z.literal("idle") }),
])
export type CancelOutcome = z.infer<typeof cancelSchema>

/** What changing a session option came to: applied, refused in the session's
 * words, or never sent because the session was not ready for it. */
export type OptionOutcome = { status: "ok" } | { status: "refused"; reason: string } | { status: "unavailable" }
export const OPTION_APPLIED: OptionOutcome = { status: "ok" }
export const OPTION_UNAVAILABLE: OptionOutcome = { status: "unavailable" }

/** What a fenced cancel answered in `_meta.caudra.cancel`. */
export function cancelOutcome(result: unknown): CancelOutcome | null {
  const parsed = cancelSchema.safeParse(caudraOf(typeof result === "object" && result !== null ? (result as Json)._meta : null)?.cancel)
  return parsed.success ? parsed.data : null
}

/** The quiet line a cancel that stopped nothing shows. */
export function cancelText(outcome: CancelOutcome): string | null {
  switch (outcome.status) {
    case "cancelled":
      return null
    case "stale":
      return CANCEL_STALE_TEXT
    case "notIssued":
      return CANCEL_NOT_ISSUED_TEXT
    case "idle":
      return CANCEL_IDLE_TEXT
  }
}

export const boundarySchema = z.object({
  sessionId: z.string(),
  sequence: count.optional(),
  epoch: count.optional(),
  historyRevision: count.optional(),
  runId: count.nullable().optional(),
  cwd: z.string().optional(),
})
export type Boundary = z.infer<typeof boundarySchema>

const forkOfferSchema = z.object({
  draft: promptSchema.nullable(),
  warning: z.string().nullable(),
  loadRequired: z.boolean(),
})
export type ForkOffer = z.infer<typeof forkOfferSchema>

/** What a native fork hands its child: the draft, a warning, and that it loads first. */
export function forkOffer(meta: unknown): ForkOffer | null {
  const parsed = forkOfferSchema.safeParse(caudraOf(meta)?.fork)
  return parsed.success ? parsed.data : null
}

const answerKindSchema = z.discriminatedUnion("kind", [
  z.looseObject({ kind: z.literal("text"), min_length: count.optional(), max_length: count.optional() }),
  z.looseObject({ kind: z.literal("number"), integer: z.boolean().default(false), minimum: z.number().optional(), maximum: z.number().optional() }),
  z.looseObject({ kind: z.literal("boolean") }),
  z.looseObject({ kind: z.literal("secret"), name: z.string(), placeholder: z.string().optional(), replaces: z.boolean().optional() }),
])
const askedQuestionSchema = z.looseObject({
  question: z.string(),
  header: z.string(),
  options: z.array(z.looseObject({ label: z.string(), description: z.string() })),
  multiple: z.boolean().default(false),
  answer: answerKindSchema.optional(),
  optional: z.boolean().default(false),
  default: z.array(z.string()).default([]),
})
const questionSourceSchema = z.looseObject({
  source: z.string(),
  server: z.string(),
  message: z.string(),
  url: z.string().optional(),
})
/** Whether the agent waits for a form: always, unless the user puts it off
 * (`deferrable`), or not at all because it was put off (`deferred`), where
 * `docked` says whether it shows at once. Absent means blocking. */
const questionDeliverySchema = z.discriminatedUnion("kind", [
  z.looseObject({ kind: z.literal("blocking") }),
  z.looseObject({ kind: z.literal("deferrable") }),
  z.looseObject({ kind: z.literal("deferred"), task_id: z.string(), docked: z.boolean() }),
])
export const nativeQuestionSchema = z.object({
  sessionId: z.string(),
  question: z.looseObject({
    request_id: z.string().default(""),
    questions: z.array(askedQuestionSchema),
    source: questionSourceSchema.optional(),
    call_id: z.string().optional().catch(undefined),
    delivery: questionDeliverySchema.optional().catch(undefined),
  }),
  subagentId: z.string().nullable().optional(),
  _meta: z.unknown().optional(),
})
export type AskedQuestion = z.infer<typeof askedQuestionSchema>
export type QuestionSource = z.infer<typeof questionSourceSchema>
export type QuestionDelivery = z.infer<typeof questionDeliverySchema>
export type NativeAnswer = { reply: string }

const answererSchema = z.union([
  z.enum(["user", "autopilot"]),
  z.object({ controller: z.object({ label: z.string() }) }),
])
export type Answerer = z.infer<typeof answererSchema>
export const questionResolvedSchema = z.object({
  sessionId: z.string(),
  requestId: z.string(),
  status: z.enum(["answered", "closed"]),
  by: answererSchema.nullable(),
})
export const permissionResolvedSchema = z.object({
  sessionId: z.string(),
  requestId: z.string(),
  by: answererSchema.nullable(),
})
export type QuestionResolved = z.infer<typeof questionResolvedSchema>

/** Who answered, in words: never what they answered. */
export function answeredText(by: Answerer | null, what: "question" | "permission"): string {
  const subject = what === "question" ? "Question" : "Permission request"
  if (by === null) return `${subject} closed without an answer.`
  if (by === "user") return `${subject} answered in the ${TUI_CONTROLLER}.`
  if (by === "autopilot") return `${subject} answered by autopilot.`
  return `${subject} answered from ${by.controller.label}.`
}

/** The reply to a question form, as `QuestionReply::encode` in
 * caudra-agent/src/types.rs writes it: one label list per question, or the
 * dismissal, and with a note both go in one `{ answers, note }` object. */
export function questionReply(answers: string[][] | null, note = ""): NativeAnswer {
  const noted = note.trim()
  if (noted !== "") return { reply: JSON.stringify({ answers, note: noted }) }
  return { reply: answers === null ? QUESTION_DISMISSED_REPLY : JSON.stringify(answers) }
}

/** The reply that puts a form off: the agent carries on, and the form comes back deferred. */
export const DEFERRED_ANSWER: NativeAnswer = { reply: QUESTION_DEFERRED_REPLY }

/** The reply to a masked field: its value for the vault, or the decline. */
export function secretReply(value: string | null, everySession: boolean): NativeAnswer {
  return {
    reply: value === null ? QUESTION_DECLINED_REPLY : JSON.stringify({ [SECRET_REPLY_KEY]: everySession ? "all_sessions" : "session", value }),
  }
}

export const controlResultSchema = z.looseObject({ kind: z.string(), detail: z.unknown().optional() })
export type ControlResult = z.infer<typeof controlResultSchema>

const goalAdmissionSchema = z.discriminatedUnion("status", [
  z.object({ status: z.literal("started"), runId: count }),
  z.object({ status: z.literal("pending") }),
  z.object({ status: z.literal("refused"), reason: z.string(), detail: z.string().nullable() }),
])
export const goalSetSchema = goalAdmissionSchema
export const goalClearedSchema = z.object({ cleared: z.string().nullable() })
export type GoalCleared = z.infer<typeof goalClearedSchema>
export const autopilotReceiptSchema = z.object({ engaged: z.boolean(), goal: goalAdmissionSchema.nullable() })
export const restoreOutcomeSchema = z.object({ status: z.enum(["applied", "rewound", "preview", "unchanged", "refused"]) })
export type GoalAdmission = z.infer<typeof goalAdmissionSchema>
export type RestoreStatus = z.infer<typeof restoreOutcomeSchema>["status"]

const GOAL_REFUSALS: Record<string, string> = {
  planChoice: "a plan choice is waiting",
  closed: "the queue is closed",
  held: "prompts are held",
  busy: "the session is busy",
}

/** What a goal admission says, in one line. */
export function goalText(admission: GoalAdmission): string {
  switch (admission.status) {
    case "started":
      return "Goal set. A run started on it."
    case "pending":
      return "Goal set. It runs once the current turn ends."
    case "refused":
      return `Goal refused: ${admission.detail ?? GOAL_REFUSALS[admission.reason] ?? admission.reason}.`
  }
}

/** What clearing the goal says, in one line, given whether the goal had finished before. */
export function clearedText({ cleared }: GoalCleared, finished: boolean): string {
  if (cleared === null) return "There was no goal to clear."
  return finished ? "Goal result dismissed." : "Goal cleared."
}

export const GOAL_PHASES = ["running", "idle", "checking", "waiting", "stalled", "finished"] as const
export const GOAL_VERDICTS = ["not_met", "met", "impossible"] as const
export type GoalPhase = (typeof GOAL_PHASES)[number]
export type GoalVerdict = (typeof GOAL_VERDICTS)[number]

/** A phase or verdict this page does not know reads as null, so a newer owner's goal still shows. */
const activeGoalSchema = z.object({
  number: count,
  condition: z.string(),
  phase: z.enum(GOAL_PHASES).nullable().catch(null),
  evaluations: count,
  lastVerdict: z.enum(GOAL_VERDICTS).nullable().catch(null),
  lastReason: z.string().nullable(),
  kickoffPending: z.boolean(),
  /** Unix milliseconds. */
  setAtMs: count,
})
export const goalStateSchema = z.object({
  /** Rises with each change the owner reports, until the owner's process restarts. */
  revision: count,
  goal: activeGoalSchema.nullable(),
  autopilot: z.object({ engaged: z.boolean(), ownsGoal: z.boolean() }),
})
export const goalStateChangedSchema = goalStateSchema.extend({ sessionId: z.string() })
export type ActiveGoal = z.infer<typeof activeGoalSchema>
export type GoalState = z.infer<typeof goalStateSchema>
export type GoalStateChanged = z.infer<typeof goalStateChangedSchema>

export const NO_GOAL_STATE: GoalState = { revision: 0, goal: null, autopilot: { engaged: false, ownsGoal: false } }
/** The revision of a state held across a lost connection, which whatever the owner says next replaces. */
export const STALE_GOAL_REVISION = -1

/** `next`, unless `held` is a later revision, so an answer sent before a notification never undoes it. */
export function laterGoalState(held: GoalState | null, next: GoalState | null): GoalState | null {
  return held !== null && next !== null && held.revision > next.revision ? held : next
}

/** The goal and autopilot a session's new, load, resume, or attach response
 * reports in `_meta.caudra.goalState`, or null from a session without `goal/state`. */
export function goalStateOf(meta: unknown): GoalState | null {
  const parsed = goalStateSchema.safeParse(caudraOf(meta)?.goalState)
  return parsed.success ? parsed.data : null
}

export function showDecisionsOf(meta: unknown): boolean {
  return caudraOf(meta)?.showDecisions !== false
}

const RESTORE_TEXT: Record<RestoreStatus, string> = {
  applied: "Reverted.",
  rewound: "Reverted the conversation.",
  preview: "Revert preview ready. Nothing changed yet. Select Revert again to apply it.",
  unchanged: "Nothing to revert.",
  refused: "The session refused the revert.",
}

export function restoreText(status: RestoreStatus): string {
  return RESTORE_TEXT[status]
}

const workflowRunSchema = z.looseObject({
  run_id: z.string(),
  display_name: z.string(),
  status: z.string(),
  revision: count,
  outbox_pending: z.boolean().default(false),
  pause_message: z.string().optional(),
  error: z.string().optional(),
})
const workflowEntrySchema = z.looseObject({ name: z.string(), description: z.string(), trusted: z.boolean() })
export type WorkflowRun = z.infer<typeof workflowRunSchema>
export type WorkflowEntry = z.infer<typeof workflowEntrySchema>

/** The runs a workflow answer lists or names: `runs`, `run`, or `started`. */
export function workflowRuns(result: ControlResult): WorkflowRun[] {
  if (result.kind === "runs") return z.array(workflowRunSchema).catch([]).parse(result.detail)
  if (result.kind === "run" || result.kind === "started") {
    const parsed = workflowRunSchema.safeParse(result.detail)
    return parsed.success ? [parsed.data] : []
  }
  return []
}

export function workflowCatalog(result: ControlResult): WorkflowEntry[] {
  if (result.kind !== "catalog") return []
  const parsed = z.looseObject({ entries: z.array(workflowEntrySchema) }).safeParse(result.detail)
  return parsed.success ? parsed.data.entries : []
}

const automationSchema = z.looseObject({
  name: z.string(),
  description: z.string(),
  armed: z.unknown().nullable(),
  status: z.unknown(),
})
export type AutomationEntry = z.infer<typeof automationSchema>

export function automationList(result: ControlResult): AutomationEntry[] {
  if (result.kind === AUTOMATIONS_LISTED) return z.array(automationSchema).catch([]).parse(result.detail)
  if (result.kind === "automation") {
    const parsed = automationSchema.safeParse(result.detail)
    return parsed.success ? [parsed.data] : []
  }
  return []
}

/** What of the session's automations wants a look: how many are armed, as
 * the last listing said, and the failed firings heard, by fire id, oldest
 * first, of which the first `seen` were shown. */
export interface AutomationWatch {
  armed: number | null
  failed: readonly string[]
  seen: number
}

export const NO_AUTOMATION_WATCH: AutomationWatch = { armed: null, failed: [], seen: 0 }

const failedFiringSchema = z.looseObject({ type: z.literal(AUTOMATION_FIRED), fire_id: z.string(), status: z.literal(FAILED_FIRING) })

/** `watch` once it heard the `_caudra/event` `event`: a failed firing it had
 * not heard counts, and only the newest `MAX_FAILED_FIRINGS` are kept. */
export function heardFiring(watch: AutomationWatch, event: unknown): AutomationWatch {
  const parsed = failedFiringSchema.safeParse(event)
  if (!parsed.success || watch.failed.includes(parsed.data.fire_id)) return watch
  const failed = [...watch.failed, parsed.data.fire_id]
  const dropped = Math.max(0, failed.length - MAX_FAILED_FIRINGS)
  return { ...watch, failed: failed.slice(dropped), seen: Math.max(0, watch.seen - dropped) }
}

export function listedAutomations(watch: AutomationWatch, entries: readonly AutomationEntry[]): AutomationWatch {
  const armed = entries.filter((entry) => entry.armed !== null).length
  return armed === watch.armed ? watch : { ...watch, armed }
}

export function sawFailures(watch: AutomationWatch): AutomationWatch {
  return watch.seen === watch.failed.length ? watch : { ...watch, seen: watch.failed.length }
}

export function unseenFailures(watch: AutomationWatch): number {
  return watch.failed.length - watch.seen
}

/** A workflow run's state that needs acknowledging: it settled and its
 * launcher has not been told. */
export function awaitsAck(run: WorkflowRun): boolean {
  return run.outbox_pending && ["completed", "cancelled", "failed"].includes(run.status)
}

/** What the session's runtime reported last, from `_caudra/event`. */
export interface RuntimeState {
  workflows: Record<string, WorkflowRun>
  goal: string | null
  autopilot: boolean | null
  retry: { attempt: number; delayMs: number; message: string } | null
  settings: { model: string; thinking: string | null } | null
}

export const NO_RUNTIME: RuntimeState = { workflows: {}, goal: null, autopilot: null, retry: null, settings: null }

const runtimeEventSchema = z.discriminatedUnion("type", [
  workflowRunSchema.extend({ type: z.literal("workflow"), kind: z.literal("snapshot") }),
  z.looseObject({ type: z.literal("autopilot"), event: z.string() }),
  z.looseObject({ type: z.literal("retry"), attempt: count, message: z.string(), delay_ms: count }),
  z.looseObject({ type: z.literal("settings_changed"), model: z.string(), thinking: z.string().optional() }),
  z.looseObject({ type: z.literal("goal_evaluating") }),
  z.looseObject({ type: z.literal("goal_finished") }),
  z.looseObject({ type: z.literal("goal_waiting"), delay_ms: count }),
  z.looseObject({ type: z.literal("goal_stalled") }),
  z.looseObject({ type: z.literal("goal_cleared_after_error"), message: z.string() }),
])

const GOAL_STATES: Record<string, string> = {
  goal_evaluating: "Checking the goal",
  goal_finished: "Goal finished",
  goal_waiting: "Waiting before checking the goal again",
  goal_stalled: "Goal stalled",
  goal_cleared_after_error: "Goal cleared after an error",
}
const AUTOPILOT_OFF = new Set(["ended"])

/** `state` with one `_caudra/event` runtime event applied, or `state`
 * itself for an event the controls do not show. */
export function applyRuntimeEvent(state: RuntimeState, event: unknown): RuntimeState {
  const parsed = runtimeEventSchema.safeParse(event)
  if (!parsed.success) return state
  const value = parsed.data
  switch (value.type) {
    case "workflow":
      return { ...state, workflows: { ...state.workflows, [value.run_id]: value } }
    case "autopilot":
      return { ...state, autopilot: !AUTOPILOT_OFF.has(value.event) }
    case "retry":
      return { ...state, retry: { attempt: value.attempt, delayMs: value.delay_ms, message: value.message } }
    case "settings_changed":
      return { ...state, settings: { model: value.model, thinking: value.thinking ?? null } }
    default:
      return { ...state, goal: GOAL_STATES[value.type] ?? state.goal }
  }
}
