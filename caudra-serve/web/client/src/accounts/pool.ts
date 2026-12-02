import type { Accounts, PoolPatch, ProviderAccounts, Strategy } from "@/accounts/api"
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
export const NEXT_UP = "Next up"
export const NONE_USABLE = "None usable"
export const HUB_ORDER: Record<Strategy, string> = {
  drain: "Tried after this node's own accounts when two are otherwise equal.",
  ordered: "Tried after this node's own accounts.",
  paced: "Tried after this node's own accounts when two are otherwise equal.",
}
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
export const ACCOUNTS_SAVED_RESTART = "Saved. The serving process keeps its --account choice until it restarts. Other processes follow it now."
export const STALE_ACCOUNTS =
  "This node's accounts changed since this page read them, so nothing more was saved. Reload them and make the change again."
export const READ_ONLY_ACCOUNTS = "This node's Caudra cannot change its accounts from here. Update Caudra on the node to change them."

/** What `--account` or `CAUDRA_ACCOUNT` holds the serving process to, and what that means for a saved selection. */
export const lockedText = (lockedBy: string) => `This process runs with --account ${lockedBy}, so a new selection applies to new runs.`
export const nextUpText = (next: string | null | undefined) => `${NEXT_UP}: ${next ?? NONE_USABLE}`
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

export type AccountsFailure = { kind: "stale" | "invalid" | "failed"; message: string }

export const orderable = (provider: ProviderAccounts) => provider.accounts.filter((account) => account.orderable === true)
export const fixedInOrder = (provider: ProviderAccounts) => provider.accounts.filter((account) => account.orderable !== true)

/** The accounts a pin may name: every one that is signed in. */
export const pinnable = (provider: ProviderAccounts) => provider.accounts.filter((account) => account.state !== "signed_out")

export function poolDraft(provider: ProviderAccounts): PoolDraft {
  return {
    selection: provider.accounts.find((account) => account.pinned)?.name ?? AUTO,
    strategy: provider.strategy ?? "drain",
    switchBelow: provider.switch_below,
    preferBelow: provider.prefer_below,
    order: orderable(provider).map((account) => account.name),
    fallback: Object.fromEntries(provider.accounts.filter((account) => account.takes_fallback).map((account) => [account.name, account.fallback])),
  }
}

/** The account a switch to Pinned starts on: the one Auto would pick, else the first signed in. */
export function firstPin(provider: ProviderAccounts): string | undefined {
  const candidates = pinnable(provider)
  return candidates.find((account) => account.name === provider.next)?.name ?? candidates[0]?.name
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
