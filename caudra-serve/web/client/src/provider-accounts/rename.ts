import { Refused } from "@/lib/api"
import { AUTO } from "@/provider-accounts/pool"

const MAX_NAME_LENGTH = 64
const NAME = /^[a-z0-9][a-z0-9_-]*$/
const STALE_STATUS = 412
const KIND = {
  exists: "provider_account_exists",
  gone: "unknown_provider_account",
  busy: "provider_accounts_busy",
  lendingKept: "lending_kept",
  partlyRenamed: "partly_renamed",
} as const

export const RENAME_PROVIDER_ACCOUNT = "Rename account"
export const RENAME = "Rename"
export const CANCEL = "Cancel"
export const NEW_NAME = "New name"
export const RENAME_DETAIL = "Its usage history, pin and lending to nodes move to the new name."
export const NAME_RULES = "Use up to 64 lowercase letters, digits, - and _, starting with a letter or digit."
export const AUTO_RESERVED = "auto is reserved for automatic switching."
export const SAVE_BEFORE_RENAMING = "Save or discard the changes on this page first."
export const WAIT_BEFORE_RENAMING = "Another change to these accounts is still saving. Rename once it finishes."
export const STALE_RENAME = "This node's accounts changed since this page read them. The page read them again, so check the name and rename again."
export const GONE_RENAME = "This node no longer has this account. The page read its accounts again."
export const BUSY_RENAME = "Another Caudra process on this node is changing its accounts. Try again in a moment."
export const PARTLY_RENAMED = "The rename did not finish. Rename again to finish it."
export const HUB_PROVIDERS = "Hub providers"
export const renameLabel = (name: string) => `Rename ${name}`
export const renamedText = (from: string, to: string) => `Renamed ${from} to ${to}.`
export const existsText = (provider: string, name: string) => `${provider} already has an account named ${name}.`
export const lendingKeptText = (from: string, to: string) =>
  `Renamed ${from} to ${to}, but the nodes this hub lends it to still know it as ${from}. Assign it to them again.`

/** Why a node would refuse `name` as an account name, as `ProviderAccountName` does, null when it takes it. */
export function nameProblem(name: string): string | null {
  if (name === AUTO) return AUTO_RESERVED
  return NAME.test(name) && name.length <= MAX_NAME_LENGTH ? null : NAME_RULES
}

/** How a rename ended short of done. `reread`: the page should read the accounts again. `renamed`: the node renamed
 * the account and only its lending to nodes kept the old name. */
export type RenameFailure = { kind: "reread" | "refused" | "renamed"; message: string }

export function renameFailure(error: unknown, provider: string, from: string, to: string): RenameFailure {
  if (!(error instanceof Refused)) return { kind: "refused", message: error instanceof Error ? error.message : String(error) }
  if (error.status === STALE_STATUS) return { kind: "reread", message: STALE_RENAME }
  switch ((error.details as { kind?: unknown } | undefined)?.kind) {
    case KIND.exists: return { kind: "refused", message: existsText(provider, to) }
    case KIND.gone: return { kind: "reread", message: GONE_RENAME }
    case KIND.busy: return { kind: "refused", message: BUSY_RENAME }
    case KIND.lendingKept: return { kind: "renamed", message: lendingKeptText(from, to) }
    case KIND.partlyRenamed: return { kind: "reread", message: PARTLY_RENAMED }
    default: return { kind: "refused", message: error.message }
  }
}
