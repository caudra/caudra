import { useEffect, useState } from "react"

import { LENT_POLL_MS, LENT_POLL_TRIES } from "@/headless/use-models"
import type { HubResource, NodeOutcome } from "@/hub-provider-accounts/api"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import type { ModelClass, ModelsReply } from "@/models/api"
import { refusalOf } from "@/models/form"
import { useApp } from "@/store"

const READS_AT_ONCE = 4

/** What putting a lent model in use did on one node: in use, refused with why, or not done because the node was
 * offline or did not list the model yet. */
export type LentUse = { node: NodeId } & ({ state: "used" } | { state: "refused"; message: string } | { state: "unlisted" })

/** Runs `task` on each of `items`, at most `limit` at once, answering each result in the order of `items`. */
async function eachBounded<Item, Result>(items: readonly Item[], limit: number, task: (item: Item) => Promise<Result>): Promise<Result[]> {
  const results: Result[] = []
  let next = 0
  const worker = async () => {
    while (next < items.length) {
      const index = next++
      results[index] = await task(items[index] as Item)
    }
  }
  await Promise.all(Array.from({ length: Math.min(limit, items.length) }, worker))
  return results
}

const pause = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms))
const listsLent = (reply: ModelsReply, kind: ModelClass, name: string) => reply[kind].endpoints.some((endpoint) => endpoint.source === "hub" && endpoint.name === name)

/** Offers to put the model `resource` lends in use on the nodes `results` just assigned it to whose class of models
 * is off. Each node is read first, and read again until it lists the model, a few reads at most, before the model is
 * chosen against the revision that read. A node read as offline or not listing it yet is left to its Models tab. */
export function useLentOffer(resource: HubResource, results: readonly NodeOutcome[], online: (node: string) => boolean, pollMs = LENT_POLL_MS) {
  const client = useApp((state) => state.modelsClient)
  const kind = resource.kind === "endpoint" ? resource.class : null
  const name = resource.kind === "endpoint" ? resource.name : null
  const assigned = results.flatMap((result) => {
    const node = nodeIdSchema.safeParse(result.node)
    return result.outcome === "assigned" && node.success && online(result.node) ? [node.data] : []
  })
  const assignedKey = assigned.join(" ")
  const [offNodes, setOffNodes] = useState<NodeId[]>([])
  const [outcomes, setOutcomes] = useState<LentUse[] | null>(null)
  const [using, setUsing] = useState(false)

  useEffect(() => {
    setOffNodes([])
    setOutcomes(null)
    if (kind === null || assignedKey === "") return
    const cancel = new AbortController()
    const nodes = assignedKey.split(" ").map((node) => nodeIdSchema.parse(node))
    void eachBounded(nodes, READS_AT_ONCE, async (node) => {
      const reply = await client.read(node, cancel.signal).catch(() => null)
      return reply?.[kind].active === null ? [node] : []
    }).then((off) => { if (!cancel.signal.aborted) setOffNodes(off.flat()) })
    return () => cancel.abort()
  }, [client, kind, assignedKey])

  const chooseOn = async (node: NodeId, kind: ModelClass, name: string): Promise<LentUse> => {
    if (!online(node)) return { node, state: "unlisted" }
    for (let tries = 0; tries <= LENT_POLL_TRIES; tries++) {
      if (tries > 0) await pause(pollMs)
      const reply = await client.read(node).catch(() => null)
      if (reply === null) return { node, state: "unlisted" }
      if (!listsLent(reply, kind, name)) continue
      try {
        await client.activate(node, reply.revision, kind, { name, source: "hub" })
        return { node, state: "used" }
      } catch (error) {
        return { node, state: "refused", message: refusalOf(error) }
      }
    }
    return { node, state: "unlisted" }
  }

  /** Puts the model in use on every node offered. */
  const putInUse = async () => {
    if (kind === null || name === null) return
    setUsing(true)
    try {
      setOutcomes(await eachBounded(offNodes, READS_AT_ONCE, (node) => chooseOn(node, kind, name)))
    } finally {
      setUsing(false)
    }
  }

  return { kind, name, offNodes, outcomes, using, putInUse }
}
