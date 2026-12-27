import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { MessagingSearch } from "#web/messaging/model"
import {
  cannotWake,
  FAILED_COMMISSIONS,
  inboxCounts,
  MACHINE_ROWS,
  MAIL_PAUSED,
  NO_MAIL_GRANT,
  NO_MAIL_GRANT_DETAIL,
  NO_TRAFFIC,
  NO_TRAFFIC_HERE,
  NOTHING_WAITS,
  OFFLINE,
  Overview,
  REVIEWS,
  REVIEWS_AND_BUDGETS,
  showAllMachines,
  THIS_HUB_TAG,
} from "#web/messaging/overview"
import { Routed } from "#web/test/router"
import type { InboxItem, InboxSummary } from "@/inbox/api"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import type { InboxListing } from "@/store/inbox"
import type { Activity, AgentView, Machine, Participant, Snapshot } from "@/store/messaging"

const HUB = "node_hub"
const LAPTOP = "node_laptop"
const NAS = "node_nas"
const CI = "node_ci"
const SENT = Date.UTC(2026, 10, 1, 12)
const REFUSED = "refused"
const HELD = "held"
const UNREAD = 3
const MORE_COMMISSIONS = 2
const WAKE_REASON = "no process of its node takes new sessions"
const MACHINES: Machine[] = [
  { node: HUB, machine: "hub", online: true, mail: true },
  { node: LAPTOP, machine: "laptop", online: true, mail: true },
  { node: NAS, machine: "nas", online: false, mail: true },
  { node: CI, machine: "ci", online: true, mail: false },
]
const BUILDER: Participant = {
  node: HUB, machine: "hub", instance: "ins_builder", session: "ses_builder", name: "Builder", handle: "peer_builder",
  topics: ["ci.failures"], groups: [], broadcasts: false, agent: null, inbound: "auto", revision: "1", control: true,
}
const AGENT: AgentView = {
  agent: { id: "agt_qa", node: LAPTOP, lifecycle: "active", seen_ms: SENT },
  alias: { alias: "qa", requires_agent_id: false },
  revision: null,
  conversation: null,
  wake: { wakeable: false, reason: WAKE_REASON },
}
const PAUSED_AGENT: AgentView = { ...AGENT, agent: { ...AGENT.agent, id: "agt_triage", lifecycle: "paused" }, alias: { alias: "triage", requires_agent_id: false }, wake: undefined }
const MESSAGE: Activity = {
  seq: 9, created_ms: SENT, kind: "topic", topic: "ci.failures", sender: "Builder", sender_session: BUILDER.session, sender_handle: "@peer_builder",
  statuses: ["delivered", REFUSED], unread: false, node: HUB, node_label: "hub", replies: 2, skipped: 0, root_seq: null, parent_seq: null,
}
const FROM_LAPTOP: Activity = { ...MESSAGE, seq: 8, kind: "direct", topic: null, statuses: [HELD], node: LAPTOP, node_label: "laptop", replies: 0, unread: true }
const DATA: Snapshot = {
  participants: [BUILDER],
  agents: [AGENT, PAUSED_AGENT],
  topics: [
    { name: "ci.failures", description: "", archived: false, revision: 1, count: 4, latest_ms: SENT },
    { name: "ci.old", description: "", archived: true, revision: 2, count: 1, latest_ms: SENT },
  ],
  groups: [{ name: "jobs", patterns: ["ci.*"], paused: false, created_ms: SENT, policy: { concurrency: 1, max_attempts: 3, max_backlog: 10 }, counts: { pending: 2, active: 1, paused: 0, completed: 4, failed: 1, cancelled: 0 } }],
  machines: MACHINES,
  activity: { items: [MESSAGE, FROM_LAPTOP], next: null },
  unread: UNREAD,
  paused: false,
}
const ITEM: InboxItem = {
  kind: "held", row: 1, agent: "agt_qa", alias: "qa", sender: null, reason: null, created_ms: SENT, expires_ms: null, finished_ms: null,
  attempts: 1, session: null, node: null, block: null, commission: null, work: null, budget: null,
}
const LISTING: InboxListing = {
  kind: "listed",
  items: [ITEM, { ...ITEM, kind: "approval", row: null, session: "ses_1", block: "permission" }, { ...ITEM, kind: "queue_problem", row: 2 }],
  next: null,
  more: { commission: MORE_COMMISSIONS, commission_failed: 0, work_review: 0 },
}
const SUMMARY: InboxSummary = { held: 40, commission: 1, commission_failed: 2, work_review: 0, budget: 0, approvals: [{ node: HUB, session: "ses_1", block: "permission" }] }
const EMPTY: InboxListing = { kind: "listed", items: [], next: null, more: { commission: 0, commission_failed: 0, work_review: 0 } }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function hubStore(listing: InboxListing | null, summary: InboxSummary | null): AppStore {
  const store = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ inboxListing: listing, inboxSummary: summary })
  return store
}

