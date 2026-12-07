import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { hubSecretReply, type AskedQuestion, type NativeAnswer } from "@/acp/controls"
import { HUB_LABEL, KEEP_ON_HUB, otherHolders, replaceOnHub } from "@/chat/ask-words"
import type { QuestionAsk } from "@/chat/question"
import { emptySession } from "@/chat/reducer"
import { HUB_ENV_ENTRIES_PATH, HUB_ENV_PATH, hubEntryPath, type HubEntry, type HubEnvReply } from "@/env/api"
import { STALE_HUB_ENV } from "@/env/text"
import { nodeIdSchema, SELF_NODE, type NodeId } from "@/lib/node"
import { QuestionCard } from "#web/chat/question-card"
import { LONE_SEAT, SEAT_SESSION } from "#web/test/seat"
import { createAppStore, StoreContext } from "@/store"

const GPU = nodeIdSchema.parse("g".repeat(43))
const NAS = nodeIdSchema.parse("n".repeat(43))
const NAME = "DEPLOY_TOKEN"
const VALUE = "secret-canary-4711"
const NEW_ID = "env_new"
const STALE_STATUS = 412
const TAKEN_STATUS = 409
const LABEL_TAKEN = "Another entry of this name has this label"

const linked = (id: NodeId, label: string, managed: boolean) => ({
  id, label, kind: "remote", online: true, managed, no_manage: false, instances: [], sessions: { total: 1, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
})
const entry = (id: string, label: string, holders: NodeId[]): HubEntry => ({
  id, name: NAME, label, kind: "secret", masked: true, config_backed: false, holders, used_on_hub: false, refusals: [],
})
const inventory = (entries: HubEntry[], revision = "4"): HubEnvReply => ({
  revision, names: entries.length === 0 ? [] : [{ name: NAME, entries, skipped_on_hub: false }], pass: [],
})

interface Sent {
  path: string
  method: string
  ifMatch: string | null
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

/** Mounts the secret card of a session on `node`, with `nodes` linked, the hub answering its entries with each of
 * `reads` in turn and writes with `answer`. */
async function mount({ node = GPU, nodes = [linked(GPU, "gpu", true)], reads = [inventory([])], answer = () => Response.json({ revision: "5", entry: entry(NEW_ID, "gpu", [GPU]), lent: [{ resource: { kind: "variable", id: NEW_ID }, node: GPU, outcome: "assigned" }] }) }: {
  node?: NodeId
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
        sent.push({ path, method, ifMatch: null, body: {} })
        return Response.json(reads[Math.min(read++, reads.length - 1)])
      }
      if (method !== "GET") {
        const request = { path, method, ifMatch: new Headers(init?.headers).get("If-Match"), body: JSON.parse(String(init?.body)) as Record<string, unknown> }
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
  store.setState({ sessions: { [SEAT_SESSION]: emptySession(SEAT_SESSION, null, node) }, nodeListing: { kind: "listed", nodes } } as never)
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
  return { sent, answered }
}

/** Types the value, ticks the hub choice and saves. */
async function keepOnHub() {
  await type(card().querySelector<HTMLInputElement>('input[type="password"]')!, VALUE)
  await click(testId("secret-hub"))
  await click(card().querySelector<HTMLElement>('button[type="submit"]'))
}

test.each([
  ["the hub's own session", SELF_NODE, true],
  ["a node the hub does not manage", GPU, false],
])("%s gets no hub choice and the hub's entries are never read", async (_, node, managed) => {
  const { sent } = await mount({ node, nodes: [linked(GPU, "gpu", managed)] })

  expect(testId("secret-card")).not.toBeNull()
  expect(testId("secret-hub")).toBeNull()
  expect(card().textContent).not.toContain(KEEP_ON_HUB)
  expect(sent).toEqual([])
})

test("a node holding the hub's own config entry of the name gets no hub choice, as only the hub's config changes it", async () => {
  await mount({ reads: [inventory([{ ...entry(`remembered:${NAME}`, NAME, [GPU]), config_backed: true }])] })

  expect(testId("secret-hub")).toBeNull()
})

test("a managed node without an entry of the name keeps it in a new secret entry, labelled with the node's name and lent to it alone", async () => {
  const { sent, answered } = await mount()
  expect(card().textContent).toContain(KEEP_ON_HUB)

  await click(testId("secret-hub"))
  expect(card().textContent).toContain(HUB_LABEL)
  expect((testId("secret-hub-label") as HTMLInputElement).value).toBe("gpu")
  await click(testId("secret-hub"))
  await keepOnHub()

  const post = sent.find((request) => request.method === "POST")
  expect(post).toEqual({ path: HUB_ENV_ENTRIES_PATH, method: "POST", ifMatch: '"4"', body: { name: NAME, label: "gpu", kind: "secret", value: VALUE, lend_to: [GPU], use_on_hub: false } })
  expect(answered).toEqual([hubSecretReply(NEW_ID)])
  expect(JSON.stringify(answered)).not.toContain(VALUE)
})

test.each([
  [[GPU], null],
  [[GPU, NAS], otherHolders(1)],
])("a node holding an entry of the name replaces its value, warning when others hold it (%p)", async (holders, warning) => {
  const held = entry("env_ci", "ci", holders)
  const { sent, answered } = await mount({ reads: [inventory([entry("env_other", "other", [NAS]), held])], answer: () => Response.json({ revision: "5", entry: held }) })
  expect(card().textContent).toContain(replaceOnHub("ci"))

  await keepOnHub()

  expect(testId("secret-hub-label")).toBeNull()
  expect(testId("secret-hub-others")?.textContent ?? null).toBe(warning)
  expect(sent.filter((request) => request.method !== "GET")).toEqual([{ path: hubEntryPath(held.id), method: "PATCH", ifMatch: '"4"', body: { value: VALUE } }])
  expect(answered).toEqual([hubSecretReply(held.id)])
})

test("a refusal from the hub shows on the card and leaves the question open", async () => {
  const { answered } = await mount({ answer: () => Response.json({ error: LABEL_TAKEN, kind: "label_taken" }, { status: TAKEN_STATUS }) })

  await keepOnHub()

  expect(testId("secret-hub-problem")?.textContent).toBe(LABEL_TAKEN)
  expect(answered).toEqual([])
})

test("entries that changed under the card are read again and the save tried once more", async () => {
  let writes = 0
  const { sent, answered } = await mount({
    reads: [inventory([]), inventory([], "6")],
    answer: () => (writes++ === 0
      ? Response.json({ error: "stale", kind: "stale" }, { status: STALE_STATUS })
      : Response.json({ revision: "7", entry: entry(NEW_ID, "gpu", [GPU]), lent: [{ resource: { kind: "variable", id: NEW_ID }, node: GPU, outcome: "assigned" }] })),
  })

  await keepOnHub()

  expect(sent.filter((request) => request.method === "POST").map((request) => request.ifMatch)).toEqual(['"4"', '"6"'])
  expect(answered).toEqual([hubSecretReply(NEW_ID)])
})

test("entries that changed into another choice stop the save and say so", async () => {
  const { answered } = await mount({
    reads: [inventory([]), inventory([entry("env_ci", "ci", [GPU])], "6")],
    answer: () => Response.json({ error: "stale", kind: "stale" }, { status: STALE_STATUS }),
  })

  await keepOnHub()

  expect(testId("secret-hub-problem")?.textContent).toBe(STALE_HUB_ENV)
  expect(card().textContent).toContain(replaceOnHub("ci"))
  expect(answered).toEqual([])
})
