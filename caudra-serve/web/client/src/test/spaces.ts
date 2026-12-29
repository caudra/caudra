import { TICKET_PATH } from "../acp/wire"
import type { SessionStatus } from "../events/stream"
import type { LinkedNode } from "../nodes/api"
import { ALL_SPACES, GENERAL, SPACE_ACCESS_PATH, SPACE_CHOICES_PATH, SPACE_HISTORY_PATH, SPACE_ITEMS_PATH, SPACES_PATH, type ItemKind, type SpaceActivity, type SpaceChoices, type SpaceHistory, type SpaceId, type SpaceItem, type SpaceItems, type SpacesView, type SpaceView, type Written } from "../spaces/api"
import { CHANGE_ON_HUB, SPACE_GONE } from "../spaces/text"
import { createAppStore, type StoreDeps } from "../store"
import { testNodeId } from "./ids"
import { TEST_PAGE } from "./page"

export const CAUDRA = "spc_01kd0000000000000000000001"
export const RELEASE = "spc_01kd0000000000000000000002"
export const CANARY = "spc_01kd0000000000000000000003"
export const CLIENT = "spc_01kd0000000000000000000004"
export const NEW_SPACE = "spc_01kd0000000000000000000005"
const REVISION = 12
export const SAVED_CHANGE = 41
const OK = 200
const NOT_FOUND = 404
const CONFLICT = 409
export const UNPROCESSABLE = 422
const SERVER_ERROR = 500
const JSON_TYPE = "application/json"

export const activityPath = (space: string) => `${SPACES_PATH}/${space}/activity`
/** The activity of a space where nothing happened. */
export const NOTHING_DONE: SpaceActivity = { used: [], blocked: [], commands: [], nodes: [], offer: null }

const NOTHING_SPENT = { usd: 0, tokens: 0 }

/** A space right in All spaces that limits nothing, but for `extra`. */
export const testSpace = (id: string, name: string, extra: Partial<SpaceView> = {}): SpaceView => ({
  id, parent: ALL_SPACES, name, path: name, depth: 1, limits: {}, default_mode: "yolo", paused: false, revision: REVISION, shell: true, writes: true, spent: { ...NOTHING_SPENT, per: "month" }, spent_in: { day: NOTHING_SPENT, week: NOTHING_SPENT, month: NOTHING_SPENT }, ...extra,
})

/** All spaces, General, Caudra with Release and Release with Canary in it, and Client. */
export const TEST_SPACES: SpacesView = {
  revision: REVISION,
  used: true,
  managed_by: null,
  spaces: [
    testSpace(ALL_SPACES, "All spaces", { parent: null, depth: 0, default_mode: null, limits: { websites: { except: ["ads.example.com"] } } }),
    testSpace(GENERAL, "General", { default_mode: null }),
    testSpace(CAUDRA, "Caudra", { limits: { tools: { except: ["browser"] } } }),
    testSpace(RELEASE, "Release", { parent: CAUDRA, path: "Caudra/Release", depth: 2, limits: { tools: { except: ["shell"] } }, shell: false }),
    testSpace(CANARY, "Canary", { parent: RELEASE, path: "Caudra/Release/Canary", depth: 3, shell: false }),
    testSpace(CLIENT, "Client"),
  ],
}

/** The spaces of a machine whose user made none. */
export const ONLY_GENERAL: SpacesView = { ...TEST_SPACES, used: false, spaces: TEST_SPACES.spaces.slice(0, 2) }

/** {@link TEST_SPACES} with a second Release, {@link NEW_SPACE}, in Client. */
export const TWO_RELEASES: SpacesView = { ...TEST_SPACES, spaces: [...TEST_SPACES.spaces, testSpace(NEW_SPACE, "Release", { parent: CLIENT, path: "Client/Release", depth: 2 })] }

/** `view` with `change` in the space `id`, at the next revision. */
export const withSpace = (view: SpacesView, id: string, change: Partial<SpaceView>): SpacesView => ({
  ...view,
  revision: view.revision + 1,
  spaces: view.spaces.map((space) => (space.id === id ? { ...space, revision: view.revision + 1, ...change } : space)),
})

/** {@link TEST_SPACES} once Client is gone. */
export const WITHOUT_CLIENT: SpacesView = { ...TEST_SPACES, revision: REVISION + 1, spaces: TEST_SPACES.spaces.filter(({ id }) => id !== CLIENT) }

/** An item that belongs to General and is shared with no space, but for `extra`. */
export const testItem = (kind: ItemKind, item: string, name: string, extra: Partial<SpaceItem> = {}): SpaceItem => ({ kind, item, name, detail: "", home: GENERAL, shared: [], ...extra })

/** The status of a chat of the server, which tells of no space unless `space` is given. */
export const testStatus = (session: string, state: SessionStatus["state"], space?: SpaceId | null): SessionStatus => ({
  session, state, holder: "server", subagents: [], more: 0, ...(space !== undefined && { space }),
})

