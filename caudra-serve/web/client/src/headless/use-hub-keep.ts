import { useEffect, useState } from "react"

import type { EnvClient, HubEntry, HubEnvReply } from "@/env/api"
import { STALE_HUB_ENV } from "@/env/text"
import { notLent } from "@/chat/ask-words"
import { sessionNode } from "@/chat/machine/selectors"
import type { NodeOutcome } from "@/hub-credentials/api"
import { envRefusal, refusedStale } from "@/headless/use-node-env"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { useApp, type AppState } from "@/store"
import { listedNodes } from "@/store/nodes"

/** Where keeping a secret on the hub puts it: over the entry of its name the node holds, or in a new entry. */
export type HubKeep = { kind: "replace"; entry: HubEntry; others: number } | { kind: "new" }

/** What one try to keep a value on the hub came to: the entry the node is lent, or why there is none. */
export type HubKept = { entry: string } | { problem: string }

const LENT_OUTCOMES: ReadonlySet<NodeOutcome["outcome"]> = new Set(["assigned", "already_assigned"])

/** The node a session runs on when the hub manages it and can lend it a secret. The hub's own sessions, and nodes
 * it does not manage, keep their secrets themselves. */
function hubLendingNode(state: Pick<AppState, "sessions" | "nodeListing">, sessionId: string): LinkedNode | null {
  const node = sessionNode(state, sessionId)
  if (node === SELF_NODE) return null
  return listedNodes(state).find((linked) => linked.id === node && linked.managed === true && linked.revoked_at === null) ?? null
}

/** Where keeping `name` on the hub for `node` goes, or null when the node holds the hub's own config entry of
 * that name, whose value only the hub's config changes. */
function hubKeep(reply: HubEnvReply, node: NodeId, name: string): HubKeep | null {
  const held = reply.names.find((group) => group.name === name)?.entries.find((entry) => entry.holders.includes(node))
  if (held === undefined) return { kind: "new" }
  return held.config_backed ? null : { kind: "replace", entry: held, others: held.holders.length - 1 }
}

const sameKeep = (left: HubKeep | null, right: HubKeep | null) =>
  left?.kind === right?.kind && (left?.kind !== "replace" || (right?.kind === "replace" && left.entry.id === right.entry.id))

function lentWhy(outcome: NodeOutcome | undefined): string {
  if (outcome?.held !== undefined) return `it holds ${outcome.held.label} of this name`
  return outcome?.reason ?? outcome?.code ?? outcome?.outcome ?? "the hub did not say why"
}

/** Saves `value` on the hub as `keep` says, as of `reply`, and lends a new entry to `node`. */
async function keepOnce(client: EnvClient, reply: HubEnvReply, keep: HubKeep, node: NodeId, name: string, value: string, label: string): Promise<HubKept> {
  if (keep.kind === "replace") {
    await client.changeEntry(reply.revision, keep.entry.id, { value })
    return { entry: keep.entry.id }
  }
  const created = await client.createEntry(reply.revision, { name, label, kind: "secret", value, lend_to: [node], use_on_hub: false })
  const outcome = created.lent.find((each) => each.node === node)
  return outcome !== undefined && LENT_OUTCOMES.has(outcome.outcome) ? { entry: created.entry.id } : { problem: notLent(label, lentWhy(outcome)) }
}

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

  const keep = node === null || reply === null ? null : hubKeep(reply, node.id, name)
  if (node === null || reply === null || keep === null) return null

  /** Keeps `value` on the hub, reading the entries again and trying once more when they changed under it. */
  const save = async (value: string, label: string): Promise<HubKept> => {
    try {
      return await keepOnce(client, reply, keep, node.id, name, value, label)
    } catch (error) {
      if (!refusedStale(error)) return { problem: envRefusal(error, STALE_HUB_ENV) }
      try {
        const fresh = await client.hub()
        setReply(fresh)
        const again = hubKeep(fresh, node.id, name)
        if (again === null || !sameKeep(keep, again)) return { problem: STALE_HUB_ENV }
        return await keepOnce(client, fresh, again, node.id, name, value, label)
      } catch (retried) {
        return { problem: envRefusal(retried, STALE_HUB_ENV) }
      }
    }
  }

  return { node, keep, save }
}

export type HubKeepChoice = NonNullable<ReturnType<typeof useHubKeep>>