function mount({ data = DATA, search = {}, listing = LISTING, summary = null }: { data?: Snapshot; search?: MessagingSearch; listing?: InboxListing | null; summary?: InboxSummary | null } = {}) {
  const went: MessagingSearch[] = []
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(
    <StoreContext.Provider value={hubStore(listing, summary)}>
      <Routed>
        <Overview data={data} search={search} go={(change) => went.push(change)} compose={() => undefined} newTopic={() => undefined} refresh={() => undefined} />
      </Routed>
    </StoreContext.Provider>,
  ))
  return went
}

const byTestId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const allByTestId = (id: string) => [...document.querySelectorAll<HTMLElement>(`[data-testid="${id}"]`)]
const rowIds = (section: string) => [...byTestId(section)!.querySelectorAll("button[data-testid]")].map((row) => row.getAttribute("data-testid"))
const click = (element: HTMLElement | null) => act(() => element!.click())
/** The count a row of the overview shows. */
const count = (id: string) => byTestId(id)!.querySelector(".tabular-nums")?.textContent

test("what needs a decision comes first, and each count opens the list it counts", () => {
  const went = mount()

  expect(rowIds("overview-needs-you")).toEqual(["overview-review", "overview-unread", "overview-undelivered", `overview-status-${REFUSED}`])
  expect(["overview-review", "overview-unread", "overview-undelivered", `overview-status-${REFUSED}`].map(count)).toEqual([String(2 + MORE_COMMISSIONS), String(UNREAD), "1", "1"])
  for (const id of ["overview-review", "overview-unread", "overview-undelivered", `overview-status-${REFUSED}`]) click(byTestId(id))
  expect(went).toEqual([{ view: "inbox" }, { view: "inbox", box: "messages" }, { view: "inbox" }, { view: "activity", status: REFUSED }])
})

test.each([
  ["has listed nothing", EMPTY],
  ["has not answered", null],
])("an inbox that %s, with no unread reply or problem, says nothing waits", (_, listing) => {
  mount({ data: { ...DATA, unread: 0, activity: { items: [], next: null } }, listing })

  expect(byTestId("overview-needs-you")!.textContent).toContain(NOTHING_WAITS)
})

test("without the hub's summary an inbox with more pages unread counts what it read, with a plus", () => {
  expect(inboxCounts({ ...LISTING, next: 5 }, null)).toEqual({ decisions: { count: 2 + MORE_COMMISSIONS, partial: true }, failed: { count: 0, partial: true }, problems: { count: 1, partial: true } })
  expect(inboxCounts({ kind: "unavailable" }, null)).toEqual({ decisions: null, failed: null, problems: null })
})

test("the hub's summary counts every action exactly, apart from the delivery history the inbox read", () => {
  const went = mount({ listing: { ...LISTING, next: 5 }, summary: SUMMARY })

  expect(rowIds("overview-needs-you")).toEqual(["overview-review", "overview-failed", "overview-unread", "overview-undelivered", `overview-status-${REFUSED}`])
  expect(["overview-review", "overview-failed", "overview-undelivered"].map(count)).toEqual([String(SUMMARY.held + SUMMARY.commission + SUMMARY.approvals.length), String(SUMMARY.commission_failed), "1+"])
  expect(byTestId("overview-failed")!.textContent).toContain(FAILED_COMMISSIONS)
  click(byTestId("overview-failed"))
  expect(went).toEqual([{ view: "inbox", kind: "commission_failed" }])
})

