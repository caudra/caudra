import type { AvailableCommand, ContentBlock } from "@agentclientprotocol/sdk"

import type { AskAnswer } from "@/acp/connection"
import type { GoalState, OptionOutcome, PlanChoice, QueuedDelivery } from "@/acp/controls"
import type { StartMode } from "@/acp/wire"
import type { ChatPlacement } from "@/center/model"
import type { PageRead } from "@/chat/children/reconcile"
import type { RequestId } from "@/chat/types"
import type { ModelCatalog } from "@/composer/catalog"
import type { Draft } from "@/composer/draft"
import type { NodeId } from "@/lib/node"
import type { SocketTarget } from "@/nodes/routing"
import type { Failure, Msg } from "@/chat/machine/messages"
import type { SpaceId } from "@/spaces/api"

/** Names the socket an effect runs over. */
interface Over {
  key: string
  channel: number
}

export type Effect =
  | { type: "OpenSocket"; key: string; target: SocketTarget; channel: number }
  | { type: "CloseSocket"; key: string; channel: number }
  | { type: "StartTimer"; id: string; ms: number; then: Msg }
  | { type: "CancelTimer"; id: string }
  | { type: "ScheduleFlush" }
  | (Over & { type: "ListPage"; restoration: number; cursor?: string })
  | { type: "AskDirectory"; target: SocketTarget; sessionId: string; restoration: number }
  | { type: "AbortDirectories"; key: string }
  | (Over & { type: "Load"; restoration: number; sessionId: string; cwd: string; recoverHost: boolean })
  | (Over & { type: "ReadSessionPage"; sessionId: string; read: number; cursor: number; snapshotId: string })
  | { type: "FetchHolder"; target: SocketTarget; restoration: number; sessionId: string }
  | { type: "AskWhereReopened"; target: SocketTarget; sessionId: string }
  | (Over & {
      type: "Send"
      sessionId: string
      promptId: string
      messageId: string
      content: ContentBlock[]
      steer: boolean
      /** What goes back to the composer when the prompt cannot go out. */
      draft: Draft
      delivery?: QueuedDelivery
      planChoice?: PlanChoice
    })
  | (Over & { type: "CancelRun"; sessionId: string; runId: number | null })
  | (Over & { type: "CancelTurn"; sessionId: string })
  | { type: "AnswerAsk"; requestId: RequestId; answer: AskAnswer }
  | (Over & { type: "ReadChildPage"; sessionId: string; subagentId: string; read: PageRead })
  | (Over & { type: "ListTasks"; sessionId: string })
  | (Over & { type: "NewSession"; request: string; cwd: string; model?: string; mode?: StartMode; space?: SpaceId })
  | (Over & { type: "CloseSession"; request: string; sessionId: string })
  | (Over & { type: "SetOption"; request: string; sessionId: string; configId: string; value: string })
  | { type: "LeaseReady"; lease: string; channel: number }
  | { type: "LeaseFailed"; lease: string; error: Failure }
  /** `option` answers a `ChangedOption` request. `cancelled` marks a start the person gave up. */
  | { type: "Done"; request: string; error?: string; option?: OptionOutcome; session?: string; cancelled?: true }
  | { type: "Held"; sessionId: string; count: number }
  | { type: "ReceiveSessionMeta"; sessionId: string; meta: unknown }
  | { type: "SeeRun"; sessionId: string; runId: number | null }
  | { type: "SetRevertPending"; sessionId: string; pending: boolean }
  /** Keeps the later revision. Null forgets the goal of a session that closed. */
  | { type: "SetGoalState"; sessionId: string; state: GoalState | null }
  /** Lets the owner's next goal state replace the held one, whatever its revision. */
  | { type: "StaleGoalState"; sessionId: string }
  | { type: "DiscardReview"; sessionId: string }
  | { type: "EndRun"; sessionId: string }
  | { type: "RefreshQueue"; sessionId: string }
  | { type: "RefreshSessions" }
  | { type: "RefreshProjects"; cwd?: string; node?: NodeId }
  /** Names the session in the address and shows its chat as `placement` says. */
  | { type: "ShowSession"; sessionId: string; placement: ChatPlacement }
  | { type: "CloseChat"; sessionId: string }
  | { type: "Attribute"; sessionId: string; messageId: string; label: string }
  /** Puts the draft of a prompt the server did not take back in its session's
   * composer, after what the composer holds now. */
  | { type: "ReturnDraft"; sessionId: string; draft: Draft }
  /** Takes a draft `ReturnDraft` put back out of the composer again, as its prompt goes out once more. */
  | { type: "TakeDraft"; sessionId: string; draft: Draft }
  | { type: "SetCommands"; sessionId: string; commands: AvailableCommand[] }
  | { type: "SetServerFeatures"; features: string[] }
  | { type: "SetModels"; models: ModelCatalog }
  | { type: "ShowSignIn" }

export const NO_EFFECTS: readonly Effect[] = Object.freeze([])
