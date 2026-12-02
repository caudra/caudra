import { expect, test } from "bun:test"

import type { Account, ProviderAccounts } from "@/accounts/api"
import { PROVIDER } from "@/accounts/fixture"
import {
  ACROSS_TOO_FEW,
  accountsFailure,
  acrossProblem,
  AUTO,
  firstPin,
  moved,
  patchSize,
  poolDraft,
  poolPatch,
  STALE_ACCOUNTS,
  thresholdProblem,
  THRESHOLDS_INVALID,
} from "@/accounts/pool"
import { Refused } from "@/lib/api"

const WORK = "work"
const HOME = "home"
const SPARE = "spare"
const LENT = "lent"
const INVALID = "switch_below must be below prefer_below"

const account = (name: string, overrides: Partial<Account> = {}): Account => ({ ...PROVIDER.accounts[0]!, name, orderable: true, takes_fallback: false, ...overrides })

const pool: ProviderAccounts = {
  ...PROVIDER,
  strategy: "drain",
  next: HOME,
  accounts: [
    account(WORK),
    account(HOME),
    account(SPARE, { kind: "api_key", takes_fallback: true }),
    account(LENT, { hub_account: WORK, orderable: false }),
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
  ["the first signed in when Auto has none", { ...pool, next: null, accounts: [account(WORK, { state: "signed_out" }), account(HOME)] }, HOME],
])("a switch to Pinned starts on %s", (_, provider, expected) => {
  expect(firstPin(provider)).toBe(expected)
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
  ["a stale revision", 412, { kind: "stale", message: STALE_ACCOUNTS }],
  ["a change the node cannot take", 422, { kind: "invalid", message: INVALID }],
  ["a failed write", 500, { kind: "failed", message: INVALID }],
] as const)("%s reads as its own failure", (_, status, expected) => {
  expect(accountsFailure(new Refused(INVALID, status))).toEqual(expected)
})
