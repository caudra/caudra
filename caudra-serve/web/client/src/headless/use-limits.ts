import { useCallback, useEffect, useState } from "react"

import type { NodeId } from "@/lib/node"
import { LIMITS_READ_OPERATION, type LimitsClient, type LimitsReply } from "@/limits/api"
import { draftOf, LIMITS_NOT_APPLIED, LIMITS_SAVED, limitsFailure, limitsOf, type LimitsDraft, type LimitsFailure } from "@/limits/form"
import type { SettingsClient } from "@/settings/api"
import { useApp } from "@/store"

/** A node's link limits as the page shows them: not read yet, not served by the node, unreadable, or read. */
export type LimitsView =
  | { state: "loading" }
  | { state: "unsupported" }
  | { state: "failed"; message: string }
  | { state: "ready"; reply: LimitsReply }

export interface LimitsForm {
  view: LimitsView
  /** What the form shows: the user's edit, else the limits this hub set, else those in force. */
  draft: LimitsDraft | null
  /** Whether the user changed anything since the last read. */
  edited: boolean
  failure: LimitsFailure | null
  notice: string | null
  saving: boolean
  edit: (draft: LimitsDraft) => void
  save: () => Promise<void>
  /** Reads the limits again and drops the edit. */
  reload: () => void
}

async function readLimits(capabilities: SettingsClient, client: LimitsClient, node: NodeId, signal: AbortSignal): Promise<LimitsView> {
  const operations = await capabilities.operations(node, signal)
  if (!operations.includes(LIMITS_READ_OPERATION)) return { state: "unsupported" }
  return { state: "ready", reply: await client.read(node, signal) }
}

/** The link limits form of `node`, which this hub manages. A save replaces what the hub sets, against the
 * revision the page read. */
export function useNodeLimits(node: NodeId): LimitsForm {
  const client = useApp((state) => state.limitsClient)
  const capabilities = useApp((state) => state.settingsClient)
  const [view, setView] = useState<LimitsView>({ state: "loading" })
  const [edited, setEdited] = useState<LimitsDraft | null>(null)
  const [failure, setFailure] = useState<LimitsFailure | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [generation, setGeneration] = useState(0)

  useEffect(() => {
    const cancel = new AbortController()
    setView({ state: "loading" })
    readLimits(capabilities, client, node, cancel.signal).then(
      (read) => { if (!cancel.signal.aborted) setView(read) },
      (error: unknown) => { if (!cancel.signal.aborted) setView({ state: "failed", message: error instanceof Error ? error.message : String(error) }) },
    )
    return () => cancel.abort()
  }, [capabilities, client, node, generation])

  const reload = useCallback(() => {
    setEdited(null)
    setFailure(null)
    setNotice(null)
    setGeneration((current) => current + 1)
  }, [])

  const edit = useCallback((draft: LimitsDraft) => {
    setEdited(draft)
    setNotice(null)
  }, [])

  const save = useCallback(async () => {
    if (view.state !== "ready" || edited === null) return
    setSaving(true)
    setFailure(null)
    try {
      const reply = await client.write(node, view.reply.revision, limitsOf(edited))
      setView({ state: "ready", reply })
      setEdited(null)
      setNotice(reply.applied === false ? LIMITS_NOT_APPLIED : LIMITS_SAVED)
    } catch (error) {
      setFailure(limitsFailure(error))
    } finally {
      setSaving(false)
    }
  }, [client, node, view, edited])

  const draft = edited ?? (view.state === "ready" ? draftOf(view.reply.managed ?? view.reply.effective) : null)
  return { view, draft, edited: edited !== null, failure, notice, saving, edit, save, reload }
}
