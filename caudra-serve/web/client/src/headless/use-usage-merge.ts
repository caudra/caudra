import { useEffect, useState } from "react"

import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"
import type { MergeTargets, UsageMerged } from "@/usage/api"

export type Loaded<T> = { state: "loading" } | { state: "failed"; message: string } | { state: "ready"; value: T }

/**
 * A merge on `node` of the usage recorded under `from`: the names it can merge into, read once, and what a merge
 * into `into`, the name `picked` or else the likeliest one, of the models the glob `model` matches, or of every
 * model when it is empty, would move, read again whenever either changes. `merge` moves it.
 */
export function useUsageMerge(node: NodeId, from: string, picked: string | null, model: string) {
  const client = useApp((state) => state.usageClient)
  const [targets, setTargets] = useState<Loaded<MergeTargets>>({ state: "loading" })
  const [plan, setPlan] = useState<Loaded<UsageMerged> | null>(null)
  const filter = model.trim() === "" ? null : model.trim()
  const into = picked ?? (targets.state === "ready" ? (targets.value.targets.find((target) => target.suggested)?.name ?? null) : null)

  useEffect(() => {
    const cancel = new AbortController()
    setTargets({ state: "loading" })
    client.mergeTargets(node, from, cancel.signal).then(
      (value) => { if (!cancel.signal.aborted) setTargets({ state: "ready", value }) },
      (cause: unknown) => { if (!cancel.signal.aborted) setTargets({ state: "failed", message: errorMessage(cause) }) },
    )
    return () => cancel.abort()
  }, [client, node, from])

  useEffect(() => {
    if (into === null) {
      setPlan(null)
      return
    }
    const cancel = new AbortController()
    setPlan({ state: "loading" })
    client.merge(node, { from, into, model: filter, dry_run: true }, cancel.signal).then(
      (value) => { if (!cancel.signal.aborted) setPlan({ state: "ready", value }) },
      (cause: unknown) => { if (!cancel.signal.aborted) setPlan({ state: "failed", message: errorMessage(cause) }) },
    )
    return () => cancel.abort()
  }, [client, node, from, into, filter])

  const merge = (): Promise<UsageMerged> => client.merge(node, { from, into: into!, model: filter, dry_run: false })
  return { targets, into, plan, merge }
}
