import { afterEach, expect, test } from "bun:test"
import { ACCOUNTS_PATH, ACCOUNTS_REFRESH_PATH } from "@/accounts/api"
import { PROVIDER } from "@/accounts/fixture"
import AccountsPanel from "#web/accounts/panel"
import { cleanup, click, mount } from "#web/integrations/testing"

afterEach(cleanup)

test("Accounts shows each reading and lists again after requesting fresh readings", async () => {
  const calls: string[] = []
  await mount(<AccountsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path, init) => {
    calls.push(`${init?.method ?? "GET"} ${path}`)
    if (path === ACCOUNTS_REFRESH_PATH) return new Response(null, { status: 202 })
    return Response.json({ providers: calls.length === 1 ? [PROVIDER] : [] })
  })
  const dialog = document.querySelector('[role="dialog"]')!
  for (const text of ["Anthropic", "Auto", "work", "Low", "max", "5h · 88% used", "Read 1 min ago"]) expect(dialog.textContent).toContain(text)
  expect(dialog.querySelector("progress")?.getAttribute("value")).toBe("88")
  await click(dialog.querySelector<HTMLButtonElement>('button[aria-label="Refresh"]')!)
  expect(calls).toEqual([`GET ${ACCOUNTS_PATH}`, `POST ${ACCOUNTS_REFRESH_PATH}`, `GET ${ACCOUNTS_PATH}`])
  expect(dialog.textContent).toContain("This server has no provider accounts.")
})
