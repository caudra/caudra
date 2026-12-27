import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { hubSecretReply, secretReply, type AskedQuestion, type NativeAnswer } from "@/acp/controls"
import { HOLDERS_CHANGED, HUB_GONE, HUB_LABEL, KEEP_EVERYWHERE, KEEP_ON_HUB, notKept, otherHolders, replaceOnHub, switchesFrom } from "@/chat/ask-words"
import type { QuestionAsk } from "@/chat/question"
import { emptySession } from "@/chat/reducer"
import { HUB_ENV_KEEP_PATH, HUB_ENV_PATH, type HubEntry, type HubEnvReply } from "@/env/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { GENERAL, type SpaceId } from "@/spaces/api"
import { testNodeId } from "@/test/ids"
import { CLIENT, TEST_SPACES, testStatus } from "@/test/spaces"
import { QuestionCard } from "#web/chat/question-card"
import { LONE_SEAT, SEAT_SESSION } from "#web/test/seat"
import { createAppStore, StoreContext } from "@/store"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const NAME = "DEPLOY_TOKEN"
const VALUE = "secret-canary-4711"
const NEW_ID = "env_new"
const DIGEST = "digest-1"
const CONFLICT_STATUS = 409
const LABEL_TAKEN = "Another entry of this name has this label"
const HOLDERS_CHANGED_ERROR = "Which nodes hold this entry changed since it was read, so nothing was kept. Read it again"
const NOT_KEPT_ERROR = "The node was not given the secret, so the hub kept nothing"
const NODE_REASON = "invalid_value"

