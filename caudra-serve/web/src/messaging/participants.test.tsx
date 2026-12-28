import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { createAppStore, StoreContext } from "@/store"
import type { AgentView, Participant, Snapshot } from "@/store/messaging"
import { CLIENT } from "@/test/spaces"
import { Routed } from "#web/test/router"
import { matches, validTopic } from "./memberships"
import type { MessagingProps, MessagingSearch } from "./model"
import { Participants } from "./participants"
import { TopicEditor, Topics } from "./topics"

const TOPIC = "ci.failures"
const LIVE: Participant = {
  node: "hub", machine: "Hub", instance: "first", session: "session1", name: "Builder", handle: null,
  topics: [TOPIC], groups: [], broadcasts: false, agent: null, inbound: "hold", revision: "live-3", control: true,
}
const AGENT: AgentView = {
  agent: { id: "agt_qa", node: "laptop", lifecycle: "active", seen_ms: 0 }, alias: { alias: "qa", requires_agent_id: false },
  conversation: { session: "session2", generation: 1 },
  revision: { revision: 3, definition: {
    cwd: "/qa", model: "reviewer", profile: "qa", mode: "build", permission_ceiling: "ask", inbound_policy: "auto", enabled: true,
    wake: { max_concurrent: 1, per_hour: 10 }, budget: { max_hops: 4, daily_usd: 2 }, topics: ["ci.**", "ci.success"], groups: ["jobs"],
  } },
}
const ACTIVE: Participant = { ...LIVE, session: "session2", agent: AGENT.agent.id, node: "laptop", machine: "Laptop", instance: "second", topics: ["ci.**"] }
const DATA: Snapshot = {
  participants: [LIVE], agents: [AGENT], unread: 0, paused: false, activity: { items: [], next: null },
  topics: [TOPIC, "ci.success", "ci.failures.web"].map(name => ({ name, count: 0, latest_ms: null, revision: 0, archived: false, description: "" })),
  machines: [LIVE, ACTIVE].map(({ node, machine }) => ({ node, machine, online: true, mail: true })),
  groups: [{ name: "jobs", paused: false, created_ms: 0, patterns: ["ci.*"], policy: { max_attempts: 2, max_backlog: 4, concurrency: 1 },
    counts: { pending: 0, active: 0, completed: 0, failed: 0, paused: 0, cancelled: 0 } }],
}
const MEMBERSHIP = "/api/messaging/membership"
globalThis.IS_REACT_ACT_ENVIRONMENT = true
let root: Root

afterEach(async () => {
  if (root) await act(async () => root.unmount())
  document.body.replaceChildren()
})

async function mount(search: MessagingSearch, snapshot = DATA, respond: (path: string) => unknown = () => AGENT) {
  const writes: { path: string; method: string; body: unknown }[] = []
  const moves: MessagingSearch[] = []
  const store = createAppStore({
    fetch: async (url, init) => {
      const path = String(url)
      if (!init?.method || init.method === "GET") return Response.json(DATA.activity)
      writes.push({ path, method: init.method, body: init.body ? JSON.parse(String(init.body)) : undefined })
      return Response.json(respond(path))
    },
    storage: { getItem: () => "device", setItem() {}, removeItem() {} }, openSocket: () => new Promise(() => {}),
    route: { read: () => null, write() {} }, schedule: queueMicrotask, newPromptId: () => crypto.randomUUID(), setTimeout: () => () => {},
  })
  root = createRoot(document.body.appendChild(document.createElement("div")))
  async function render(data: Snapshot) {
    const props: MessagingProps = { data, search, go: change => moves.push(change), refresh() {}, compose() {}, newTopic() {} }
    await act(async () => root.render(<StoreContext.Provider value={store}><Routed>
      {search.view === "topics" ? <Topics {...props} /> : search.view === "overview" ? <TopicEditor {...props} close={() => {}} /> : <Participants {...props} />}
    </Routed></StoreContext.Provider>))
  }
  await render(snapshot)
  return { writes, moves, render }
}

