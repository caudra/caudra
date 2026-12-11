import { expect, test } from "bun:test"

import type { ProviderAccount, ProviderAccountPool } from "@/provider-accounts/api"
import { PROVIDER } from "@/provider-accounts/fixture"
import {
  ACROSS_TOO_FEW,
  providerAccountsFailure,
  acrossProblem,
  AUTO,
  EXHAUSTED,
  firstPin,
  moved,
  NEXT_UP,
  nextUpText,
  NONE_USABLE,
  patchSize,
  poolDraft,
  poolPatch,
  STALE_PROVIDER_ACCOUNTS,
  thresholdProblem,
  THRESHOLDS_INVALID,
} from "@/provider-accounts/pool"
import { Refused } from "@/lib/api"

const WORK = "work"
const HOME = "home"
const SPARE = "spare"
const LENT = "lent"
const HUB_PIN = "hub:hub-id/work"
const INVALID = "switch_below must be below prefer_below"

const providerAccount = (name: string, overrides: Partial<ProviderAccount> = {}): ProviderAccount => ({ ...PROVIDER.accounts[0]!, name, orderable: true, takes_fallback: false, ...overrides })

const pool: ProviderAccountPool = {
  ...PROVIDER,
  strategy: "drain",
  next: { provider_account: HOME, exhausted: false },
  accounts: [
    providerAccount(WORK),
    providerAccount(HOME),
    providerAccount(SPARE, { kind: "api_key", takes_fallback: true }),
    providerAccount(LENT, { hub_provider_account: WORK, orderable: false, pin: HUB_PIN }),
  ],
}

test("a draft holds only the accounts whose place can change, and each saved key's fallback", () => {
  expect(poolDraft(pool)).toEqual({
    selection: AUTO,
    strategy: "drain",
    switchBelow: 5,
    preferBelow: 20,
    order: [WORK, HOME, SPARE],
    fallback: { [SPARE]: false },
  })
})

test("a patch sends only what the draft changed, the order whole", () => {
  const draft = poolDraft(pool)

  const patch = poolPatch(pool, { ...draft, strategy: "ordered", order: moved(draft.order, 1, 0), fallback: { [SPARE]: true } })

  expect(patch).toEqual({ strategy: "ordered", order: [HOME, WORK, SPARE], fallback: { [SPARE]: true } })
  expect(patchSize(patch)).toBe(3)
})

test("an order dragged back where it was sends nothing", () => {
  const draft = poolDraft(pool)
  const there = moved(draft.order, 0, 2)

  expect(poolPatch(pool, { ...draft, order: moved(there, 2, 0) })).toEqual({})
})

test.each([
  ["the account Auto picks next", pool, HOME],
  ["the first signed in when Auto has none", { ...pool, next: null, accounts: [providerAccount(WORK, { state: "signed_out" }), providerAccount(HOME)] }, HOME],
  ["a hub account by its hub and name", { ...pool, next: { provider_account: LENT, exhausted: false } }, HUB_PIN],
  ["one its hub lends now", { ...pool, next: null, accounts: [providerAccount(LENT, { state: "hub_unreachable", hub_provider_account: WORK }), providerAccount(HOME)] }, HOME],
])("a switch to Pinned starts on %s", (_, provider, expected) => {
  expect(firstPin(provider)).toBe(expected)
})

test("the draft starts from the saved selection, not the one the serving process holds", () => {
  expect(poolDraft({ ...pool, selection: HUB_PIN, accounts: pool.accounts.map((listed) => ({ ...listed, pinned: listed.name === WORK })) }).selection).toBe(HUB_PIN)
})

test.each([
  ["a usable account", { provider_account: HOME, exhausted: false }, `${NEXT_UP}: ${HOME}`],
  ["a spent account", { provider_account: HOME, exhausted: true }, `${NEXT_UP}: ${HOME}, ${EXHAUSTED}`],
  ["none", null, `${NEXT_UP}: ${NONE_USABLE}`],
])("next up names %s", (_, next, expected) => {
  expect(nextUpText(next)).toBe(expected)
})

test.each([
  [5, 20, null],
  [0, 1, null],
  [20, 20, THRESHOLDS_INVALID],
  [30, 20, THRESHOLDS_INVALID],
  [5, 101, THRESHOLDS_INVALID],
  [Number.NaN, 20, THRESHOLDS_INVALID],
  [2.5, 20, THRESHOLDS_INVALID],
])("switch %p below prefer %p is refused with %p", (switchBelow, preferBelow, expected) => {
  expect(thresholdProblem({ switchBelow, preferBelow })).toBe(expected)
})

test.each([
  [[], null],
  [["anthropic"], ACROSS_TOO_FEW],
  [["anthropic", "openai"], null],
])("moving across %p is refused with %p", (providers, expected) => {
  expect(acrossProblem(providers)).toBe(expected)
})

test.each([
  ["a stale revision", 412, { kind: "stale", message: STALE_PROVIDER_ACCOUNTS }],
  ["a change the node cannot take", 422, { kind: "invalid", message: INVALID }],
  ["a failed write", 500, { kind: "failed", message: INVALID }],
] as const)("%s reads as its own failure", (_, status, expected) => {
  expect(providerAccountsFailure(new Refused(INVALID, status))).toEqual(expected)
})
