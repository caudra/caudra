import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { providerAccountPoolPath, switchingPath, type ProviderAccount, type ProviderAccounts } from "@/provider-accounts/api"
import { PROVIDER } from "@/provider-accounts/fixture"
import { PROVIDER_ACCOUNTS_SAVED, PROVIDER_ACCOUNTS_SAVED_RESTART, AUTO, HUB_ORDER, LEND_ONLY_ORDER, lockedText, nextUpText, partlySavedText, STALE_PROVIDER_ACCOUNTS, STRATEGY_LABELS } from "@/provider-accounts/pool"
import { LEND_ONLY } from "@/provider-accounts/usage"
import { NOT_SAVED_HERE, useOnHubLabel } from "@/provider-accounts/pool"
import { testNodeId } from "@/test/ids"
import { SELF_NODE } from "@/lib/node"
import { ProviderAccountPools } from "#web/provider-accounts/pools"
import { dropped, pickedUp, REORDER_HELP } from "#web/provider-accounts/reorder-list"
import { cleanup, click, mount } from "#web/integrations/testing"

const REVISION = "r1"
const NEXT_REVISION = "r2"
const WORK = "work"
const HOME = "home"
const LENT = "lent"
const STALE_STATUS = 412
const LOCKED_BY = `anthropic:${WORK}`
const UNREAD = "the node did not answer"

afterEach(cleanup)

const providerAccount = (name: string, overrides: Partial<ProviderAccount> = {}): ProviderAccount => ({ ...PROVIDER.accounts[0]!, name, orderable: true, takes_fallback: false, ...overrides })

function listed(overrides: Partial<ProviderAccounts["providers"][number]> = {}): ProviderAccounts {
  return {
    revision: REVISION,
    across: [],
    providers: [{
      ...PROVIDER,
      strategy: "drain",
      next: { provider_account: WORK, exhausted: false },
      accounts: [providerAccount(WORK), providerAccount(HOME), providerAccount(LENT, { hub_provider_account: WORK, orderable: false })],
      ...overrides,
    }],
  }
}

interface Sent { method: string; path: string; match: string | null; body: unknown }

interface Answers {
  /** The status each change gets, by its method. */
  status?: number | ((method: string) => number)
  applies?: string
  /** Each change waits for it before the node answers. */
  gate?: Promise<void>
  /** A read of the accounts again fails. */
  unread?: boolean
}

/** The pools of `providerAccounts`, answering each change as `answers` say, and what the page sent and read again. */
async function pools(providerAccounts: ProviderAccounts, { status = 200, applies = "now", gate, unread = false }: Answers = {}, node = SELF_NODE) {
  const sent: Sent[] = []
  let reloads = 0
  const reload = async () => {
    reloads += 1
    if (unread) throw new Error(UNREAD)
  }
  const { container } = await mount(<ProviderAccountPools node={node} providerAccounts={providerAccounts} reload={reload} />, async (path, init) => {
    const headers = new Headers(init?.headers)
    const method = init?.method ?? "GET"
    sent.push({ method, path, match: headers.get("If-Match"), body: JSON.parse(String(init?.body)) })
    await gate
    const answered = typeof status === "number" ? status : status(method)
    if (answered !== 200) return Response.json({ error: "changed", kind: "stale_revision" }, { status: answered })
    return Response.json({ revision: NEXT_REVISION, applies })
  })
  return { container, sent, reloads: () => reloads }
}

/** `listed()` with a second provider, so the providers to move across show. */
function twoProviders(): ProviderAccounts {
  const providerAccounts = listed()
  return { ...providerAccounts, providers: [...providerAccounts.providers, { ...providerAccounts.providers[0]!, provider: "openai", name: "OpenAI" }] }
}

