import { useContext, type ReactNode } from "react"

import { ServicesContext } from "@/chat/transcript"
import type { ToolItem } from "@/chat/types"

import { DelegationCard } from "./delegation-card"
import { useDelegatedAt } from "./source"

/** The delegating call `callId` as the card of the child it started, in
 * place of the call. A call that started no child, or null, draws `children`, the call. */
export function DelegatedCall({ callId, item, children }: { callId: string | null; item?: ToolItem; children: ReactNode }) {
  const delegated = useDelegatedAt(callId, useContext(ServicesContext).sessionId)
  return delegated === undefined ? children : <DelegationCard subagentId={delegated} item={item} />
}
