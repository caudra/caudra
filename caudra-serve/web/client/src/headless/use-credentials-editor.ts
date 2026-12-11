import { useCallback, useEffect, useRef, useState } from "react"

import type { Credentials, ProviderCredentials } from "@/credentials/api"
import {
  CREDENTIALS_SAVED,
  CREDENTIALS_SAVED_NEW_SESSION,
  CREDENTIALS_SAVED_RESTART,
  credentialsFailure,
  acrossChanged,
  acrossProblem,
  patchSize,
  poolDraft,
  poolPatch,
  thresholdProblem,
  type CredentialsFailure,
  type PoolDraft,
} from "@/credentials/pool"
import { strategyValues, type StrategyValues } from "@/bulk/apply"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"

export interface CredentialsEditor {
  /** What the card of `provider` shows: the user's edit, else what the node holds. */
  draft: (provider: ProviderCredentials) => PoolDraft
  /** The providers Auto moves a conversation across, as the page shows them. */
  across: string[]
  edit: (provider: ProviderCredentials, change: Partial<PoolDraft>) => void
  editAcross: (providers: string[]) => void
  /** How many choices differ from what the node holds. */
  changes: number
  /** A save would be refused for what the page shows, such as thresholds out of order. */
  invalid: boolean
  /** A save is under way, so nothing can be edited until it ends. */
  saving: boolean
  failure: CredentialsFailure | null
  notice: string | null
  /** How Auto chose for each provider saved from this page before its last save, which tells other nodes still on it apart. */
  previous: Readonly<Record<string, StrategyValues>>
  save: () => Promise<void>
  useHere?: (provider: string, credential: string, on: boolean) => Promise<void>
  /** Drops every edit. */
  discard: () => void
  /** Drops every edit and reads the credentials again, as after a change elsewhere. */
  reload: () => void
}

/**
 * Edits of how Auto chooses among `credentials`' providers, saved together as the node's settings are. A save sends one
 * change per provider the page changed, then the providers to move across, each against the revision the last one
 * left, starting from the one the page read when the first edit was made. Nothing can be edited while a save runs.
 * Each change the node takes stays on the page, no longer counted as unsaved, until the credentials read again, so a
 * failed save or a failed read keeps both what was saved and what was not. `reload` reads the list again.
 */
export function useCredentialsEditor(node: NodeId, credentials: Credentials | null, reload: () => Promise<void>): CredentialsEditor {
  const writer = useApp((state) => state.credentialsWriter)
  const [drafts, setDrafts] = useState<Record<string, PoolDraft>>({})
  const [acrossDraft, setAcrossDraft] = useState<string[] | null>(null)
  const [saved, setSaved] = useState<{ drafts: Record<string, PoolDraft>; across: string[] | null }>({ drafts: {}, across: null })
  const [revision, setRevision] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const inFlight = useRef(false)
  const [failure, setFailure] = useState<CredentialsFailure | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [previous, setPrevious] = useState<Readonly<Record<string, StrategyValues>>>({})

  const read = credentials?.revision
  const editing = Object.keys(drafts).length > 0 || acrossDraft !== null
  const latest = useRef(editing)
  latest.current = editing
  useEffect(() => {
    setSaved({ drafts: {}, across: null })
    if (!latest.current) setRevision(null)
  }, [read])

  const providers = credentials?.providers ?? []
  const draft = useCallback(
    (provider: ProviderCredentials) => drafts[provider.provider] ?? saved.drafts[provider.provider] ?? poolDraft(provider),
    [drafts, saved],
  )
  const across = acrossDraft ?? saved.across ?? credentials?.across ?? []

  const started = () => {
    setRevision((held) => held ?? read ?? null)
    setNotice(null)
  }

  const edit = (provider: ProviderCredentials, change: Partial<PoolDraft>) => {
    if (saving) return
    started()
    setDrafts((held) => ({ ...held, [provider.provider]: { ...(held[provider.provider] ?? draft(provider)), ...change } }))
  }

  const editAcross = (order: string[]) => {
    if (saving) return
    started()
    setAcrossDraft(order)
  }

  const patches = providers
    .filter((provider) => drafts[provider.provider] !== undefined)
    .map((provider) => ({ provider, draft: drafts[provider.provider]!, patch: poolPatch(provider, drafts[provider.provider]!) }))
    .filter(({ patch }) => patchSize(patch) > 0)
  const acrossEdited = credentials !== null && acrossDraft !== null && acrossChanged(credentials, acrossDraft)
  const changes = patches.reduce((total, { patch }) => total + patchSize(patch), acrossEdited ? 1 : 0)
  const invalid =
    providers.some((provider) => drafts[provider.provider] !== undefined && thresholdProblem(drafts[provider.provider]!) !== null) ||
    (acrossEdited && acrossProblem(acrossDraft) !== null)

  const discard = useCallback(() => {
    setDrafts({})
    setAcrossDraft(null)
    setRevision(null)
    setFailure(null)
  }, [])

  const save = async () => {
    let current = revision ?? read
    if (current === undefined || changes === 0 || invalid || inFlight.current) return
    inFlight.current = true
    setSaving(true)
    setFailure(null)
    let restart = false
    let wrote = false
    const done: string[] = []
    try {
      for (const { provider, draft: sent, patch } of patches) {
        const changed = await writer.change(node, provider.provider, current, patch)
        setPrevious((held) => ({ ...held, [provider.provider]: strategyValues(provider) }))
        current = changed.revision
        done.push(provider.name)
        wrote = true
        restart ||= changed.applies === "restart"
        setRevision(current)
        setSaved((held) => ({ ...held, drafts: { ...held.drafts, [provider.provider]: sent } }))
        setDrafts(({ [provider.provider]: _, ...rest }) => rest)
      }
      if (acrossEdited) {
        const sent = acrossDraft
        current = (await writer.changeAcross(node, current, sent)).revision
        wrote = true
        setRevision(current)
        setSaved((held) => ({ ...held, across: sent }))
        setAcrossDraft(null)
      }
      setNotice(restart ? CREDENTIALS_SAVED_RESTART : acrossEdited ? CREDENTIALS_SAVED_NEW_SESSION : CREDENTIALS_SAVED)
    } catch (error) {
      setFailure({ ...credentialsFailure(error), ...(done.length > 0 && { saved: done }) })
    } finally {
      if (wrote) await reload().catch(() => {})
      inFlight.current = false
      setSaving(false)
    }
  }

  return {
    draft,
    across,
    edit,
    editAcross,
    changes,
    invalid,
    saving,
    failure,
    notice,
    previous,
    save,
    useHere: read === undefined ? undefined : async (provider, credential, on) => {
      if (inFlight.current) return
      inFlight.current = true
      setSaving(true)
      setFailure(null)
      setNotice(null)
      try {
        const change = await writer.change(node, provider, read, { lend_only: { [credential]: !on } })
        setRevision((held) => held === read ? change.revision : held)
        setNotice(CREDENTIALS_SAVED)
        await reload().catch(() => {})
      } catch (error) {
        const failed = credentialsFailure(error)
        setFailure(failed)
        if (failed.kind === "stale") await reload().catch(() => {})
      } finally {
        inFlight.current = false
        setSaving(false)
      }
    },
    discard,
    reload: () => {
      discard()
      void reload().catch(() => {})
    },
  }
}
