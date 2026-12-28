import type {
  ContentBlock,
  ElicitationSchema,
  PermissionOption,
  PlanEntry,
  SessionConfigOption,
  SessionUpdate,
  StopReason,
  ToolCallContent,
  ToolCallStatus,
  ToolCallUpdate,
  ToolKind,
} from "@agentclientprotocol/sdk"

import type { BtwEnded } from "@/acp/btw"
import type { RequestRefusalKind } from "@/acp/connection"
import type { AskedQuestion, QuestionDelivery, QuestionSource } from "@/acp/controls"
import type { Interrupted, SignInRefusal, SubagentReport, SubagentState } from "@/acp/meta"
import type { Abandonment, StructuredTool, StructuredEvent, StructuredNotification, ToolOutcome, ToolStage } from "@/acp/structured"
import type { TaskReport } from "@/acp/tasks"
import type { ChildConversation, PageRead } from "@/chat/children/reconcile"
import type { Prefill, PrefillProgress } from "@/chat/prefill"
import type { RequestWait } from "@/chat/request-wait"
import type { Turns, UsageTotals } from "@/chat/turns"
import type { NodeId } from "@/lib/node"
import type { MediaItem } from "@/media/model"
import type { Task, TaskRun, TranscriptPage } from "@/orchestration/model"
import type { ProcessKind } from "@/events/stream"
import type { Refusal } from "@/spaces/refusal"

export type RequestId = string | number | null
export type Role = "user" | "agent" | "thought"

type DecisionNote = Extract<StructuredEvent, { type: "decision" }>
export type Decision = { subject: string; feature: string; label: string; chip: string } & (
  | { state: "pending"; phase?: "queued" | "retrying"; since: number | null }
  | ({ state: "settled"; tone: NonNullable<DecisionNote["tone"]>; took?: number } & Pick<DecisionNote, "mode" | "outcome" | "summary" | "details" | "screening">)
  | { state: "quiet"; cause?: string; details: string[]; took?: number }
)

interface DecisionHost { decisions?: readonly Decision[] }

export interface MessageItem extends DecisionHost {
  type: "message"
  key: string
  role: Role
  text: string
  media?: MediaItem[]
  local?: "pending" | "accepted" | "echoed"
  durationMs?: number
  thinkingProgress?: { startedAt: number; estimatedTokens: number | null } | "done"
  /** The model that wrote it, and its thinking level where it has one. */
  model?: string
  thinking?: string | null
  /** The commission a peer's report or outcome, delivered as this prompt, is about. */
  commission?: string
  /** What the prompt of a side question shows besides its text. */
  aside?: AsidePrompt
}

export interface AsidePrompt {
  outcome: "pending" | BtwEnded["outcome"]
  /** Who asked it, where anyone but this tab did. */
  from?: string
  /** The task it asks about. */
  taskId?: string
  /** It asks about a question form this page or the terminal shows. */
  clarifying?: boolean
  /** It starts the side conversation over. */
  threadBreak?: boolean
  /** It started before this tab heard it, so its text stands in for the question. */
  unseen?: boolean
}

/** Where a call is in its run. `cancelling` is this page's own, between the
 * person pressing stop and the server settling the call. `unknown` is a call
 * the server never settled before its turn or subagent ended. */
export type Execution =
  | "drafting"
  | "queued"
  | "awaitingApproval"
  | "running"
  | "cancelling"
  | "succeeded"
  | "failed"
  | "cancelled"
  | "unknown"

/** How a call came to run: asked for and then run, or started before the
 * model finished asking, which it then took or left. */
export type Provenance = "ordinary" | "early" | "adopted" | "abandoned"

/** What more there is to say of how a call ended. */
export type OutcomeDetail = "denied" | "timeout" | "invalidInput" | "notFound" | "empty" | "other"

/** What the server last said of a call, which its execution is read from. */
export interface CallWire {
  status: ToolCallStatus
  stage: ToolStage | null
  outcome?: ToolOutcome
}

