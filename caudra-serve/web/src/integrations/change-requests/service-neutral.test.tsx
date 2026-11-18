import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { tabId } from "@/center/model"
import { useTabFace } from "#web/center/tab-group"
import { button, cleanup, click, CONNECTION, DESCRIPTOR, DETAIL, HOST, mount } from "../testing"
import { requestText } from "./add-to-chat"
import { RepoPullRequests } from "./list"
import ChangeRequestTab from "./tab"

const HOST_PORT = `${HOST}:8443`
const REPO = "group/sub/project"
const MR_DESCRIPTOR = { ...DESCRIPTOR, id: "alternate-forge", name: "Alternate forge", capabilities: { ...DESCRIPTOR.capabilities,
  change_request_noun: "merge request", change_request_short_noun: "MR", change_request_sigil: "!", update_methods: ["rebase" as const], viewed_files: "server" as const,
} }
const ACCOUNT = { ...CONNECTION, host: HOST_PORT, integration: MR_DESCRIPTOR.id }
const CATALOG = { integrations: [MR_DESCRIPTOR], connections: [ACCOUNT] }
const REQUEST = { ...DETAIL, url: `https://${HOST_PORT}/${REPO}/-/merge_requests/${DETAIL.number}`, behind_by: 1,
  merge_methods: ["squash" as const], verdicts: ["approve" as const, "comment" as const], viewer: { ...DETAIL.viewer, can_update_branch: true },
}
const TAB = { kind: "change-request" as const, host: HOST_PORT.toUpperCase(), repo: REPO, number: REQUEST.number }
const SESSION = "neutral-session"
afterEach(cleanup)

test("the Changes panel matches host case and port and displays descriptor nouns and sigils", async () => {
  const queries: URLSearchParams[] = []
  const { store } = await mount(<RepoPullRequests host={TAB.host} repo={REPO} branch={REQUEST.head_ref} initiallyExpanded />, async path => {
    if (path === "/api/integrations") return Response.json(CATALOG)
    queries.push(new URL(path, "http://localhost").searchParams)
    return Response.json({ items: [REQUEST], next_cursor: null })
  })
  expect(document.body.textContent).toContain("All merge requests")
  expect(document.body.textContent).not.toContain("pull request")
  expect(queries.every(query => query.get("repo") === REPO)).toBe(true)
  await click(button(`!${REQUEST.number} ${REQUEST.title}`))
  expect(store.getState().center.tabs[tabId(TAB)]).toEqual(TAB)
})

test("tabs, attachments, methods, verdicts and server-viewed help follow descriptor data", async () => {
  function Face() { return <output data-testid="request-face">{useTabFace(TAB).label}</output> }
  const { router, store } = await mount(<><Face /><ChangeRequestTab id={tabId(TAB)} tab={TAB} /></>, async path => {
    if (path === "/api/integrations") return Response.json(CATALOG)
    if (path.includes("/threads?") || path.includes("/viewed?")) return Response.json({ items: [] })
    if (path.includes("/files?")) return Response.json({ items: [{ path: "src/main.rs", previous_path: null, status: "modified", additions: 1, deletions: 0, binary: false }], truncated: false })
    return Response.json(REQUEST)
  })
  expect(document.querySelector('[data-testid="request-face"]')?.textContent).toBe(`!${REQUEST.number} ${REQUEST.title}`)
  expect(document.querySelector("h1")?.textContent).toBe(`!${REQUEST.number} ${REQUEST.title}`)
  expect(document.body.textContent).not.toContain("pull request")
  expect(button("Update with rebase")).toBeDefined()
  expect(button("Update branch")).toBeUndefined()
  const field = (label: string) => document.getElementById([...document.querySelectorAll<HTMLLabelElement>("label")].find(item => item.textContent === label)!.htmlFor) as HTMLSelectElement
  expect([...field("Merge method").options].map(option => option.value)).toEqual(["squash"])
  expect([...field("Verdict").options].map(option => option.value)).toEqual(["approve", "comment"])
  await act(async () => { await router.navigate({ to: "/sessions/$sessionId", params: { sessionId: SESSION } }) })
  await click(button("Add to chat"))
  const attachment = store.getState().drafts[SESSION]?.attachments[0]
  expect(attachment?.name).toBe(`MR !${REQUEST.number}`)
  expect(requestText(REQUEST, MR_DESCRIPTOR.capabilities)).toStartWith(`Merge request !${REQUEST.number}:`)
  await click(button("Files"))
  const info = document.querySelector<HTMLButtonElement>('[aria-label="About viewed files"]')!
  await act(async () => { info.focus() })
  expect(document.body.textContent).toContain(`Caudra keeps these marks. ${MR_DESCRIPTOR.name} does not show them.`)
})
