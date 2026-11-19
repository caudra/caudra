import type { NodeId } from "@/lib/node"

export function receiptHref(node: NodeId, session: string) {
  return { pathname: "/receipt/[node]/[session]" as const, params: { node, session } }
}