export interface ToolCallState {
  structured?: StructuredTool
  tail?: string
  /** How many lines it printed in all, `tail` and those before it, where the server said. */
  printedLines?: number
  /** What each call a batch or snippet runs printed so far, by the id it runs under. */
  childTails?: Readonly<Record<string, string>>
  /** How many lines each call a batch or snippet runs printed in all so far, by its id, where the server said. */
  childLines?: Readonly<Record<string, number>>
  title: string
  toolName: string | null
  kind: ToolKind | null
  wire: CallWire
  execution: Execution
  provenance: Provenance
  /** The model changed the call's arguments after it started; what it shows is the run of the first ones. */
  revised?: true
  /** Why the run was left behind, and whether it had finished, once it was. */
  abandoned?: Abandonment
  outcome?: OutcomeDetail
  /** How long the call ran, as the server measured it. */
  durationMs?: number
  /** When this page saw the call start running, for a clock while it runs. */
  startedAt?: number
  /** How many times a run started over under this id; the row holds nothing of an earlier one. */
  attempt?: number
  content: ToolCallContent[]
  rawInput: unknown
  rawOutput: unknown
  subagentId: string | null
}

export interface ToolItem extends DecisionHost {
  type: "tool"
  key: string
  id: string
  call: ToolCallState
  /** What updates set before the `tool_call` itself arrived, if it has not. */
  early: Partial<CallDetail> | null
}

/** What a call shows apart from where it is in its run. */
export type CallDetail = Omit<ToolCallState, "wire" | "execution" | "provenance" | "revised" | "abandoned" | "outcome" | "durationMs" | "startedAt" | "attempt">

export interface NoticeItem extends DecisionHost {
  type: "notice"
  key: string
  text: string
  /** How the turn it closes ended, where it closes one: with an error, or stopped. */
  ended?: "error" | "stopped"
  tone?: Extract<StructuredEvent, { type: "notice" }>["tone"]
  /** What the harness showed the model, with the first line as its title. */
  observation?: boolean
  signInRefused?: SignInRefusal
  limitRefused?: Refusal
}

export type TimelineEventItem = DecisionHost & (
  | { type: "decision"; key: string }
  | { type: "usage"; key: string; event: Extract<StructuredEvent, { type: "turnUsage" }> }
  | { type: "compaction"; key: string; complete: boolean }
  /** `answer` says what this page answered, where it answered. */
  | { type: "ask"; key: string; ask: Ask; settled: boolean; answer?: string }
  | { type: "task"; key: string; task: TaskReport }
  | { type: "deferred-event"; key: string; notification: StructuredNotification }
)

export type ChatItem = MessageItem | ToolItem | NoticeItem | TimelineEventItem

/** An ask, and the child session it was asked on, where a child asked it there. */
export type Ask = AskBody & { childSessionId?: string }

type AskBody =
  | {
      kind: "permission"
      requestId: RequestId
      toolCall: ToolCallUpdate
      options: PermissionOption[]
      policyDenied?: string
      /** It stands in for a call too long to show, so it can only be rejected. */
      replaced?: boolean
    }
  | {
      kind: "form"
      requestId: RequestId
      message: string
      schema: ElicitationSchema
      /** It stands in for a form too long to show, so it can only be declined. */
      replaced?: boolean
    }
  | {
      /** A shared native session's question, which every attached client
       * shows and the first answer settles. */
      kind: "question"
      requestId: RequestId
      /** The owner's id for it, which its resolution names. */
      nativeId: string
      message: string
      questions: AskedQuestion[]
      source: QuestionSource | null
      subagentId: string | null
      replaced?: boolean
      /** The `question` call that asked, the same when the form comes back deferred. */
      callId?: string
      delivery?: QuestionDelivery
    }

export interface QueuedGuidance {
  id: number
  text: string
}

/** A move to the background: asked, confirmed, or answered without moving it. */
export type ChildBackground = "asked" | "moved" | "kept"