/** The linked machine "gpu", whose processes start sessions in `modes` at most. */
export const testMachine = (modes: string[], extra: Partial<LinkedNode> = {}): LinkedNode => ({
  id: testNodeId("gpu"), label: "gpu", kind: "remote", online: true, sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null, ...extra,
  instances: modes.map((mode, index) => ({
    instance: `i-${index}`, process_kind: "server", pid: 1, app_version: "0.3.0", linked_at: 0,
    policy: { revision: 1, paused: false, allow_new_sessions: true, max_permission_mode: mode, services: [], roots: [] },
  })),
})

/** What a write that affects nobody answers. */
export const written = (extra: Partial<Written> = {}): Written => ({ revision: REVISION, change: null, space: null, removed: [], warnings: [], affected: [], machines: [], ...extra })

/** Answers a preview as one that affects nobody, and a save as the next change, made in `space`. */
export const saves = (space: string | null) => ({ preview }: SentEdit) => (preview ? written() : written({ revision: REVISION + 1, change: SAVED_CHANGE, space }))

export const refused = (status: number, body: { error: string; kind: string; field?: string }) => Response.json(body, { status })
/** The answer to an edit of `space` once it is gone. */
export const unknownSpace = (space: string) => refused(NOT_FOUND, { error: `No space ${space}.`, kind: "unknown_space" })

/** What takes Release out of the reach of the user: the spaces then, the answer to an edit of it, and what the page says. */
export const OUT_OF_REACH: [string, SpacesView, () => Response, string][] = [
  ["is deleted", { ...TEST_SPACES, revision: REVISION + 1, spaces: TEST_SPACES.spaces.filter(({ id }) => id !== RELEASE && id !== CANARY) }, () => unknownSpace(RELEASE), SPACE_GONE],
  ["comes under a hub", { ...TEST_SPACES, revision: REVISION + 1, managed_by: "Home hub" }, () => refused(CONFLICT, { error: CHANGE_ON_HUB, kind: "managed" }), CHANGE_ON_HUB],
]

export interface SentEdit {
  method: string
  path: string
  revision: string | null
  preview: boolean
  body: unknown
}

/** The spaces of a hub, which a test changes between requests. `write` answers every edit and its preview. */
export interface SpacesHub {
  view: SpacesView
  items: SpaceItems
  history: SpaceHistory
  choices: SpaceChoices
  /** What was used and blocked in every space. */
  activity: SpaceActivity
  /** What a GET of any other path answers, by the path before the question mark. One that is a promise comes later. */
  answers: Record<string, unknown>
  /** The paths where a GET finds that the server fails. */
  down: string[]
  write: (sent: SentEdit) => Written | Response | Promise<Written | Response>
  /** Every path asked for with GET. */
  read: string[]
  sent: SentEdit[]
  /** Answers everything about spaces and leaves the rest without an answer. */
  fetch: (path: string, init?: RequestInit) => Promise<Response>
}

export function spacesHub(start: Partial<SpacesHub> = {}): SpacesHub {
  const hub: SpacesHub = {
    view: TEST_SPACES,
    items: { revision: REVISION, items: [] },
    history: { changes: [], more: false },
    choices: { tools: [], efforts: [], computers_only: null },
    activity: NOTHING_DONE,
    answers: {},
    down: [],
    write: () => written(),
    read: [],
    sent: [],
    fetch: async (requested, init) => {
      const [path = "", search] = requested.split("?")
      const method = init?.method ?? "GET"
      if (path === SPACE_ACCESS_PATH) return Response.json(hub.answers[path] ?? { blocked: {} })
      if (method === "GET") {
        hub.read.push(requested)
        const answers: Record<string, unknown> = {
          [SPACES_PATH]: hub.view, [SPACE_ITEMS_PATH]: hub.items, [SPACE_HISTORY_PATH]: hub.history, [SPACE_CHOICES_PATH]: hub.choices,
          ...Object.fromEntries(hub.view.spaces.map(({ id }) => [activityPath(id), hub.activity])),
          ...hub.answers,
        }
        if (hub.down.includes(path)) return new Response("down", { status: SERVER_ERROR })
        return path in answers ? Response.json(await answers[path]) : new Promise(() => undefined)
      }
      // A picked space lists its sessions over the chat connection, which stays unopened here.
      if (path === TICKET_PATH) return new Promise(() => undefined)
      const headers = new Headers(init?.headers)
      const edit: SentEdit = {
        method,
        path: requested.replace(/[?&]preview=true$/, ""),
        revision: headers.get("If-Match"),
        preview: new URLSearchParams(search).get("preview") === "true",
        body: init?.body === undefined || headers.get("Content-Type") !== JSON_TYPE ? undefined : JSON.parse(String(init.body)),
      }
      hub.sent.push(edit)
      const answer = await hub.write(edit)
      return answer instanceof Response ? answer : Response.json(answer, { status: OK })
    },
    ...start,
  }
  return hub
}

/** The store of a signed-in page whose hub answers as `hub`, but for `extra`. */
export const storeOn = (hub: Pick<SpacesHub, "fetch">, extra: Partial<StoreDeps> = {}) => createAppStore({
  page: TEST_PAGE,
  fetch: hub.fetch,
  storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
  openSocket: () => new Promise(() => undefined),
  route: { read: () => null, write: () => undefined },
  schedule: (flush) => queueMicrotask(flush),
  newPromptId: () => crypto.randomUUID(),
  setTimeout: () => () => undefined,
  ...extra,
})
