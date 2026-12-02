import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { providerAccountsPath, switchingPath, type Account, type Accounts } from "@/accounts/api"
import { PROVIDER } from "@/accounts/fixture"
import { ACCOUNTS_SAVED, ACCOUNTS_SAVED_RESTART, HUB_ORDER, lockedText, nextUpText, STALE_ACCOUNTS, STRATEGY_LABELS } from "@/accounts/pool"
import { SELF_NODE } from "@/lib/node"
import { AccountPools } from "#web/accounts/pools"
import { dropped, pickedUp, REORDER_HELP } from "#web/accounts/reorder-list"
import { cleanup, click, mount } from "#web/integrations/testing"

const REVISION = "r1"
const NEXT_REVISION = "r2"
const WORK = "work"
const HOME = "home"
const LENT = "lent"
const STALE_STATUS = 412
const LOCKED_BY = `anthropic:${WORK}`

afterEach(cleanup)

const account = (name: string, overrides: Partial<Account> = {}): Account => ({ ...PROVIDER.accounts[0]!, name, orderable: true, takes_fallback: false, ...overrides })

function listed(overrides: Partial<Accounts["providers"][number]> = {}): Accounts {
  return {
    revision: REVISION,
    across: [],
    providers: [{
      ...PROVIDER,
      strategy: "drain",
      next: WORK,
      accounts: [account(WORK), account(HOME), account(LENT, { hub_account: WORK, orderable: false })],
      ...overrides,
    }],
  }
}

interface Sent { method: string; path: string; match: string | null; body: unknown }

/** The pools of `accounts`, answering each change with `status`, and what the page sent and read again. */
async function pools(accounts: Accounts, status = 200, applies = "now") {
  const sent: Sent[] = []
  let reloads = 0
  const { container } = await mount(<AccountPools node={SELF_NODE} accounts={accounts} reload={async () => { reloads += 1 }} />, async (path, init) => {
    const headers = new Headers(init?.headers)
    sent.push({ method: init?.method ?? "GET", path, match: headers.get("If-Match"), body: JSON.parse(String(init?.body)) })
    if (status !== 200) return Response.json({ error: "changed", kind: "stale_revision" }, { status })
    return Response.json({ revision: NEXT_REVISION, applies })
  })
  return { container, sent, reloads: () => reloads }
}