export interface Subagent {
  output?: string
  model?: string
  durationMs?: number
  toolCalls?: number
  promptId?: string
  /** The child's own session, where it streams its conversation there. */
  childSessionId?: string
  /** The call that started it, on the parent or on the child that delegated it. */
  parentToolCallId?: string
  /** The session that shows `parentToolCallId`, where the server names it: the
   * delegating child's for a nested child. */
  parentSessionId?: string
  prompt?: string
  thinking?: string
  /** When it started, by the server's clock where its `spawned` or the task
   * list says, else this page's, for a clock while it works; unknown after a
   * reload of an older server until the list is read. */
  startedAt?: number
  /** Guidance queued for it that its conversation has not shown it taking. */
  queuedGuidance?: readonly QueuedGuidance[]
  /** This page asked it to stop, and it has not ended nor the stop been refused. */
  stopping?: true
  /** This page asked to move it to the background, and no answer came yet. */
  backgrounding?: true
  /** It runs in the background, out of the turn that started it. */
  background?: true
  /** It ended on a blocker it reported, which the task list tells. */
  blocked?: true
  /** What it reported to its parent while it worked, oldest first, as the task list tells. */
  reports?: readonly string[]
  id: string
  label: string
  state: SubagentState
  tokens: number | null
  activity: string | null
  error: string | null
}

/** The turn running now, as the server names it. */
export interface RunningTurn {
  promptId: string | null
  /** This page asked it to stop, and the server has not refused. */
  stopping?: boolean
}

/** What a conversation shows: its items by key, the turns that order them,
 * and what the reducer keeps beside them so no view scans the items. */
export interface Transcript {
  entities: Readonly<Record<string, ChatItem>>
  turns: Turns
  /** The calls no word of their end has come for, as item keys. */
  openCalls: readonly string[]
  /** Counts every change to an item, so a reader away from the end knows it grew. */
  revision: number
}

/** Whether a session takes prompts: only once what it shows is current.
 * One another process holds takes none, one the server closed takes none
 * until it is opened again, and one whose host was stopped none until it
 * starts again. */
export type Readiness = "loading" | "ready" | "held" | "failed" | "closed" | "stopped"

/** The process that holds a session open, which names its pid only where
 * the platform says, and whether the server can ask it to let go. */
export interface Holder {
  pid: number | null
  kind: ProcessKind | "process"
  takeOver: boolean
  /** The statuses named a holder of the session as its load was refused, so
   * the session loads again once they name none. */
  listed: boolean
}

/** When a terminal asked to let go of a session does: once its turn ends,
 * or at once, stopping it. */
export type TakeOverWhen = "idle" | "now"

export interface SessionHistory {
  start: number
  prevCursor: number | null
  snapshotId: string
  total: number
  enabled: boolean
  reading: number | null
  failed: boolean
  /** Item keys before the load's tail, not server message units. */
  prepended: number
}

export interface ChatSession extends Transcript {
  history?: SessionHistory
  /** Where each turn-level feature started waiting, until its answer arrives. */
  decisionWaits?: Readonly<Record<string, string>>
  id: string
  /** The node that holds the session, which every request about it goes to. */
  node: NodeId
  /** Where the session runs; `null` while the server's list is consulted. */
  cwd: string | null
  /** The server does not list the session the address named. */
  missing: boolean
  /** A load waits to try again while the connection still receives earlier
   * replays, showing what it showed before. */
  catchingUp: boolean
  readiness: Readiness
  /** Who refused the load by holding the session open elsewhere. */
  blockedBy: Holder | null
  /** Why the session's latest load failed, until it loads again. */
  failure: string | null
  /** The worktree whose removal closed the session, until it loads again. */
  closedFor: string | null
  /** What a restart cut off, as the load that was told it said, while the
   * host says it is open: no later load says what it was again. */
  interrupted: Interrupted | null
  title: string | null
  /** How many item keys the session made up for items the server gave no id. */
  minted: number
  /** What every turn's usage reports add up to. */
  totals: UsageTotals
  plan: PlanEntry[]
  configOptions: SessionConfigOption[]
  /** How many settings the host left out of the browser's line limit. */
  configOmitted: number | null
  /** The mode still in force while a switch to the selected one waits for
   * the session's work, as the server last said. */
  inForce: string | null
  /** The turn running now, whoever prompted it. */
  turn: RunningTurn | null
  asks: Ask[]
  subagents: Subagent[]
  usage: { used: number; size: number } | null
  /** Each child's conversation, by subagent id. */
  childConversations: Readonly<Record<string, ChildConversation>>
  /** The child each delegating call started, by call id. */
  delegations: Readonly<Record<string, string>>
  prefill: Prefill
  /** Each working child's prefill, apart from its conversation so a progress frame changes nothing
   * else. A child's own `live.prefill` never takes progress. */
  childPrefill: Readonly<Record<string, Prefill>>
  /** The latest output of each running background shell, by task id, apart from the transcript so a push
   * changes nothing else. */
  taskOutputs?: Readonly<Record<string, LiveTaskOutput>>
}

