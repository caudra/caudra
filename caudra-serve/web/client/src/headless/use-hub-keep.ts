import { useEffect, useState } from "react"

import { keepRefusalSchema, type HubEntry, type HubEnvReply } from "@/env/api"
import { STALE_HUB_ENV } from "@/env/text"
import { HOLDERS_CHANGED, notKept } from "@/chat/ask-words"
import { sessionNode } from "@/chat/machine/selectors"
import type { NodeOutcome } from "@/hub-provider-accounts/api"
import { envRefusal } from "@/headless/use-node-env"
import { Refused } from "@/lib/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { GENERAL } from "@/spaces/api"
import { sessionSpace } from "@/spaces/scope"
import { useApp, type AppState } from "@/store"
import { listedNodes } from "@/store/nodes"

/** Where keeping a secret on the hub puts it: over the value of the secret entry of its name the node holds, which
 * `others` more nodes hold; in a new entry the node switches to from the variable or config entry it holds; or in a
 * new entry. */
export type HubKeep = { kind: "replace"; entry: HubEntry; others: number } | { kind: "switch"; entry: HubEntry } | { kind: "new" }

/** What one try to keep a value on the hub came to: the entry the node is lent and the digest of its value, or why
 * the hub kept nothing. */
export type HubKept = { entry: string; digest: string } | { problem: string }

/** The node a session runs on when the hub manages it and can lend it a secret. The hub's own sessions, and nodes
 * it does not manage, keep their secrets themselves, and the hub lends nothing to sessions outside General. */
function hubLendingNode(state: Pick<AppState, "sessions" | "nodeListing" | "statuses" | "known">, sessionId: string): LinkedNode | null {
  const node = sessionNode(state, sessionId)
  if (node === SELF_NODE || sessionSpace(state, state.known[sessionId] ?? { id: sessionId }) !== GENERAL) return null
  return listedNodes(state).find((linked) => linked.id === node && linked.managed === true && linked.revoked_at === null) ?? null
}

/** Where keeping `name` on the hub for `node` goes, as of `reply`. */
function hubKeep(reply: HubEnvReply, node: NodeId, name: string): HubKeep {
  const held = reply.names.find((group) => group.name === name)?.entries.find((entry) => entry.holders.includes(node))
  if (held === undefined) return { kind: "new" }
  if (held.kind === "variable" || held.config_backed) return { kind: "switch", entry: held }
  return { kind: "replace", entry: held, others: held.holders.filter((holder) => holder !== node).length }
}

function lentWhy(outcome: NodeOutcome | undefined): string {
  if (outcome?.held !== undefined) return `it holds ${outcome.held.label} of this name`
  return outcome?.reason ?? outcome?.code ?? outcome?.outcome ?? "the hub did not say why"
}

const keepRefusal = (error: unknown) => (error instanceof Refused ? keepRefusalSchema.safeParse(error.details).data : undefined)

/** The Keep on hub choice of a secret card for `sessionId`, or null where the session's node can't take it. The
 * value passes through to the hub and is kept nowhere. */
export function useHubKeep(sessionId: string, name: string) {
  const node = useApp((state) => hubLendingNode(state, sessionId))
  const client = useApp((state) => state.envClient)
  const [reply, setReply] = useState<HubEnvReply | null>(null)
  const nodeId = node?.id ?? null

  useEffect(() => {
    if (nodeId === null) return
    const cancel = new AbortController()
    client.hub(cancel.signal).then(
      (read) => {
        if (!cancel.signal.aborted) setReply(read)
      },
      () => undefined,
    )
    return () => cancel.abort()
  }, [client, nodeId])

  if (node === null || reply === null) return null
  const keep = hubKeep(reply, node.id, name)

  /** Keeps `value` on the hub where `keep` says, with the holders the card showed. Once they changed, it reads the
   * entries again and keeps nothing, so the user sees the new choice and saves again. */
  const save = async (value: string, label: string): Promise<HubKept> => {
    try {
      const kept = await client.keep({
        node: node.id,
        name,
        value,
        ...(keep.kind !== "replace" && { label }),
        ...(keep.kind !== "new" && { replace: { id: keep.entry.id, holders: keep.entry.holders } }),
      })
      return { entry: kept.entry.id, digest: kept.digest }
    } catch (error) {
      const refusal = keepRefusal(error)
      if (refusal?.kind === "not_kept") return { problem: notKept(lentWhy(refusal.lent.find((outcome) => outcome.node === node.id))) }
      if (refusal?.kind !== "holders_changed") return { problem: envRefusal(error, STALE_HUB_ENV) }
      try {
        setReply(await client.hub())
      } catch (reread) {
        return { problem: envRefusal(reread, STALE_HUB_ENV) }
      }
      return { problem: HOLDERS_CHANGED }
    }
  }

  return { node, keep, save }
}

export type HubKeepChoice = NonNullable<ReturnType<typeof useHubKeep>>