const byTestId = (container: HTMLElement, id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const key = (element: HTMLElement, pressed: string) => act(async () => { element.dispatchEvent(new KeyboardEvent("keydown", { key: pressed, bubbles: true })) })
const save = (container: HTMLElement) => click(byTestId(container, "accounts-save")!)

test("a card says which account comes next, how Auto chooses, and marks both thresholds on each bar", async () => {
  const { container } = await pools(listed())

  expect(byTestId(container, "next-up")?.textContent).toBe(nextUpText(WORK))
  const strategies = [...container.querySelectorAll<HTMLInputElement>('[data-testid="strategy"] input')]
  expect(strategies.map((radio) => [radio.parentElement?.textContent, radio.checked])).toEqual([
    [STRATEGY_LABELS.drain, true],
    [STRATEGY_LABELS.ordered, false],
    [STRATEGY_LABELS.paced, false],
  ])
  expect(container.querySelectorAll('[data-testid="quota-tick"]')).toHaveLength(6)
  expect(byTestId(container, "fixed-account")?.textContent).toContain(HUB_ORDER.drain)
  expect(byTestId(container, "accounts-save-bar")).toBeNull()
})

test("a new strategy is saved against the revision the page read, and the list is read again", async () => {
  const { container, sent, reloads } = await pools(listed())

  await click(container.querySelector<HTMLInputElement>('input[value="ordered"]')!)
  await save(container)

  expect(sent).toEqual([{ method: "PATCH", path: providerAccountsPath(SELF_NODE, "anthropic"), match: `"${REVISION}"`, body: { strategy: "ordered" } }])
  expect(reloads()).toBe(1)
  expect(byTestId(container, "accounts-saved")?.textContent).toBe(ACCOUNTS_SAVED)
})

test("the keyboard moves an account and says where it went, and the order saved holds only the node's own", async () => {
  const { container, sent } = await pools(listed())
  const handle = () => container.querySelector<HTMLButtonElement>('[data-testid="reorder-handle"]')!
  const announced = () => byTestId(container, "reorder-announcement")?.textContent

  await key(handle(), " ")
  expect(announced()).toBe(`${pickedUp(WORK, 0, 2)} ${REORDER_HELP}`)
  await key(handle(), "ArrowDown")
  await key(document.activeElement as HTMLElement, " ")
  expect(announced()).toBe(dropped(WORK, 1, 2))
  await save(container)

  expect(sent.map(({ body }) => body)).toEqual([{ order: [HOME, WORK] }])
})

test("Escape puts a picked-up account back where it was", async () => {
  const { container } = await pools(listed())
  const handle = container.querySelector<HTMLButtonElement>('[data-testid="reorder-handle"]')!

  await key(handle, " ")
  await key(handle, "ArrowDown")
  await key(document.activeElement as HTMLElement, "Escape")

  expect(byTestId(container, "accounts-save-bar")).toBeNull()
})

test("pinning an account and choosing Auto again leaves nothing to save", async () => {
  const { container } = await pools(listed())

  await click(byTestId(container, "selection-pinned")!)
  expect(byTestId(container, "accounts-save-bar")?.textContent).toContain("1 unsaved change")
  await click(byTestId(container, "selection-auto")!)

  expect(byTestId(container, "accounts-save-bar")).toBeNull()
})

test("thresholds out of order cannot be saved", async () => {
  const { container } = await pools(listed())
  const prefer = container.querySelector<HTMLInputElement>('input[type="number"]')!

  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(prefer, "3")
    prefer.dispatchEvent(new Event("input", { bubbles: true }))
  })

  expect(byTestId(container, "thresholds-problem")).not.toBeNull()
  expect((byTestId(container, "accounts-save") as HTMLButtonElement).disabled).toBe(true)
})

test("a pin the serving process overrides says it applies to new runs", async () => {
  const { container } = await pools(listed({ overridden: true, locked_by: LOCKED_BY }), 200, "restart")

  expect(byTestId(container, "locked-by")?.textContent).toBe(lockedText(LOCKED_BY))
  await click(byTestId(container, "selection-pinned")!)
  await save(container)

  expect(byTestId(container, "accounts-saved")?.textContent).toBe(ACCOUNTS_SAVED_RESTART)
})

test("a change made elsewhere first keeps the edit and offers to read the accounts again", async () => {
  const { container, reloads } = await pools(listed(), STALE_STATUS)

  await click(container.querySelector<HTMLInputElement>('input[value="paced"]')!)
  await save(container)

  expect(byTestId(container, "accounts-conflict")?.textContent).toContain(STALE_ACCOUNTS)
  expect(byTestId(container, "accounts-save-bar")?.textContent).toContain("1 unsaved change")
  expect(reloads()).toBe(0)
})

test("the providers to move across are saved after the providers' own changes, each against the revision the last left", async () => {
  const accounts = listed()
  const openai = { ...accounts.providers[0]!, provider: "openai", name: "OpenAI" }
  const { container, sent } = await pools({ ...accounts, providers: [...accounts.providers, openai] })
  const across = byTestId(container, "across-providers")!

  await click(container.querySelector<HTMLInputElement>('input[value="ordered"]')!)
  for (const box of across.querySelectorAll<HTMLButtonElement>('button[role="checkbox"]')) await click(box)
  await save(container)

  expect(sent.map(({ method, path, match }) => [method, path, match])).toEqual([
    ["PATCH", providerAccountsPath(SELF_NODE, "anthropic"), `"${REVISION}"`],
    ["PUT", switchingPath(SELF_NODE), `"${NEXT_REVISION}"`],
  ])
  expect(sent[1]!.body).toEqual({ providers: ["anthropic", "openai"] })
})
