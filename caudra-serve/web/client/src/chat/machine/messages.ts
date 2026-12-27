import type { ContentBlock, SessionConfigOption, SessionUpdate } from "@agentclientprotocol/sdk"

import type { AskAnswer, DeliveryNotice, RequestRefusalKind } from "@/acp/connection"
import type { ChatPlacement } from "@/center/model"
import type { CancelOutcome, GoalState, PlanChoice, QueuedDelivery, QuestionResolved } from "@/acp/controls"
import type { SignInRefusal, SubagentReport } from "@/acp/meta"
import type { ProjectQuestion } from "@/acp/project-question"
import type { StructuredNotification } from "@/acp/structured"
import type { TaskOutput, TaskReport } from "@/acp/tasks"
import type { StartMode } from "@/acp/wire"
import type { PageRead } from "@/chat/children/reconcile"
import type { OutboxEntry } from "@/chat/outbox"
import type { AskDraft } from "@/chat/question"
import type { ShellTarget } from "@/chat/side-view"
import type { Ask, ChatSession, ChildBackground, RequestId } from "@/chat/types"
import type { ModelCatalog } from "@/composer/catalog"
import type { Draft } from "@/composer/draft"
import type { NodeId } from "@/lib/node"
import type { SessionPage } from "@/sessions/meta"
import type { SocketTarget } from "@/nodes/routing"
import type { SpaceId } from "@/spaces/api"
import type { Refusal } from "@/spaces/refusal"
import type { Task, TaskRun, TranscriptPage } from "@/orchestration/model"

/** What went wrong, as plain data: the message names the server's reason,
 * and `code` is the JSON-RPC code when the server refused. */
export interface Failure {
  message: string
  code?: number
  /** What kind of refusal it is, where the server says, as `planChoice`. */
  kind?: string
  /** The server's reason alone, without the message around it. */
  details?: string
  signInRefused?: SignInRefusal
  limitRefused?: Refusal
  /** What the server asks before it starts the session. */
  confirmProject?: ProjectQuestion
  signedOut?: boolean
}

/** A session to show, as a list or the address names it. */
export type OpenTarget = { id: string; title: string | null; cwd: string | null; node?: NodeId }

export interface ListedEntry {
  sessionId: string
  cwd: string
  title?: string | null
}

/** Names the socket a message came over. */
interface Over {
  key: string
  channel: number
}

/** What the page asks of the chat. */
export type Intent =
  | { type: "OpenedSession"; listed: OpenTarget; placement: ChatPlacement }
  | { type: "OpenedInBackground"; listed: OpenTarget }
  | { type: "Resumed"; sessionId: string | null; node?: NodeId }
  | { type: "StartedNewSession"; request: string; cwd: string; model?: string; mode?: StartMode; space?: SpaceId; node: NodeId; placement: ChatPlacement }
  /** Gives up a start that waits for an answer about its folder. */
  | { type: "CancelledStart"; request: string }
  | { type: "SentPrompt"; sessionId: string; promptId: string; messageId: string; text: string; content: ContentBlock[]; draft?: Draft }
  /** Edit on a prompt waiting to go out: it waits no more, and its draft goes back to the composer. */
  | { type: "EditedHeld"; messageId: string }
  | { type: "CancelledHeld"; messageId: string }
  /** Resend on a prompt that may have reached a session that could run it twice: the person says it did not. */
  | { type: "ResentHeld"; messageId: string }
  /** Prompts another entry for the same server held: they wait after this one's own, each once. */
  | { type: "AdoptedHeld"; prompts: readonly OutboxEntry[] }
  /** Shows the saved session until its load finishes. */
  | { type: "OpenedSaved"; session: ChatSession }
  | { type: "QueuedPrompt"; sessionId: string; messageId: string; content: ContentBlock[]; delivery: QueuedDelivery; draft?: Draft }
  | { type: "ChosePlan"; sessionId: string; choice: PlanChoice; promptId: string; messageId: string }
  | { type: "KeptEditing"; sessionId: string }
  | { type: "ClickedStop"; sessionId: string }
  | { type: "AnsweredAsk"; requestId: RequestId; answer: AskAnswer }
  | { type: "EditedAsk"; sessionId: string; key: string; change: Partial<AskDraft> }
  /** Stop agent on an ask: the asker stops, the child `asker` or else the
   * session's run, and the ask's note goes to the composer, never to the agent. */
  | { type: "StoppedFromAsk"; sessionId: string; requestId: RequestId; asker: string | null }
  | { type: "ClickedReopen"; sessionId: string }
  /** The session's host stopped by hand: the chat waits for it to start again, never loading it meanwhile. */
  | { type: "HostStopped"; sessionId: string }
  /** The session's host started: a chat that waited for it loads again. */
  | { type: "HostStarted"; sessionId: string }
  | { type: "PickedDirectory"; sessionId: string; cwd: string }
  | { type: "ClickedReconnectNode"; target: SocketTarget }
  | { type: "ReleasedSession"; request: string; sessionId: string }
  | { type: "DeletedSession"; sessionId: string }
  | { type: "ChangedOption"; request: string; sessionId: string; configId: string; value: string }
  | { type: "OpenedChild"; sessionId: string; subagentId: string | null; run?: TaskRun }
  | { type: "OpenedShell"; sessionId: string; shell: ShellTarget }
  | { type: "AskedEarlier"; sessionId: string; subagentId: string }
  | { type: "StoppingChild"; sessionId: string; subagentId: string; stopping: boolean }
  | { type: "BackgroundingChild"; sessionId: string; subagentId: string; standing: ChildBackground }
  | { type: "TaskOutputRead"; sessionId: string; output: TaskOutput }
  | { type: "TookLease"; lease: string; target: SocketTarget }
  | { type: "ReleasedLease"; lease: string }
  | { type: "WorldChanged" }
  /** The sessions' controls changed, which may let a held prompt go: its session's queue emptied, or its features arrived. */
  | { type: "ControlsChanged" }

