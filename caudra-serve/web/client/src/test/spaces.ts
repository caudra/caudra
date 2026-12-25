import { ALL_SPACES, GENERAL, SPACE_CHOICES_PATH, SPACE_HISTORY_PATH, SPACE_ITEMS_PATH, SPACES_PATH, type SpaceChoices, type SpaceHistory, type SpaceItems, type SpacesView, type SpaceView, type Written } from "../spaces/api"

export const CAUDRA = "spc_01kd0000000000000000000001"
export const RELEASE = "spc_01kd0000000000000000000002"
export const CANARY = "spc_01kd0000000000000000000003"
export const CLIENT = "spc_01kd0000000000000000000004"
export const NEW_SPACE = "spc_01kd0000000000000000000005"
const REVISION = 12
const OK = 200
const JSON_TYPE = "application/json"

/** A space right in All spaces that limits nothing, but for `extra`. */
export const testSpace = (id: string, name: string, extra: Partial<SpaceView> = {}): SpaceView => ({
  id, parent: ALL_SPACES, name, path: name, depth: 1, limits: {}, default_mode: "yolo", paused: false, shell: true, spent: { usd: 0, tokens: 0, per: "month" }, ...extra,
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
    testSpace(RELEASE, "Release", { parent: CAUDRA, path: "Caudra/Release", depth: 2, limits: { tools: { except: ["shell"] } } }),
    testSpace(CANARY, "Canary", { parent: RELEASE, path: "Caudra/Release/Canary", depth: 3 }),
    testSpace(CLIENT, "Client"),
  ],
}

/** `view` with `change` in the space `id`, at the next revision. */
export const withSpace = (view: SpacesView, id: string, change: Partial<SpaceView>): SpacesView => ({
  ...view,
  revision: view.revision + 1,
  spaces: view.spaces.map((space) => (space.id === id ? { ...space, ...change } : space)),
})

/** What a write that affects nobody answers. */
export const written = (extra: Partial<Written> = {}): Written => ({ revision: REVISION, change: null, space: null, removed: [], warnings: [], affected: [], machines: [], ...extra })

export const refused = (status: number, body: { error: string; kind: string; field?: string }) => Response.json(body, { status })

export interface SentEdit {
  method: string
  path: string
  revision: string | null
  preview: boolean
  body: unknown
}

/** The spaces of a hub, which a test changes between requests. `write` answers every edit and its preview. */
export interface SpacesHub {
  view: SpacesView | Response
  items: SpaceItems
  history: SpaceHistory
  choices: SpaceChoices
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
    write: () => written(),
    read: [],
    sent: [],
    fetch: async (requested, init) => {
      const [path = "", search] = requested.split("?")
      const method = init?.method ?? "GET"
      if (method === "GET") {
        hub.read.push(requested)
        const answers: Record<string, unknown> = { [SPACES_PATH]: hub.view, [SPACE_ITEMS_PATH]: hub.items, [SPACE_HISTORY_PATH]: hub.history, [SPACE_CHOICES_PATH]: hub.choices }
        if (!(path in answers)) return new Promise(() => undefined)
        return answers[path] instanceof Response ? answers[path].clone() : Response.json(answers[path])
      }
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