const linked = (id: NodeId, label: string, managed: boolean) => ({
  id, label, kind: "remote", online: true, managed, no_manage: false, instances: [], sessions: { total: 1, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
})
const entry = (id: string, label: string, holders: NodeId[], extra: Partial<HubEntry> = {}): HubEntry => ({
  id, name: NAME, label, kind: "secret", masked: true, config_backed: false, holders, used_on_hub: false, refusals: [], ...extra,
})
const inventory = (entries: HubEntry[], revision = "4"): HubEnvReply => ({
  revision, names: entries.length === 0 ? [] : [{ name: NAME, entries, skipped_on_hub: false }], pass: [],
})
const kept = (id: string) => Response.json({ revision: "5", entry: entry(id, "gpu", [GPU]), digest: DIGEST, lent: [] })

interface Sent {
  path: string
  method: string
  body: Record<string, unknown>
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const testId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const card = () => testId("secret-card")!
const submit = () => card().querySelector<HTMLButtonElement>('button[type="submit"]')!

async function type(input: HTMLInputElement, text: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!
  await act(async () => {
    setter.call(input, text)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await settled()
}

/** Mounts the secret card of a session on `node` in `space`, with `nodes` linked, the hub answering its entries with
 * each of `reads` in turn and writes with `answer`. */
async function mount({ node = GPU, space, nodes = [linked(GPU, "gpu", true)], reads = [inventory([])], answer = () => kept(NEW_ID) }: {
  node?: NodeId
  space?: SpaceId
  nodes?: ReturnType<typeof linked>[]
  reads?: HubEnvReply[]
  answer?: (sent: Sent) => Response
} = {}) {
  const sent: Sent[] = []
  const answered: NativeAnswer[] = []
  let read = 0
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method === "GET" && path === HUB_ENV_PATH) {
        sent.push({ path, method, body: {} })
        return Response.json(reads[Math.min(read++, reads.length - 1)])
      }
      if (method !== "GET") {
        const request = { path, method, body: JSON.parse(String(init?.body)) as Record<string, unknown> }
        sent.push(request)
        return answer(request)
      }
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  store.setState({
    sessions: { [SEAT_SESSION]: emptySession(SEAT_SESSION, null, node) }, statuses: { [SEAT_SESSION]: testStatus(SEAT_SESSION, "idle", space) },
    nodeListing: { kind: "listed", nodes },
  } as never)
  const question: AskedQuestion = { question: "Deploys need it.", header: "Deploy token", options: [], multiple: false, optional: false, default: [], answer: { kind: "secret", name: NAME } }
  const ask: QuestionAsk = { kind: "question", requestId: 1, nativeId: "q-1", message: "", questions: [question], source: null, subagentId: null }
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <StoreContext.Provider value={store}>
      <QuestionCard ask={ask} answer={(_, reply) => answered.push(reply as NativeAnswer)} seat={LONE_SEAT} />
    </StoreContext.Provider>,
  ))
  await settled()
  const keeps = () => sent.filter((request) => request.path === HUB_ENV_KEEP_PATH)
  return { store, sent, keeps, answered }
}

/** Types the value, ticks the hub choice and saves. */
async function keepOnHub() {
  await type(card().querySelector<HTMLInputElement>('input[type="password"]')!, VALUE)
  await click(testId("secret-hub"))
  await click(submit())
}

test.each<[string, NodeId, boolean, SpaceId]>([
  ["the hub's own session", SELF_NODE, true, GENERAL],
  ["a node the hub does not manage", GPU, false, GENERAL],
  ["a session outside General", GPU, true, CLIENT],
])("%s gets no hub choice and the hub's entries are never read", async (_, node, managed, space) => {
  const { sent } = await mount({ node, space, nodes: [linked(GPU, "gpu", managed)] })

  expect(testId("secret-card")).not.toBeNull()
  expect(testId("secret-hub")).toBeNull()
  expect(card().textContent).not.toContain(KEEP_ON_HUB)
  expect(sent).toEqual([])
})

test.each<[string, string | null, string]>([
  ["the space of the session, which alone shares what it keeps", CLIENT, `${KEEP_EVERYWHERE} in Client`],
  ["every session while nobody decided the space of this one", null, KEEP_EVERYWHERE],
])("a secret is kept for %s", async (_, space, words) => {
  const { store } = await mount()
  expect(card().textContent).toContain(KEEP_EVERYWHERE)

  await act(async () => store.setState({ spaces: TEST_SPACES, statuses: { [SEAT_SESSION]: testStatus(SEAT_SESSION, "idle", space) } }))

  expect(card().textContent).toContain(words)
})

test("a managed node without an entry of the name keeps it in a new entry, labelled with the node's name, and answers its digest", async () => {
  const { keeps, answered } = await mount()
  expect(card().textContent).toContain(KEEP_ON_HUB)

  await click(testId("secret-hub"))
  expect(card().textContent).toContain(HUB_LABEL)
  expect((testId("secret-hub-label") as HTMLInputElement).value).toBe("gpu")
  await click(testId("secret-hub"))
  await keepOnHub()

  expect(keeps()).toEqual([{ path: HUB_ENV_KEEP_PATH, method: "POST", body: { node: GPU, name: NAME, value: VALUE, label: "gpu" } }])
  expect(answered).toEqual([hubSecretReply(NEW_ID, DIGEST)])
  expect(JSON.stringify(answered)).not.toContain(VALUE)
})

test.each([
  [[GPU], null],
  [[GPU, NAS], otherHolders(1)],
])("a node holding a secret entry of the name replaces its value, warning when others hold it (%p)", async (holders, warning) => {
  const held = entry("env_ci", "ci", holders)
  const { keeps, answered } = await mount({ reads: [inventory([entry("env_other", "other", [NAS]), held])], answer: () => kept(held.id) })
  expect(card().textContent).toContain(replaceOnHub("ci"))

  await keepOnHub()

  expect(testId("secret-hub-label")).toBeNull()
  expect(testId("secret-hub-others")?.textContent ?? null).toBe(warning)
  expect(keeps().map((request) => request.body)).toEqual([{ node: GPU, name: NAME, value: VALUE, replace: { id: held.id, holders } }])
  expect(answered).toEqual([hubSecretReply(held.id, DIGEST)])
})

test.each([
  ["a variable", entry("env_region", "region", [GPU, NAS], { kind: "variable" })],
  ["the hub's own config entry", entry(`config:${NAME}`, "config", [GPU], { kind: "variable", config_backed: true })],
])("a node holding %s of the name switches to a new secret entry, never replacing it", async (_, held) => {
  const { keeps, answered } = await mount({ reads: [inventory([held])] })
  expect(card().textContent).toContain(KEEP_ON_HUB)
  expect(card().textContent).not.toContain(replaceOnHub(held.label))

  await keepOnHub()

  expect(testId("secret-hub-switch")?.textContent).toBe(switchesFrom(held.label))
  expect(keeps().map((request) => request.body)).toEqual([{ node: GPU, name: NAME, value: VALUE, label: "gpu", replace: { id: held.id, holders: held.holders } }])
  expect(answered).toEqual([hubSecretReply(NEW_ID, DIGEST)])
})

test("a refusal from the hub shows on the card and leaves the question open", async () => {
  const { answered } = await mount({ answer: () => Response.json({ error: LABEL_TAKEN, kind: "label_taken" }, { status: CONFLICT_STATUS }) })

  await keepOnHub()

  expect(testId("secret-hub-problem")?.textContent).toBe(LABEL_TAKEN)
  expect(answered).toEqual([])
})

test("holders that changed under the card show the new warning and keep nothing until the user saves again", async () => {
  const before = entry("env_ci", "ci", [GPU])
  const after = entry("env_ci", "ci", [GPU, NAS])
  let tries = 0
  const { keeps, answered } = await mount({
    reads: [inventory([before]), inventory([after], "6")],
    answer: () => (tries++ === 0
      ? Response.json({ error: HOLDERS_CHANGED_ERROR, kind: "holders_changed", held: after.id, holders: after.holders }, { status: CONFLICT_STATUS })
      : kept(after.id)),
  })

  await keepOnHub()

  expect(testId("secret-hub-problem")?.textContent).toBe(HOLDERS_CHANGED)
  expect(testId("secret-hub-others")?.textContent).toBe(otherHolders(1))
  expect(keeps()).toHaveLength(1)
  expect(answered).toEqual([])

  await click(submit())

  expect(keeps().map((request) => request.body.replace)).toEqual([{ id: before.id, holders: [GPU] }, { id: after.id, holders: [GPU, NAS] }])
  expect(answered).toEqual([hubSecretReply(after.id, DIGEST)])
})

test("a node that did not take the new entry says why and keeps the question open", async () => {
  const { answered } = await mount({
    answer: () => Response.json({
      error: NOT_KEPT_ERROR, kind: "not_kept", lent: [{ resource: { kind: "variable", id: NEW_ID }, node: GPU, outcome: "refused", code: "node_refused", reason: NODE_REASON }],
    }, { status: CONFLICT_STATUS }),
  })

  await keepOnHub()

  expect(testId("secret-hub-problem")?.textContent).toBe(notKept(NODE_REASON))
  expect(answered).toEqual([])
})

test("a hub choice that became unavailable blocks the save instead of saving on the node, until it is unticked", async () => {
  const { store, keeps, answered } = await mount()
  await type(card().querySelector<HTMLInputElement>('input[type="password"]')!, VALUE)
  await click(testId("secret-hub"))

  await act(async () => store.setState({ nodeListing: { kind: "listed", nodes: [linked(GPU, "gpu", false)] } } as never))
  await settled()

  expect(testId("secret-hub-gone")?.textContent).toBe(HUB_GONE)
  expect(submit().disabled).toBe(true)
  await click(submit())
  expect(keeps()).toEqual([])
  expect(answered).toEqual([])

  await click(testId("secret-hub"))
  expect(testId("secret-hub")).toBeNull()
  await click(submit())
  expect(answered).toEqual([secretReply(VALUE, false)])
})