const byTestId = (container: HTMLElement, id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const key = (element: HTMLElement, pressed: string) => act(async () => { element.dispatchEvent(new KeyboardEvent("keydown", { key: pressed, bubbles: true })) })
const save = (container: HTMLElement) => click(byTestId(container, "provider-accounts-save")!)

test.each([true, false])("changing local use saves the opposite of lend-only %p at the listed revision", async (lendOnly) => {
  const { sent, container, reloads } = await pools(listed({ accounts: [providerAccount(WORK, { lend_only: lendOnly, takes_lend_only: !lendOnly })] }))
  const box = byTestId(container, "pool-use-here")!
  expect(box.getAttribute("aria-checked")).toBe(String(!lendOnly))
  await click(box)
  expect(sent).toEqual([{ method: "PATCH", path: providerAccountPoolPath(SELF_NODE, "anthropic"), match: `"${REVISION}"`, body: { lend_only: { [WORK]: !lendOnly } } }])
  expect(reloads()).toBe(1)
})

test("unsaved accounts have a fixed checkbox, borrowed and remote accounts have none", async () => {
  const { container } = await pools(listed())
  const boxes = [...container.querySelectorAll<HTMLButtonElement>('[data-testid="pool-use-here"]')]
  expect(boxes).toHaveLength(2)
  expect(boxes[0]!.disabled).toBe(true)
  expect(boxes[0]!.parentElement!.textContent).toContain(NOT_SAVED_HERE)
  const remote = await pools(listed(), {}, testNodeId("gpu"))
  expect(byTestId(remote.container, "pool-use-here")).toBeNull()
})

test("rapid clicks on a named hub-use checkbox send a single PATCH", async () => {
  let release = () => {}
  const { container, sent } = await pools(listed({ accounts: [providerAccount(WORK, { takes_lend_only: true })] }), { gate: new Promise<void>((resolve) => { release = resolve }) })
  const box = byTestId(container, "pool-use-here") as HTMLButtonElement
  expect(box.getAttribute("aria-label")).toBe(useOnHubLabel(WORK))
  await act(async () => { box.click(); box.click() })
  expect(box.disabled).toBe(true)
  expect(sent.map((request) => request.method)).toEqual(["PATCH"])
  await act(async () => release())
  expect(box.disabled).toBe(false)
})

test("a stale local use change reloads accounts and says they changed", async () => {
  const { container, reloads } = await pools(listed({ accounts: [providerAccount(WORK, { takes_lend_only: true })] }), { status: STALE_STATUS })
  await click(byTestId(container, "pool-use-here")!)
  expect(reloads()).toBe(1)
  expect(byTestId(container, "provider-accounts-conflict")?.textContent).toContain(STALE_PROVIDER_ACCOUNTS)
})

test("a card says which account comes next, how Auto chooses, and marks both thresholds on each bar", async () => {
  const { container } = await pools(listed())

  expect(byTestId(container, "next-up")?.textContent).toBe(nextUpText({ provider_account: WORK, exhausted: false }))
  const strategies = [...container.querySelectorAll<HTMLInputElement>('[data-testid="strategy"] input')]
  expect(strategies.map((radio) => [radio.parentElement?.textContent, radio.checked])).toEqual([
    [STRATEGY_LABELS.drain, true],
    [STRATEGY_LABELS.ordered, false],
    [STRATEGY_LABELS.paced, false],
  ])
  expect(container.querySelectorAll('[data-testid="quota-tick"]')).toHaveLength(6)
  expect(byTestId(container, "fixed-provider-account")?.textContent).toContain(HUB_ORDER.drain)
  expect(byTestId(container, "provider-accounts-save-bar")).toBeNull()
})

test("a lend-only account keeps its place in the order, greyed with the reason Auto skips it", async () => {
  const { container } = await pools(listed({ accounts: [providerAccount(WORK), providerAccount(HOME, { lend_only: true })] }))
  const rows = [...container.querySelectorAll<HTMLElement>('[data-testid="pool-provider-account"]')]

  expect(rows.map((row) => row.querySelector('[data-testid="pool-lend-only"]')?.textContent ?? null)).toEqual([null, LEND_ONLY])
  expect(rows[1]?.textContent).toContain(LEND_ONLY_ORDER)
  expect(rows[0]?.textContent).not.toContain(LEND_ONLY_ORDER)
})

test("a new strategy is saved against the revision the page read, and the list is read again", async () => {
  const { container, sent, reloads } = await pools(listed())

  await click(container.querySelector<HTMLInputElement>('input[value="ordered"]')!)
  await save(container)

  expect(sent).toEqual([{ method: "PATCH", path: providerAccountPoolPath(SELF_NODE, "anthropic"), match: `"${REVISION}"`, body: { strategy: "ordered" } }])
  expect(reloads()).toBe(1)
  expect(byTestId(container, "provider-accounts-saved")?.textContent).toBe(PROVIDER_ACCOUNTS_SAVED)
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

  expect(byTestId(container, "provider-accounts-save-bar")).toBeNull()
})

test("pinning an account and choosing Auto again leaves nothing to save", async () => {
  const { container } = await pools(listed())

  await click(byTestId(container, "selection-pinned")!)
  expect(byTestId(container, "provider-accounts-save-bar")?.textContent).toContain("1 unsaved change")
  await click(byTestId(container, "selection-auto")!)

  expect(byTestId(container, "provider-accounts-save-bar")).toBeNull()
})

test("thresholds out of order cannot be saved", async () => {
  const { container } = await pools(listed())
  const prefer = container.querySelector<HTMLInputElement>('input[type="number"]')!

  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(prefer, "3")
    prefer.dispatchEvent(new Event("input", { bubbles: true }))
  })

  expect(byTestId(container, "thresholds-problem")).not.toBeNull()
  expect((byTestId(container, "provider-accounts-save") as HTMLButtonElement).disabled).toBe(true)
})

