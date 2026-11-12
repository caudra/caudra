import type { AvailableCommand, ContentBlock } from "@agentclientprotocol/sdk"

import type { AskAnswer } from "@/acp/connection"
import type { QueuedDelivery } from "@/acp/controls"
import type { ChatPlacement } from "@/center/model"
import type { PageRead } from "@/chat/children/reconcile"
import type { RequestId } from "@/chat/types"
import type { ModelCatalog } from "@/composer/catalog"
import type { NodeId } from "@/lib/node"
import type { InstanceTarget } from "@/nodes/routing"
import type { Failure, Msg } from "@/chat/machine/messages"

/** Names the socket an effect runs over. */
interface Over {
  key: string
  channel: number
}

export type Effect =
  | { type: "OpenSocket"; key: string; target: InstanceTarget; channel: number }
  | { type: "CloseSocket"; key: string; channel: number }
  | { type: "StartTimer"; id: string; ms: number; then: Msg }
  | { type: "CancelTimer"; id: string }
  | { type: "ScheduleFlush" }
  | (Over & { type: "ListPage"; restoration: number; cursor?: string })
  | { type: "AskDirectory"; target: InstanceTarget; sessionId: string; restoration: number }
  | { type: "AbortDirectories"; key: string }
  | (Over & { type: "Load"; restoration: number; sessionId: string; cwd: string })
  | { type: "FetchHolder"; target: InstanceTarget; restoration: number; sessionId: string }
  | { type: "AskWhereReopened"; target: InstanceTarget; sessionId: string }
  | (Over & {
      type: "Send"
      sessionId: string
      promptId: string
      messageId: string
      content: ContentBlock[]
      steer: boolean
      delivery?: QueuedDelivery
    })
  | (Over & { type: "CancelRun"; sessionId: string; runId: number | null })
  | (Over & { type: "CancelTurn"; sessionId: string })
  | { type: "AnswerAsk"; requestId: RequestId; answer: AskAnswer }
  | (Over & { type: "ReadChildPage"; sessionId: string; subagentId: string; read: PageRead })
  | (Over & { type: "ListTasks"; sessionId: string })
  | (Over & { type: "NewSession"; request: string; cwd: string; model?: string })
  | (Over & { type: "CloseSession"; request: string; sessionId: string })
  | (Over & { type: "SetOption"; request: string; sessionId: string; configId: string; value: string })
  | { type: "LeaseReady"; lease: string; channel: number }
  | { type: "LeaseFailed"; lease: string; error: Failure }
  | { type: "Done"; request: string; error?: string }
  | { type: "Held"; sessionId: string; count: number }
  | { type: "ReceiveSessionMeta"; sessionId: string; meta: unknown }
  | { type: "SeeRun"; sessionId: string; runId: number | null }
  | { type: "EndRun"; sessionId: string }
  | { type: "RefreshQueue"; sessionId: string }
  | { type: "RefreshSessions" }
  | { type: "RefreshProjects"; cwd?: string; node?: NodeId }
  /** Names the session in the address and shows its chat as `placement` says. */
  | { type: "ShowSession"; sessionId: string; placement: ChatPlacement }
  | { type: "CloseChat"; sessionId: string }
  | { type: "Attribute"; sessionId: string; messageId: string; label: string }
  | { type: "SetCommands"; sessionId: string; commands: AvailableCommand[] }
  | { type: "SetServerFeatures"; features: string[] }
  | { type: "SetModels"; models: ModelCatalog }
  | { type: "ShowSignIn" }

export const NO_EFFECTS: readonly Effect[] = Object.freeze([])
