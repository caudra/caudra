import type { Account, Accounts, PoolPatch, ProviderAccounts, Strategy } from "@/accounts/api"
import { Refused } from "@/lib/api"

export const AUTO = "auto"
const STALE_STATUS = 412
const INVALID_STATUS = 422
const MAX_PERCENT = 100
/** Fewer providers than this cannot take a moved conversation, so the node refuses such a list unless it is empty. */
export const MIN_ACROSS = 2

export const STRATEGY_LABELS: Record<Strategy, string> = {
  drain: "Use the quota that resets soonest first",
  ordered: "Keep to my order",
  paced: "Spread use evenly",
}
export const NEXT_UP = "Next new session"
export const NONE_USABLE = "no account usable"
export const EXHAUSTED = "out of quota until it resets"
export const NEXT_UP_DETAIL = "The account Auto gives a new session now. It ignores limits that apply to one model only."
export const HUB_ORDER: Record<Strategy, string> = {
  drain: "Tried after this node's own accounts when two are otherwise equal.",
  ordered: "Tried after this node's own accounts.",
  paced: "Tried after this node's own accounts when two are otherwise equal.",
}
export const LEND_ONLY_ORDER = "This machine's sessions never use it, so Auto skips it and no pin can choose it. It goes only to the nodes it is lent to."
export const UNLISTED_ORDER = "Comes after the accounts above in the order. An entry in providers.toml lets it move."
export const FALLBACK_LABEL = "Take over when every subscription is spent"
export const FALLBACK_DETAIL = "Auto moves a conversation onto this key only once no subscription has quota left."
export const PREFER_LABEL = "Move at a cold point below"
export const SWITCH_LABEL = "Move at once below"
export const THRESHOLDS_DETAIL =
  "Below the first, a conversation moves when its prompt cache is cold. Below the second, it moves at its next request."
export const THRESHOLDS_INVALID = "Use whole percents with the second below the first, at most 100."
export const ACROSS_DETAIL =
  "When every subscription of a provider is spent, Auto moves the conversation to the first provider below with room. The model changes with it."
export const ACROSS_TOO_FEW = "Choose two or more providers, or none to keep each conversation on its provider."
export const ACROSS_OFF = "Off. Each conversation stays on its provider."
export const ACCOUNTS_SAVED = "Saved. New conversations follow it."
export const ACCOUNTS_SAVED_NEW_SESSION = "Saved. New sessions follow it. Running sessions keep the providers they started with."
export const ACCOUNTS_SAVED_RESTART = "Saved. The serving process keeps its --account choice until it restarts. Other processes follow it now."
export const STALE_ACCOUNTS =
  "This node's accounts changed since this page read them, so nothing more was saved. Reload them and make the change again."
export const READ_ONLY_ACCOUNTS = "This node's Caudra cannot change its accounts from here. Update Caudra on the node to change them."

/** What `--account` or `CAUDRA_ACCOUNT` holds the serving process to: that process alone, while the saved selection
 * holds for every other one. */
export const lockedText = (lockedBy: string, uses: string, saved: string) =>
  `The serving process runs with --account ${lockedBy}, so it uses ${uses}. This applies to that process only. Every other Caudra process on this node uses the saved selection, ${saved}.`
export const nextUpText = (next: ProviderAccounts["next"], name: (account: string) => string = (account) => account) =>
  next == null ? `${NEXT_UP}: ${NONE_USABLE}` : `${NEXT_UP}: ${name(next.account)}${next.exhausted ? `, ${EXHAUSTED}` : ""}`
export const partlySavedText = (saved: readonly string[]) => `Saved the changes to ${saved.join(", ")}. The rest are still unsaved.`
export const positionText = (label: string, index: number, count: number) => `${label}, position ${index + 1} of ${count}`

/** How the page holds one provider's choices until a save. */
export interface PoolDraft {
  /** `auto`, or the pinned account. */
  selection: string
  strategy: Strategy
  switchBelow: number
  preferBelow: number
  /** The accounts whose place can change, first to last. */
  order: string[]
  /** Each saved key's `fallback`. */
  fallback: Record<string, boolean>
}

/** `saved`: the providers whose changes the node took before this one failed. */
export type AccountsFailure = { kind: "stale" | "invalid" | "failed"; message: string; saved?: string[] }

export const orderable = (provider: ProviderAccounts) => provider.accounts.filter((account) => account.orderable === true)
export const fixedInOrder = (provider: ProviderAccounts) => provider.accounts.filter((account) => account.orderable !== true)

