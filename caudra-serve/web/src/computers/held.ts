import { useCallback } from "react"

import type { Computer } from "@/computers/api"
import { markText, transferMark, type TransferMark } from "@/computers/transfers"
import type { NodeId } from "@/lib/node"
import { machineName, useApp } from "@/store"

/** Names the machines hub answers name by node ID, as `machineName` does. */
export function useMachineName(): (node: string, recorded?: string) => string {
  const nodeListing = useApp((state) => state.nodeListing)
  const info = useApp((state) => state.info)
  return useCallback((node: string, recorded?: string) => machineName({ nodeListing, info }, node, recorded), [nodeListing, info])
}

/** How a transfer holds computer `computer` of `node`, and what its card says of it, null when nothing does. */
export function useTransferHold(node: NodeId, computer: Pick<Computer, "id" | "name" | "lifecycle">): ({ mark: TransferMark } & ReturnType<typeof markText>) | null {
  const job = useApp((state) => state.transferJob)
  const name = useMachineName()
  const mark = transferMark(job, node, computer)
  return mark && { mark, ...markText(mark, name) }
}