/** What a socket tells of itself. */
export type SocketMsg =
  | { type: "SocketOpened"; key: string; channel: number; features: string[]; models: ModelCatalog | null }
  | { type: "SocketFailed"; key: string; channel: number; error: Failure; code?: number }
  | { type: "SocketClosed"; key: string; channel: number; code: number }
  | { type: "RetryElapsed"; key: string }
  /** A better route to the server opened, which each open socket moves to. */
  | { type: "RouteOpened" }
  | { type: "FlushDue" }

/** What a socket's ACP host says unasked. */
export type Inbound = Over &
  (
    | { type: "ReceivedUpdate"; sessionId: string; update: SessionUpdate; meta?: unknown }
    | { type: "ReceivedStructured"; notification: StructuredNotification }
    | { type: "ReceivedTask"; report: TaskReport }
    | { type: "ReceivedDelivery"; notice: DeliveryNotice }
    | { type: "ReceivedSubagent"; report: SubagentReport }
    | { type: "GuidanceUnread"; sessionId: string; taskId: string }
    | { type: "AskArrived"; sessionId: string; ask: Ask }
    | { type: "AskAborted"; requestId: RequestId }
    | { type: "RequestResolved"; requestId: RequestId }
    | { type: "RequestRefused"; sessionId: string; requestId: RequestId; kind: RequestRefusalKind; message: string }
    | { type: "QuestionResolved"; resolved: QuestionResolved }
    | { type: "PermissionResolved"; resolved: Omit<QuestionResolved, "status"> }
    | { type: "TurnStarted"; sessionId: string; promptId: string | null }
    | { type: "TurnEnded"; sessionId: string; promptId: string | null; stopReason: string | null; error: string | null; signInRefused?: SignInRefusal; limitRefused?: Refusal }
    | { type: "RunSeen"; sessionId: string; runId: number }
    | { type: "RevertPending"; sessionId: string; pending: boolean }
    | { type: "GoalStateChanged"; sessionId: string; state: GoalState }
    | { type: "BoundaryCrossed"; sessionId: string; runId: number | null; cwd?: string; refresh?: boolean }
    | { type: "Rewound"; sessionId: string; messageId: string }
    | { type: "SessionClosed"; sessionId: string; worktree: string }
    | { type: "HostEnded"; sessionId: string }
    | { type: "Unshown"; sessionId: string }
    | { type: "InterruptionEnded"; sessionId: string }
    | { type: "ModelsChanged"; models: ModelCatalog }
  )

/** What an effect came back with. */
export type Result =
  | { type: "Listed"; restoration: number; sessions: ListedEntry[]; nextCursor: string | null }
  | { type: "ListFailed"; restoration: number; error: Failure }
  | { type: "DirectoryAnswered"; restoration: number; cwd: string | null }
  | { type: "DirectoryFailed"; restoration: number; error: Failure }
  /** `modesMeta` is the `_meta` of the answer's `modes`. */
  | { type: "LoadAnswered"; restoration: number; configOptions: SessionConfigOption[]; meta: unknown; modesMeta?: unknown }
  | { type: "RequestEarlierHistory"; sessionId: string }
  | { type: "SessionPageRead"; sessionId: string; read: number; page: SessionPage }
  | { type: "SessionPageFailed"; sessionId: string; read: number }
  | { type: "LoadFailed"; restoration: number; error: Failure }
  | { type: "HolderFound"; restoration: number; holder: { pid: number | null; takeOver: boolean } | null }
  | { type: "BackoffElapsed"; restoration: number }
  | (Over & { type: "PromptAnswered"; sessionId: string; promptId: string; steer: boolean; queued: boolean; stopReason: string })
  | (Over & { type: "PromptFailed"; sessionId: string; promptId: string; steer: boolean; queued: boolean; error: Failure })
  /** The channel closed before the prompt was written to it, so the server never saw it; its failure follows. */
  | (Over & { type: "PromptUnsent"; sessionId: string; promptId: string })
  /** A save the prompt waited for failed, so the prompt never went out. */
  | (Over & { type: "PromptPreparationFailed"; sessionId: string; promptId: string; messageId: string; steer: boolean; queued: boolean; draft: Draft; reason: string })
  | (Over & { type: "CancelAnswered"; sessionId: string; outcome: CancelOutcome | null })
  | (Over & { type: "CancelFailed"; sessionId: string; error: Failure })
  | { type: "NewSessionAnswered"; request: string; sessionId: string; configOptions: SessionConfigOption[]; meta: unknown }
  | { type: "NewSessionFailed"; request: string; channel: number; error: Failure }
  /** `space` is the one the person chose where the start waited for an answer about its folder. */
  | { type: "NewSessionRetry"; request: string; space?: SpaceId }
  | { type: "CloseAnswered"; request: string; sessionId: string }
  | { type: "CloseFailed"; request: string; error: string }
  | { type: "OptionAnswered"; request: string; sessionId: string; configOptions: SessionConfigOption[]; meta: unknown }
  | { type: "OptionFailed"; request: string; error: Failure }
  | (Over & { type: "ChildPageRead"; sessionId: string; subagentId: string; read: PageRead; page: TranscriptPage })
  | (Over & { type: "ChildPageFailed"; sessionId: string; subagentId: string; error: Failure })
  | (Over & { type: "TasksListed"; sessionId: string; tasks: readonly Task[] })
  | { type: "ReopenPlaced"; sessionId: string; cwd: string }
  | { type: "ReopenFailed"; sessionId: string; error: Failure }

export type Msg = Intent | SocketMsg | Inbound | Result