test.each([
  [0, REVIEWS],
  [1, REVIEWS_AND_BUDGETS],
])("with %d spent budgets the reviews say what they are", (budget, detail) => {
  mount({ summary: { ...SUMMARY, budget } })

  expect(byTestId("overview-review")!.textContent).toContain(detail)
  expect(count("overview-review")).toBe(String(SUMMARY.held + SUMMARY.commission + SUMMARY.approvals.length + budget))
})

test("paused mail says why nothing moves", () => {
  mount({ data: { ...DATA, paused: true } })

  expect(byTestId("overview-paused")!.textContent).toBe(MAIL_PAUSED)
})

test("recent traffic lists the newest messages with their problems, and opens one in Activity", () => {
  const went = mount()

  const rows = allByTestId("overview-message")
  expect(rows.map((row) => row.textContent)).toEqual([
    expect.stringContaining("@peer_builder → ci.failures"),
    expect.stringContaining("@peer_builder → direct"),
  ])
  expect(rows[0].textContent).toContain(REFUSED)
  expect(rows[0].textContent).not.toContain("delivered")
  expect(rows[1].querySelector('[aria-label="Unread"]')).not.toBeNull()
  click(rows[1])
  click(byTestId("overview-all-activity"))
  expect(went).toEqual([{ view: "activity", seq: FROM_LAPTOP.seq }, { view: "activity" }])
})

test.each<[string, MessagingSearch, Snapshot, string]>([
  ["a hub without messages", {}, { ...DATA, activity: { items: [], next: null } }, NO_TRAFFIC],
  ["a machine that sent none of them", { node: CI }, DATA, NO_TRAFFIC_HERE],
])("%s says so where traffic would be", (_, search, data, said) => {
  mount({ data, search })

  expect(byTestId("overview-traffic")!.textContent).toContain(said)
  expect(byTestId("overview-all-activity") !== null).toBe(data.activity.items.length > 0)
})

test("agents count by the states Participants filters by, and each opens that filter", () => {
  const went = mount()

  expect(rowIds("overview-agents")).toEqual(["overview-state-live", "overview-state-sleeping", "overview-state-paused"])
  expect(byTestId("overview-state-sleeping")!.textContent).toContain(cannotWake(1))
  click(byTestId("overview-state-sleeping"))
  expect(went).toEqual([{ view: "participants", status: "sleeping" }])
})

test("topics count those not archived, and work sums what waits and failed", () => {
  const went = mount()

  expect(byTestId("overview-topics")!.textContent).toContain("1 archived")
  expect(byTestId("overview-groups")!.textContent).toContain("2 waiting · 1 in progress · 1 failed")
  click(byTestId("overview-topics"))
  click(byTestId("overview-groups"))
  expect(went).toEqual([{ view: "topics" }, { view: "work" }])
})

test("machines list the hub first, then those that need attention, each saying what the hub can observe", () => {
  const went = mount()

  const rows = allByTestId("overview-machine")
  expect(rows.map((row) => row.textContent)).toEqual([
    expect.stringContaining(THIS_HUB_TAG),
    expect.stringContaining(OFFLINE),
    expect.stringContaining(NO_MAIL_GRANT),
    expect.stringContaining("laptop"),
  ])
  expect(rows[2].textContent).toContain(NO_MAIL_GRANT_DETAIL)
  click(rows[1])
  expect(went).toEqual([{ view: "participants", node: NAS }])
})

test("a machine scope narrows who takes part, the traffic and the machines", () => {
  mount({ search: { node: LAPTOP } })

  expect(allByTestId("overview-machine").map((row) => row.textContent)).toEqual([expect.stringContaining("laptop")])
  expect(allByTestId("overview-message")).toHaveLength(1)
  expect(rowIds("overview-agents")).toEqual(["overview-state-sleeping", "overview-state-paused"])
})

test("a long fleet lists a few machines and offers the rest", () => {
  const fleet = Array.from({ length: MACHINE_ROWS + 2 }, (_, index): Machine => ({ node: `node_${index}`, machine: `machine ${index}`, online: true, mail: true }))
  mount({ data: { ...DATA, machines: fleet } })

  expect(allByTestId("overview-machine")).toHaveLength(MACHINE_ROWS)
  expect(byTestId("overview-all-machines")!.textContent).toBe(showAllMachines(fleet.length))
  click(byTestId("overview-all-machines"))
  expect(allByTestId("overview-machine")).toHaveLength(fleet.length)
})