/** What a change's `selection` names to pin `account`, which a node older than stable pins names by its name. */
export const pinOf = (account: Account) => account.pin ?? account.name

/** The accounts a pin may name: signed in, or lent by a hub that lends them now, as `/accounts` in the TUI allows. */
export const pinnable = (provider: ProviderAccounts) =>
  provider.accounts.filter((account) => account.pinnable ?? (account.state !== "signed_out" && account.state !== "hub_unreachable"))

/** The account `selection` pins, if any. */
export const pinnedBy = (provider: ProviderAccounts, selection: string) => provider.accounts.find((account) => pinOf(account) === selection)

const inUse = (provider: ProviderAccounts) => {
  const pinned = provider.accounts.find((account) => account.pinned)
  return pinned ? pinOf(pinned) : AUTO
}

/** The selection the serving process uses. */
export const effectiveSelection = (provider: ProviderAccounts) => provider.effective_selection ?? inUse(provider)

/** The selection saved on the node, which the page edits. A node that lists only the one in use saves that one. */
export const storedSelection = (provider: ProviderAccounts) => provider.selection ?? inUse(provider)

export function poolDraft(provider: ProviderAccounts): PoolDraft {
  return {
    selection: storedSelection(provider),
    strategy: provider.strategy ?? "drain",
    switchBelow: provider.switch_below,
    preferBelow: provider.prefer_below,
    order: orderable(provider).map((account) => account.name),
    fallback: Object.fromEntries(provider.accounts.filter((account) => account.takes_fallback).map((account) => [account.name, account.fallback])),
  }
}

/** The pin a switch to Pinned starts on: the account Auto would pick, else the first that can be pinned. */
export function firstPin(provider: ProviderAccounts): string | undefined {
  const candidates = pinnable(provider)
  const chosen = candidates.find((account) => account.name === provider.next?.account) ?? candidates[0]
  return chosen && pinOf(chosen)
}

const sameList = (left: readonly string[], right: readonly string[]) => left.length === right.length && left.every((item, index) => item === right[index])

/** What `draft` changes of `provider`, each field left out when it keeps what the node holds. */
export function poolPatch(provider: ProviderAccounts, draft: PoolDraft): PoolPatch {
  const saved = poolDraft(provider)
  const fallback = Object.fromEntries(Object.entries(draft.fallback).filter(([name, on]) => saved.fallback[name] !== on))
  return {
    ...(draft.selection !== saved.selection && { selection: draft.selection }),
    ...(draft.strategy !== saved.strategy && { strategy: draft.strategy }),
    ...(draft.switchBelow !== saved.switchBelow && { switch_below: draft.switchBelow }),
    ...(draft.preferBelow !== saved.preferBelow && { prefer_below: draft.preferBelow }),
    ...(!sameList(draft.order, saved.order) && { order: draft.order }),
    ...(Object.keys(fallback).length > 0 && { fallback }),
  }
}

/** How many choices `patch` changes, each key's fallback counted on its own. */
export const patchSize = (patch: PoolPatch) =>
  Object.keys(patch).filter((key) => key !== "fallback").length + Object.keys(patch.fallback ?? {}).length

const wholePercent = (value: number) => Number.isInteger(value) && value >= 0 && value <= MAX_PERCENT

/** Why the node would refuse `draft`'s thresholds, null when it takes them. */
export function thresholdProblem({ switchBelow, preferBelow }: Pick<PoolDraft, "switchBelow" | "preferBelow">): string | null {
  return wholePercent(switchBelow) && wholePercent(preferBelow) && switchBelow < preferBelow ? null : THRESHOLDS_INVALID
}

export const acrossProblem = (providers: readonly string[]) => (providers.length === 1 ? ACROSS_TOO_FEW : null)
export const acrossChanged = (accounts: Accounts, providers: readonly string[]) => !sameList(accounts.across ?? [], providers)

/** `items` with the one at `from` moved to `to`. */
export function moved<T>(items: readonly T[], from: number, to: number): T[] {
  const next = [...items]
  const [item] = next.splice(from, 1)
  next.splice(Math.max(0, Math.min(to, next.length)), 0, item!)
  return next
}

export function accountsFailure(error: unknown): AccountsFailure {
  if (!(error instanceof Refused)) return { kind: "failed", message: error instanceof Error ? error.message : String(error) }
  if (error.status === STALE_STATUS) return { kind: "stale", message: STALE_ACCOUNTS }
  if (error.status === INVALID_STATUS) return { kind: "invalid", message: error.message }
  return { kind: "failed", message: error.message }
}