const check = (label: string) => document.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`)!
const text = () => document.body.textContent ?? ""
const button = (label: string) => Array.from(document.querySelectorAll("button")).find(b => b.textContent?.trim() === label)!
const click = (el: HTMLElement) => act(async () => el.click())
const submit = () => act(async () => document.querySelector("form")!.requestSubmit())

async function input(el: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(el, value)
    el.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

test("wildcards match whole segments and ** consumes at least one", () => {
  expect(matches("ci.**", "ci")).toBeFalse()
  expect(matches("ci.**", "ci.failures.web")).toBeTrue()
  expect(matches("ci.*", "ci.failures.web")).toBeFalse()
  expect(matches("*.failures", TOPIC)).toBeTrue()
  expect(validTopic("ci.*.**", true)).toBeTrue()
  expect(validTopic("ci.**.jobs", true)).toBeFalse()
  expect(validTopic("ci.*")).toBeFalse()
})

test("wildcard detach previews lost and remaining coverage, updates only the sleeping definition", async () => {
  const { writes } = await mount({ view: "topics", topic: TOPIC })
  expect(text()).toContain("Exact · active now")
  expect(text()).toContain("Wildcard ci.** · saved")
  expect(text()).toContain("jobs · ci.*")
  await click(check("Select @qa on Laptop"))
  await click(button("Detach (1)"))
  expect(text()).toContain("Loses coverage: ci.failures, ci.failures.web")
  expect(text()).toContain("Still covered: ci.success via ci.success")
  expect(writes).toHaveLength(0)
  await click(button("Apply to 1"))
  expect(writes).toEqual([{ path: "/api/agents/agt_qa", method: "PATCH", body: { revision: 3, definition: { ...AGENT.revision!.definition, topics: ["ci.success"] } } }])
})

test("a stale live edit after a saved edit retries only the unresolved instance with its refreshed revision", async () => {
  let first = true
  const { writes, render } = await mount({ participant: "second" }, { ...DATA, participants: [LIVE, ACTIVE] }, path => {
    if (path === MEMBERSHIP && first) { first = false; throw new Error("stale revision") }
    return { changed: true, saved: "ephemeral" }
  })
  await click(button("Change memberships"))
  await input(check("Topic pattern"), "release.*")
  await click(button("Apply to 1"))
  expect(text()).toContain("Saved for next wake. stale revision")
  expect(button("Review unresolved").disabled).toBeTrue()
  const saved = { ...AGENT, revision: { revision: 4, definition: { ...AGENT.revision!.definition, topics: ["ci.**", "ci.success", "release.*"] } } }
  await render({ ...DATA, agents: [saved], participants: [LIVE, { ...ACTIVE, revision: "live-4" }] })
  await click(button("Review unresolved"))
  await click(button("Apply to 1"))
  expect(writes.map(w => w.path)).toEqual(["/api/agents/agt_qa", MEMBERSHIP, MEMBERSHIP])
  expect(writes[2].body).toEqual({ instance: "second", revision: "live-4", action: "subscribe", value: "release.*" })
  expect(text()).toContain("Temporary session")
})

test("bulk actions pin distinct instances and exclude read-only peers with the same title", async () => {
  const denied = { ...LIVE, instance: "denied", control: false }
  const copy = { ...LIVE, instance: "copy", revision: "live-5" }
  const { writes } = await mount({ view: "participants" }, { ...DATA, agents: [], participants: [LIVE, denied, copy] }, () => ({ saved: "pending", changed: true }))
  await click(check("Select all editable participants"))
  await click(button("Change memberships (2)"))
  await input(check("Topic pattern"), "review")
  await click(button("Apply to 2"))
  expect(writes.map(w => w.body)).toEqual([LIVE, copy].map(({ instance, revision }) => ({ instance, revision, action: "subscribe", value: "review" })))
})

test("archive shows other machines and consumer groups before adopting an observed topic", async () => {
  const { writes } = await mount({ view: "topics", node: "hub", topic: TOPIC })
  await click(button("Archive"))
  expect(document.querySelector('[role="dialog"]')?.textContent).toContain("@qa · Laptop · ci.**")
  expect(writes).toHaveLength(0)
  await submit()
  expect(writes[0].body).toEqual({ name: TOPIC, description: "", archived: true, revision: 0 })
})

test("bulk patterns skip existing subscriptions, check the limit and chain returned revisions", async () => {
  const { writes } = await mount({ participant: LIVE.instance }, DATA, () => ({ changed: true, saved: "saved", revision: "live-4" }))
  await click(button("Change memberships"))
  await input(check("Topic pattern"), Array.from({ length: 16 }, (_, n) => `job.${n}`).join(","))
  expect(text()).toContain("Limit of 16")
  expect(button("Apply to 0").disabled).toBeTrue()
  await input(check("Topic pattern"), `${TOPIC}, release.*, docs.**, docs.**`)
  await click(button("Apply to 1"))
  expect(writes.map(write => write.body)).toEqual([
    { instance: LIVE.instance, revision: LIVE.revision, action: "subscribe", value: "release.*" },
    { instance: LIVE.instance, revision: "live-4", action: "subscribe", value: "docs.**" },
  ])
})

test("a failed save is distinct from an unapplied broadcast edit", async () => {
  const { writes } = await mount({ participant: LIVE.instance }, DATA, () => ({ changed: true, saved: "failed", save_error: "Disk full" }))
  await click(button("Turn on"))
  await click(button("Apply to 1"))
  expect(writes[0].body).toEqual({ instance: LIVE.instance, revision: LIVE.revision, action: "broadcasts", value: "true" })
  expect(text()).toContain("Applied now. Session save failed. Disk full")
})

test("new topics reject wildcard names and preserve exact routing keys", async () => {
  const { writes, moves } = await mount({ view: "overview" })
  const name = document.querySelector<HTMLInputElement>("form input")!
  await input(name, "jobs.**")
  expect(button("Create topic").disabled).toBeTrue()
  await input(name, "jobs.done")
  await submit()
  expect(writes[0].body).toEqual({ name: "jobs.done", description: "", archived: false, revision: 0 })
  expect(moves[0].topic).toBe("jobs.done")
})

test("a new topic cannot take the name of one that another space shares", async () => {
  const shared = { ...DATA.topics[0]!, name: `${CLIENT}/ci.deploys`, also: ["ci.deploys"] }
  await mount({ view: "overview" }, { ...DATA, topics: [shared] })
  await input(document.querySelector<HTMLInputElement>("form input")!, "ci.deploys")
  expect([button("Adopt topic").disabled, text().includes("This name is already taken.")]).toEqual([true, true])
})

test("editing an agent keeps its memberships and uses the reviewed revision", async () => {
  const { writes } = await mount({ participant: AGENT.agent.id })
  await click(button("Edit agent"))
  await input(document.querySelector<HTMLInputElement>('input[name="model"]')!, "other")
  await submit()
  expect(writes).toEqual([{ method: "PATCH", path: "/api/agents/agt_qa", body: { revision: 3, definition: { ...AGENT.revision!.definition, model: "other" } } }])
})

test("new agents are pinned to the selected machine with review on by default", async () => {
  const { writes } = await mount({ node: "laptop" })
  await click(button("New agent"))
  await input(document.querySelector<HTMLInputElement>('input[name="cwd"]')!, "/qa")
  await submit()
  expect(writes[0].body).toMatchObject({ alias: null, node: "laptop", definition: { cwd: "/qa", inbound_policy: "hold", permission_ceiling: "ask", budget: null } })
})

test("reclaim addresses the new agent and includes the retired agent ID", async () => {
  const { writes } = await mount({ participant: AGENT.agent.id }, { ...DATA, agents: [{ ...AGENT, alias: null }] })
  await click(button("Reclaim name"))
  await input(document.querySelector<HTMLInputElement>('input[name="alias"]')!, "@qa")
  await input(document.querySelector<HTMLInputElement>('input[name="old"]')!, "agt_old")
  await submit()
  expect(writes[0]).toEqual({ method: "POST", path: "/api/agents/agt_qa/reclaim", body: { alias: "qa", old: "agt_old" } })
})

test("pause needs confirmation and a removed selection never falls back to another participant", async () => {
  const { writes, render } = await mount({ participant: AGENT.agent.id }, { ...DATA, agents: [{ ...AGENT, wake: { wakeable: false, reason: "Daily budget reached" } }] })
  expect(text()).toContain("Wake unavailable: Daily budget reached")
  await click(button("Pause"))
  expect(writes).toHaveLength(0)
  await submit()
  expect(writes).toEqual([{ method: "POST", path: "/api/agents/agt_qa/pause", body: undefined }])
  await render({ ...DATA, agents: [] })
  expect(text()).toContain("no longer available")
})
