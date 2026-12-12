import { useCallback, useEffect, useRef, useState } from "react"

import type { ProviderAccounts, ProviderAccountPool } from "@/provider-accounts/api"
import { renamedText, renameFailure, SAVE_BEFORE_RENAMING, WAIT_BEFORE_RENAMING, type RenameFailure } from "@/provider-accounts/rename"
import {
  PROVIDER_ACCOUNTS_SAVED,
  PROVIDER_ACCOUNTS_SAVED_NEW_SESSION,
  PROVIDER_ACCOUNTS_SAVED_RESTART,
  providerAccountsFailure,
  acrossChanged,
  acrossProblem,
  patchSize,
  poolDraft,
  poolPatch,
  thresholdProblem,
  type ProviderAccountsFailure,
  type PoolDraft,
} from "@/provider-accounts/pool"
import { strategyValues, type StrategyValues } from "@/bulk/apply"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"

export interface ProviderAccountsEditor {
  /** What the card of `provider` shows: the user's edit, else what the node holds. */
  draft: (provider: ProviderAccountPool) => PoolDraft
  /** The providers Auto moves a conversation across, as the page shows them. */
  across: string[]
  edit: (provider: ProviderAccountPool, change: Partial<PoolDraft>) => void
  editAcross: (providers: string[]) => void
  /** How many choices differ from what the node holds. */
  changes: number
  /** A save would be refused for what the page shows, such as thresholds out of order. */
  invalid: boolean
  /** A save is under way, so nothing can be edited until it ends. */
  saving: boolean
  failure: ProviderAccountsFailure | null
  notice: string | null
  /** How Auto chose for each provider saved from this page before its last save, which tells other nodes still on it apart. */
  previous: Readonly<Record<string, StrategyValues>>
  save: () => Promise<void>
  useHere?: (provider: string, providerAccount: string, on: boolean) => Promise<void>
  /** Renames `provider`'s account `from` to `to` and reads the accounts again, refused while edits are unsaved, as the
   * read after it would drop them. Answers why it fell short, null once it is renamed, even when its lending to nodes
   * kept the old name, which `failure` then says. Absent while the node takes no changes. */
  rename?: (provider: ProviderAccountPool, from: string, to: string) => Promise<RenameFailure | null>
  /** Drops every edit. */
  discard: () => void
  /** Drops every edit and reads the accounts again, as after a change elsewhere. */
  reload: () => void
}

/**
 * Edits of how Auto chooses among `providerAccounts`' providers, saved together as the node's settings are. A save sends one
 * change per provider the page changed, then the providers to move across, each against the revision the last one
 * left, starting from the one the page read when the first edit was made. Nothing can be edited while a save runs.
 * Each change the node takes stays on the page, no longer counted as unsaved, until the accounts read again, so a
 * failed save or a failed read keeps both what was saved and what was not. `reload` reads the list again.
 */
export function useProviderAccountsEditor(node: NodeId, providerAccounts: ProviderAccounts | null, reload: () => Promise<void>): ProviderAccountsEditor {
  const writer = useApp((state) => state.providerAccountsWriter)
  const [drafts, setDrafts] = useState<Record<string, PoolDraft>>({})
  const [acrossDraft, setAcrossDraft] = useState<string[] | null>(null)
  const [saved, setSaved] = useState<{ drafts: Record<string, PoolDraft>; across: string[] | null }>({ drafts: {}, across: null })
  const [revision, setRevision] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const inFlight = useRef(false)
  const [failure, setFailure] = useState<ProviderAccountsFailure | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [previous, setPrevious] = useState<Readonly<Record<string, StrategyValues>>>({})

  const read = providerAccounts?.revision
  const editing = Object.keys(drafts).length > 0 || acrossDraft !== null
  const latest = useRef(editing)
  latest.current = editing
  useEffect(() => {
    setSaved({ drafts: {}, across: null })
    if (!latest.current) setRevision(null)
  }, [read])

  const providers = providerAccounts?.providers ?? []
  const draft = useCallback(
    (provider: ProviderAccountPool) => drafts[provider.provider] ?? saved.drafts[provider.provider] ?? poolDraft(provider),
    [drafts, saved],
  )
  const across = acrossDraft ?? saved.across ?? providerAccounts?.across ?? []

  const started = () => {
    setRevision((held) => held ?? read ?? null)
    setNotice(null)
  }

  const edit = (provider: ProviderAccountPool, change: Partial<PoolDraft>) => {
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
  const acrossEdited = providerAccounts !== null && acrossDraft !== null && acrossChanged(providerAccounts, acrossDraft)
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
      setNotice(restart ? PROVIDER_ACCOUNTS_SAVED_RESTART : acrossEdited ? PROVIDER_ACCOUNTS_SAVED_NEW_SESSION : PROVIDER_ACCOUNTS_SAVED)
    } catch (error) {
      setFailure({ ...providerAccountsFailure(error), ...(done.length > 0 && { saved: done }) })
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
    useHere: read === undefined ? undefined : async (provider, providerAccount, on) => {
      if (inFlight.current) return
      inFlight.current = true
      setSaving(true)
      setFailure(null)
      setNotice(null)
      try {
        const change = await writer.change(node, provider, read, { lend_only: { [providerAccount]: !on } })
        setRevision((held) => held === read ? change.revision : held)
        setNotice(PROVIDER_ACCOUNTS_SAVED)
        await reload().catch(() => {})
      } catch (error) {
        const failed = providerAccountsFailure(error)
        setFailure(failed)
        if (failed.kind === "stale") await reload().catch(() => {})
      } finally {
        inFlight.current = false
        setSaving(false)
      }
    },
    rename: read === undefined ? undefined : async (provider, from, to) => {
      if (inFlight.current) return { kind: "refused", message: WAIT_BEFORE_RENAMING }
      if (changes > 0) return { kind: "refused", message: SAVE_BEFORE_RENAMING }
      inFlight.current = true
      setSaving(true)
      setFailure(null)
      setNotice(null)
      try {
        await writer.rename(node, provider.provider, read, from, to)
        discard()
        setNotice(renamedText(from, to))
        await reload().catch(() => {})
        return null
      } catch (error) {
        const failed = renameFailure(error, provider.name, from, to)
        if (failed.kind === "refused") return failed
        if (failed.kind === "renamed") {
          discard()
          setFailure({ kind: "lending_kept", message: failed.message })
        }
        await reload().catch(() => {})
        return failed.kind === "renamed" ? null : failed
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
