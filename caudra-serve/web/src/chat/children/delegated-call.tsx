import { useContext, type ReactNode } from "react"

import { ServicesContext } from "@/chat/transcript"
import type { ToolItem } from "@/chat/types"

import { DelegationCard } from "./delegation-card"
import { useDelegatedAt } from "./source"
import { useVendorChild, VendorCard } from "./vendor/card"

/** The delegating call `callId` with the card of the child it started, as
 * the child's tier draws it: a child with a session of its own in place of
 * the call, a Vendor child's card under it, which `call` draws given that
 * card. A call that started no child, or null, draws the call alone. */
export function DelegatedCall({ callId, item, call }: { callId: string | null; item?: ToolItem; call: (card: ReactNode) => ReactNode }) {
  const delegated = useDelegatedAt(callId, useContext(ServicesContext).sessionId)
  const vendorChild = useVendorChild(delegated)
  if (delegated !== undefined && vendorChild === undefined) return <DelegationCard subagentId={delegated} item={item} />
  return call(vendorChild && <VendorCard subagent={vendorChild} underCall />)
}
