import { expect, test } from "bun:test"

import { HUB_PROJECTS_BIND_PATH, HUB_PROJECTS_PATH, HUB_PROJECTS_REVIEW_PATH, hubProjectPath, REVISION_CONFLICT_KIND, type HubProject, type HubProjectsReply, type ProjectFolder } from "@/hub-projects/api"
import { foldersByMachine, staleFolders } from "@/hub-projects/model"
import { folderStateLabel, STALE_PROJECT, THIS_HUB } from "@/hub-projects/text"
import { TEST_PAGE } from "@/test/page"
import { testNodeId } from "@/test/ids"
import { createAppStore, type TokenStorage } from "@/store"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const PROJECT = "prj_01kc0000000000000000000abc"
const CONFLICT_STATUS = 409
const STALE_MESSAGE = "The project changed since it was read"

const storage: TokenStorage = { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} }

const folder = (node: string | null, path: string, extra: Partial<ProjectFolder> = {}): ProjectFolder => ({
  node, managed: true, local_id: `${node ?? "hub"}-${path}`, path, state: "bound", decided_by: "auto", candidates: [], ...(node === null ? {} : { label: node === GPU ? "gpu" : "nas" }), ...extra,
})

const project = (folders: ProjectFolder[]): HubProject => ({
  id: PROJECT, name: "caudra", description: "", kind: "git", issued_by: "self", revision: 3, created_ms: 0, aliases: [],
  evidence: { remotes: ["github.com/caudra/caudra"], roots: 1, names: [], packages: [] }, folders,
})

interface Sent {
  path: string
  method: string
  body: unknown
}

/** A store on a hub that lists `reply` and answers each change with `answer`. */
function hub(reply: HubProjectsReply, answer: (sent: Sent) => Response = () => Response.json({ project: PROJECT })) {
  const sent: Sent[] = []
  const store = createAppStore({
    page: TEST_PAGE,
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method !== "GET") {
        const request = { path, method, body: JSON.parse(String(init?.body)) as unknown }
        sent.push(request)
        return answer(request)
      }
      if (path === HUB_PROJECTS_PATH) return Response.json(reply)
      if (path === HUB_PROJECTS_REVIEW_PATH) return Response.json({ folders: [], merges: [] })
      return new Promise<Response>(() => undefined)
    },
    storage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  return { store, sent }
}

test("folders group by machine with this hub first and each machine's folders by path", () => {
  const machines = foldersByMachine([folder(NAS, "b"), folder(GPU, "z"), folder(null, "/srv/b"), folder(GPU, "a"), folder(null, "/srv/a")])
  expect(machines.map((machine) => [machine.name, machine.folders.map((each) => each.path)])).toEqual([
    [THIS_HUB, ["/srv/a", "/srv/b"]],
    ["gpu", ["a", "z"]],
    ["nas", ["b"]],
  ])
})

test("a stale folder needs review under the project it is still bound to", () => {
  const stale = folder(GPU, "caudra", { state: "stale" })
  expect(staleFolders({ projects: [project([folder(null, "/srv/caudra"), stale])], unbound: [] })).toEqual([{ folder: stale, project: project([folder(null, "/srv/caudra"), stale]) }])
})

test.each([
  ["auto", "Bound"],
  ["operator", "Confirmed"],
  ["marker", "Marker"],
] as const)("a folder bound by %s reads as %s", (decidedBy, label) => {
  expect(folderStateLabel("bound", decidedBy)).toBe(label)
})

test("binding a node's folder names the node and the project, then lists the projects again", async () => {
  const gpu = folder(GPU, "caudra", { state: "suggested" })
  const { store, sent } = hub({ projects: [project([])], unbound: [] })
  expect(await store.getState().bindHubFolder(gpu, PROJECT)).toEqual({ done: true })
  expect(sent).toEqual([{ path: HUB_PROJECTS_BIND_PATH, method: "POST", body: { node: GPU, local_id: gpu.local_id, project: PROJECT } }])
  expect(store.getState().hubProjects?.projects.map((each) => each.id)).toEqual([PROJECT])
})

test("a rename at an old revision says the project changed and shows it as it is now", async () => {
  const { store, sent } = hub({ projects: [project([])], unbound: [] }, () => Response.json({ error: STALE_MESSAGE, kind: REVISION_CONFLICT_KIND }, { status: CONFLICT_STATUS }))
  expect(await store.getState().changeHubProject(project([]), { name: "renamed" })).toEqual({ done: false, message: STALE_PROJECT })
  expect(sent).toEqual([{ path: hubProjectPath(PROJECT), method: "PATCH", body: { name: "renamed", revision: 3 } }])
  expect(store.getState().hubProjects).not.toBeNull()
})