/** The last bytes a running background shell printed, of `bytes` and `lines` (where the server said) in all, and
 * the call that started it in the conversation of `subagentId`, the session's own when absent. */
export interface LiveTaskOutput {
  invocationId: string
  toolCallId: string
  subagentId?: string
  tail: string
  bytes: number
  lines?: number
}

/** A session apart from its transcript and prefills, which streaming changes
 * frame by frame, for views that never read them. */
export type SessionFields = Omit<ChatSession, keyof Transcript | "prefill" | "childPrefill" | "taskOutputs">

export type ChatEvent =
  | { type: "reset" }
  | { type: "structured"; notification: StructuredNotification }
  /** The provider read this much of the request's prompt, as heard at `at`. `ordered` says the
   * run ends each request's progress before its response, so a later frame is the next request's. */
  | { type: "prefill"; progress: PrefillProgress; at: number | null; ordered?: true }
  | { type: "request-wait"; wait: RequestWait | null }
  | { type: "background-task"; report: TaskReport }
  | { type: "update"; update: SessionUpdate; meta?: unknown }
  | { type: "prompt-sent"; promptId: string; messageId?: string; text: string; content?: ContentBlock[] }
  | { type: "turn-started"; promptId: string | null }
  /** The person pressed stop, so every open call is being cancelled until the server says how it ended. */
  | { type: "stop-requested" }
  /** The stop did not reach the run, so its calls run on. */
  | { type: "stop-refused" }
  | {
      type: "turn-ended"
      promptId: string | null
      stopReason: StopReason | string | null
      error: string | null
      signInRefused?: SignInRefusal
      limitRefused?: Refusal
    }
  | { type: "ask"; ask: Ask }
  | { type: "ask-settled"; requestId: RequestId; answer?: string }
  | { type: "ask-refused"; requestId: RequestId; kind: RequestRefusalKind; message: string }
  | { type: "subagent"; report: SubagentReport }
  | { type: "config"; configOptions: SessionConfigOption[]; omitted: number | null }
  /** The session's replay is in, so what it shows is current. */
  | { type: "ready" }
  | { type: "notice"; text: string; ended?: NoticeItem["ended"] }
  | { type: "guidance-unread"; taskId: string }
  /** A load says which mode stays in force while a switch waits. */
  | { type: "mode-in-force"; mode: string | null }
  /** The load says whether what a restart cut off is still open, and what
   * it was if this load is the one told. */
  | { type: "interruption"; told: Interrupted | null; open: boolean }
  /** A run started, so what a restart cut off is no longer open. */
  | { type: "interruption-ended" }
  /** The server closed the session so `worktree` could be removed. */
  | { type: "closed"; worktree: string }
  /** A frame of the child `subagentId`'s own session. */
  | { type: "child"; subagentId: string; event: ChatEvent }
  | { type: "child-page"; subagentId: string; read: PageRead; page: TranscriptPage }
  | { type: "child-page-failed"; subagentId: string }
  /** The reader asked for the child's messages before the ones held. */
  | { type: "child-earlier"; subagentId: string }
  /** The reader opened the child's conversation, or the past `run` kept under `subagentId`. */
  | { type: "child-opened"; subagentId: string; run?: TaskRun }
  /** The reader asked the child to stop, or the server refused it. */
  | { type: "child-stopping"; subagentId: string; stopping: boolean }
  /** The reader asked to move the child to the background, or the server answered. */
  | { type: "child-background"; subagentId: string; standing: ChildBackground }
  /** The session's tasks, which name the call that started each. */
  | { type: "tasks"; tasks: readonly Task[] }