test("a pin the serving process overrides says it holds there alone, beside the saved selection", async () => {
  const overridden = listed({ overridden: true, auto: false, locked_by: LOCKED_BY, selection: AUTO, effective_selection: WORK })
  overridden.providers[0]!.accounts[0]!.pinned = true
  const { container } = await pools(overridden, { applies: "restart" })

  expect(byTestId(container, "locked-by")?.textContent).toBe(lockedText(LOCKED_BY, WORK, "Auto"))
  await click(byTestId(container, "selection-pinned")!)
  await save(container)

  expect(byTestId(container, "provider-accounts-saved")?.textContent).toBe(PROVIDER_ACCOUNTS_SAVED_RESTART)
})

test("a change made elsewhere first keeps the edit and offers to read the accounts again", async () => {
  const { container, reloads } = await pools(listed(), { status: STALE_STATUS })

  await click(container.querySelector<HTMLInputElement>('input[value="paced"]')!)
  await save(container)

  expect(byTestId(container, "provider-accounts-conflict")?.textContent).toContain(STALE_PROVIDER_ACCOUNTS)
  expect(byTestId(container, "provider-accounts-save-bar")?.textContent).toContain("1 unsaved change")
  expect(reloads()).toBe(0)
})

test("the providers to move across are saved after the providers' own changes, each against the revision the last left", async () => {
  const { container, sent } = await pools(twoProviders())
  const across = byTestId(container, "across-providers")!

  await click(container.querySelector<HTMLInputElement>('input[value="ordered"]')!)
  for (const box of across.querySelectorAll<HTMLButtonElement>('button[role="checkbox"]')) await click(box)
  await save(container)

  expect(sent.map(({ method, path, match }) => [method, path, match])).toEqual([
    ["PATCH", providerAccountPoolPath(SELF_NODE, "anthropic"), `"${REVISION}"`],
    ["PUT", switchingPath(SELF_NODE), `"${NEXT_REVISION}"`],
  ])
  expect(sent[1]!.body).toEqual({ providers: ["anthropic", "openai"] })
})

test("a save in flight holds every control still", async () => {
  let open = () => {}
  const { container } = await pools(listed(), { gate: new Promise<void>((resolve) => { open = resolve }) })

  await click(container.querySelector<HTMLInputElement>('input[value="paced"]')!)
  await save(container)

  expect(container.querySelector("fieldset")!.disabled).toBe(true)
  await act(async () => open())
  expect(container.querySelector("fieldset")!.disabled).toBe(false)
})

test("a change the node took stays on the page when the next one is refused and the list does not read again", async () => {
  const { container, reloads } = await pools(twoProviders(), { status: (method) => (method === "PUT" ? STALE_STATUS : 200), unread: true })
  const across = byTestId(container, "across-providers")!

  await click(container.querySelector<HTMLInputElement>('input[value="ordered"]')!)
  for (const box of across.querySelectorAll<HTMLButtonElement>('button[role="checkbox"]')) await click(box)
  await save(container)

  expect(reloads()).toBe(1)
  expect(byTestId(container, "provider-accounts-partly-saved")?.textContent).toBe(partlySavedText(["Anthropic"]))
  expect(byTestId(container, "provider-accounts-save-bar")?.textContent).toContain("1 unsaved change")
  expect(container.querySelector<HTMLInputElement>('input[value="ordered"]')!.checked).toBe(true)
  expect([...across.querySelectorAll('button[role="checkbox"]')].map((box) => box.getAttribute("aria-checked"))).toEqual(["true", "true"])
})
