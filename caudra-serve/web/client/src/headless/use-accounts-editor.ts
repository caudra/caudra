import { useCallback, useState } from "react"

import type { Accounts, ProviderAccounts } from "@/accounts/api"
import {
  ACCOUNTS_SAVED,
  ACCOUNTS_SAVED_RESTART,
  accountsFailure,
  acrossChanged,
  acrossProblem,
  patchSize,
  poolDraft,
  poolPatch,
  thresholdProblem,
  type AccountsFailure,
  type PoolDraft,
} from "@/accounts/pool"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"

export interface AccountsEditor {
  /** What the card of `provider` shows: the user's edit, else what the node holds. */
  draft: (provider: ProviderAccounts) => PoolDraft
  /** The providers Auto moves a conversation across, as the page shows them. */
  across: string[]
  edit: (provider: ProviderAccounts, change: Partial<PoolDraft>) => void
  editAcross: (providers: string[]) => void
  /** How many choices differ from what the node holds. */
  changes: number
  /** A save would be refused for what the page shows, such as thresholds out of order. */
  invalid: boolean
  saving: boolean
  failure: AccountsFailure | null
  notice: string | null
  save: () => Promise<void>
  /** Drops every edit. */
  discard: () => void
  /** Drops every edit and reads the accounts again, as after a change elsewhere. */
  reload: () => void
}

/**
 * Edits of how Auto chooses among `accounts`' providers, saved together as the node's settings are. A save sends one
 * change per provider the page changed, then the providers to move across, each against the revision the last one
 * left, starting from the one the page read when the first edit was made. `reload` reads the list again.
 */
export function useAccountsEditor(node: NodeId, accounts: Accounts | null, reload: () => Promise<void>): AccountsEditor {
  const writer = useApp((state) => state.accountsWriter)
  const [drafts, setDrafts] = useState<Record<string, PoolDraft>>({})
  const [acrossDraft, setAcrossDraft] = useState<string[] | null>(null)
  const [revision, setRevision] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [failure, setFailure] = useState<AccountsFailure | null>(null)
  const [notice, setNotice] = useState<string | null>(null)

  const providers = accounts?.providers ?? []
  const draft = useCallback((provider: ProviderAccounts) => drafts[provider.provider] ?? poolDraft(provider), [drafts])
  const across = acrossDraft ?? accounts?.across ?? []

  const started = () => {
    setRevision((held) => held ?? accounts?.revision ?? null)
    setNotice(null)
  }

  const edit = (provider: ProviderAccounts, change: Partial<PoolDraft>) => {
    started()
    setDrafts((held) => ({ ...held, [provider.provider]: { ...(held[provider.provider] ?? poolDraft(provider)), ...change } }))
  }

  const editAcross = (order: string[]) => {
    started()
    setAcrossDraft(order)
  }

  const patches = providers
    .filter((provider) => drafts[provider.provider] !== undefined)
    .map((provider) => ({ provider, patch: poolPatch(provider, drafts[provider.provider]!) }))
    .filter(({ patch }) => patchSize(patch) > 0)
  const acrossEdited = accounts !== null && acrossDraft !== null && acrossChanged(accounts, acrossDraft)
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
    let current = revision ?? accounts?.revision
    if (current === undefined || changes === 0 || invalid) return
    setSaving(true)
    setFailure(null)
    let restart = false
    let saved = false
    try {
      for (const { provider, patch } of patches) {
        const changed = await writer.change(node, provider.provider, current, patch)
        current = changed.revision
        saved = true
        restart ||= changed.applies === "restart"
        setRevision(current)
        setDrafts(({ [provider.provider]: _, ...rest }) => rest)
      }
      if (acrossEdited) current = (await writer.changeAcross(node, current, acrossDraft)).revision
      await reload()
      setDrafts({})
      setAcrossDraft(null)
      setRevision(null)
      setNotice(restart ? ACCOUNTS_SAVED_RESTART : ACCOUNTS_SAVED)
    } catch (error) {
      setFailure(accountsFailure(error))
      if (saved) void reload()
    } finally {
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
    save,
    discard,
    reload: () => {
      discard()
      void reload()
    },
  }
}
