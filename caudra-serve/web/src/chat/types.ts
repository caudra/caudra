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

import type { AskedQuestion, QuestionSource } from "@/acp/controls"
import type { Interrupted, SubagentReport, SubagentState } from "@/acp/meta"
import type { StructuredTool, StructuredEvent, StructuredNotification } from "@/acp/structured"
import type { TaskReport } from "@/acp/tasks"
import type { NodeId } from "@/lib/node"
import type { MediaItem } from "@/media/model"
import type { ProcessKind } from "@/status/stream"

export type RequestId = string | number | null
export type Role = "user" | "agent" | "thought"

export interface MessageItem {
  type: "message"
  key: string
  role: Role
  text: string
  media?: MediaItem[]
  local?: "pending" | "echoed"
  durationMs?: number
}

/** A call still pending or running when its turn ended is shown ended. */
export type ToolCardStatus = ToolCallStatus | "interrupted"

export interface ToolCallState {
  structured?: StructuredTool
  tail?: string
  decisions?: Extract<StructuredEvent, { type: "decision" | "decision_pending" }>[]
  title: string
  toolName: string | null
  kind: ToolKind | null
  status: ToolCardStatus
  content: ToolCallContent[]
  rawInput: unknown
  rawOutput: unknown
  subagentId: string | null
}

export interface ToolItem {
  type: "tool"
  key: string
  id: string
  call: ToolCallState
  /** What updates set before the `tool_call` itself arrived, if it has not. */
  early: Partial<ToolCallState> | null
}

export interface NoticeItem {
  type: "notice"
  key: string
  text: string
}

export type TimelineEventItem =
  | { type: "usage"; key: string; event: Extract<StructuredEvent, { type: "turnUsage" }> }
  | { type: "compaction"; key: string; complete: boolean }
  | { type: "plan"; key: string; entries: PlanEntry[] }
  | { type: "ask"; key: string; ask: Ask; settled: boolean }
  | { type: "subagent"; key: string; subagent: Subagent }
  | { type: "task"; key: string; task: TaskReport }
  | { type: "deferred-event"; key: string; notification: StructuredNotification }

export type ChatItem = MessageItem | ToolItem | NoticeItem | TimelineEventItem

export type Ask =
  | {
      kind: "permission"
      requestId: RequestId
      toolCall: ToolCallUpdate
      options: PermissionOption[]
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
    }

export interface Subagent {
  output?: string
  model?: string
  durationMs?: number
  toolCalls?: number
  promptId?: string
  id: string
  label: string
  state: SubagentState
  tokens: number | null
  activity: string | null
  error: string | null
}

export interface Turn {
  promptId: string | null
}

/** Whether a session takes prompts: only once what it shows is current.
 * One another process holds takes none, and one
 * the server closed takes none until it is opened again. */
export type Readiness = "loading" | "ready" | "held" | "failed" | "closed"

/** The process that holds a session open, which names its pid only where
 * the platform says, and whether the server can ask it to let go. */
export interface Holder {
  pid: number | null
  kind: ProcessKind | "process"
  takeOver: boolean
}

/** When a terminal asked to let go of a session does: once its turn ends,
 * or at once, stopping it. */
export type TakeOverWhen = "idle" | "now"

export interface ChatSession {
  id: string
  /** The node that holds the session, which every request about it goes to. */
  node: NodeId
  instance?: string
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
  items: ChatItem[]
  /** Item position by key, so a chunk finds its message without a scan. */
  positions: Record<string, number>
  plan: PlanEntry[]
  configOptions: SessionConfigOption[]
  /** How many settings the host left out of the browser's line limit. */
  configOmitted: number | null
  /** The turn running now, whoever prompted it. */
  turn: Turn | null
  asks: Ask[]
  subagents: Subagent[]
  usage: { used: number; size: number } | null
}

export type ChatEvent =
  | { type: "reset" }
  | { type: "structured"; notification: StructuredNotification }
  | { type: "background-task"; report: TaskReport }
  | { type: "update"; update: SessionUpdate; meta?: unknown }
  | { type: "prompt-sent"; promptId: string; messageId?: string; text: string; steer: boolean; content?: ContentBlock[] }
  | { type: "turn-started"; promptId: string | null }
  | {
      type: "turn-ended"
      promptId: string | null
      stopReason: StopReason | string | null
      error: string | null
    }
  | { type: "ask"; ask: Ask }
  | { type: "ask-settled"; requestId: RequestId }
  | { type: "ask-refused"; requestId: RequestId; message: string }
  | { type: "subagent"; report: SubagentReport }
  | { type: "config"; configOptions: SessionConfigOption[]; omitted: number | null }
  /** The session's replay is in, so what it shows is current. */
  | { type: "ready" }
  | { type: "notice"; text: string }
  /** The load says whether what a restart cut off is still open, and what
   * it was if this load is the one told. */
  | { type: "interruption"; told: Interrupted | null; open: boolean }
  /** A run started, so what a restart cut off is no longer open. */
  | { type: "interruption-ended" }
  /** The server closed the session so `worktree` could be removed. */
  | { type: "closed"; worktree: string }
