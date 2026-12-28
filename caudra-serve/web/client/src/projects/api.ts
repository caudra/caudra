import { z } from "zod"

import { isWorktreeTab, type CenterTab } from "@/center/model"
import { Refused, signedIn } from "@/lib/api"
import type { SpaceId } from "@/spaces/api"
import type { Fetch, TokenStorage } from "@/store/shell"
import { nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"
import { baseName, within } from "@/lib/paths"

export const PLACE_SEPARATOR = " · "
export const NO_PROJECTS = "No projects yet."
export type CloneRequest = { id: string; https_url: string; ssh_url: string | null; parent: string; name?: string }

export function projectsPath(node?: NodeId): string {
  return `${nodePrefix(node)}/projects`
}

export function projectPath(projectId: string, node?: NodeId): string {
  return `${projectsPath(node)}/${encodeURIComponent(projectId)}`
}

export function projectWorktreesPath(projectId: string, node?: NodeId): string {
  return `${projectPath(projectId, node)}/worktrees`
}

export function foldersPath(node?: NodeId): string {
  return `${nodePrefix(node)}/folders`
}

export function worktreePath(worktreeId: string, node?: NodeId): string {
  return `${nodePrefix(node)}/worktrees/${encodeURIComponent(worktreeId)}`
}

/** A project's or a worktree's row: its root, and where the server lists
 * every session grouped under it, in any directory below the root. */
export interface SessionGroup {
  root: string
  sessions: string
  /** The node the row is on, the server's own when absent. */
  node?: NodeId
}

export function projectGroup(project: Project): SessionGroup {
  const sessions = `${projectPath(project.id, project.node)}/sessions`
  return { root: project.root, sessions, ...(project.node ? { node: project.node } : {}) }
}

export function worktreeGroup(worktree: Worktree): SessionGroup {
  const sessions = `${worktreePath(worktree.id, worktree.node)}/sessions`
  return { root: worktree.root, sessions, ...(worktree.node ? { node: worktree.node } : {}) }
}

export interface ProjectSession {
  id: string
  title: string
  cwd: string
  updated_at: number
  /** The space it works in: absent for General, null while nobody decided it. */
  space?: SpaceId | null
}

/** A checkout of a project's repository. */
export interface Worktree {
  id: string
  root: string
  branch: string | null
  remote?: { host: string; path: string } | null
  remotes?: { name: string; host: string; path: string }[]
  /** The main checkout, which is never removed. */
  main: boolean
  sessions: ProjectSession[]
  /** The node that listed it, the server's own when absent. */
  node?: NodeId
  /** A project outside git, which the workbench browses without source control. */
  folder?: true
  /** The session whose shell added a linked worktree, while the session list shows it. */
  origin?: WorktreeOrigin | null
}

/** The session that added a linked worktree, as a chat tab opens it. */
export interface WorktreeOrigin {
  session: string
  title: string
  cwd: string
  /** Where the session worked when it added the worktree. */
  added_in: string
}

/** A directory sessions work in or a user added, a git repository once
 * under its main checkout. */
export interface Project {
  id: string
  root: string
  name: string
  /** Every checkout, the main one first; `null` outside git. */
  worktrees: Worktree[] | null
  /** The sessions in none of its checkouts. */
  sessions: ProjectSession[]
  /** The node that listed it, the server's own when absent. */
  node?: NodeId
  /** The spaces it may be used in, its own first. Absent while there is no space besides General, and for a directory of no project. */
  spaces?: SpaceId[]
  /** The ID of the project its folder belongs to, as spaces and memory name it. Comes with `spaces`, except from older machines. */
  project_id?: string
}

export function worktreeName(worktree: Worktree): string {
  return worktree.branch ?? baseName(worktree.root)
}

export interface Place {
  root: string
  label: string
}

/** A directory to work in: a worktree of a repository, or a project outside git. */
export interface Checkout {
  label: string
  group: SessionGroup
  project: Project
}

/** Each repository's worktrees, the main one first, and each project outside git. */
export function checkouts(projects: Project[]): Checkout[] {
  return projects.flatMap((project) =>
    project.worktrees === null
      ? [{ label: project.name, group: projectGroup(project), project }]
      : project.worktrees.map((tree) => ({
          label: `${project.name}${PLACE_SEPARATOR}${worktreeName(tree)}`,
          group: worktreeGroup(tree),
          project,
        }))
  )
}

/** The project or checkout that holds `cwd`, by the longest root that
 * holds it, named by its project and its checkout's branch. */
export function placeOf(cwd: string, projects: Project[]): Place | null {
  let found: Place | null = null
  for (const project of projects) {
    const places = [
      { root: project.root, label: project.name },
      ...(project.worktrees ?? []).map((tree) => ({ root: tree.root, label: `${project.name}${PLACE_SEPARATOR}${worktreeName(tree)}` })),
    ]
    for (const place of places) {
      if (within(place.root, cwd) && place.root.length >= (found?.root.length ?? 0)) found = place
    }
  }
  return found
}

/** Where `cwd` is, as {@link placeOf} names it, else the directory's own name. */
export function placeLabel(cwd: string, projects: Project[]): string {
  return placeOf(cwd, projects)?.label ?? baseName(cwd)
}

/** The project and checkout that hold `directory`, by the longest root that
 * holds it, a checkout's over its project's. A linked worktree outside its
 * main checkout still finds its project. */
export function checkoutAt(directory: string, projects: Project[]): { project: Project; worktree?: Worktree } | undefined {
  let found: { project: Project; worktree?: Worktree; root: string } | undefined
  for (const project of projects) {
    for (const worktree of [undefined, ...(project.worktrees ?? [])]) {
      const root = worktree?.root ?? project.root
      if (within(root, directory) && root.length >= (found?.root.length ?? 0)) found = { project, worktree, root }
    }
  }
  return found
}

/** The roots of a repository's checkouts, or the project's own outside git. */
export function checkoutRoots(project: Project): string[] {
  return project.worktrees?.map((tree) => tree.root) ?? [project.root]
}

/** Whether `cwd` is in the project, in its directory or one of its checkouts. */
export function inProject(project: Project, cwd: string): boolean {
  return [project.root, ...checkoutRoots(project)].some((root) => within(root, cwd))
}

/** Whether `cwd` is in `project` and in none of the other `projects` listed
 * inside it, which a removal of `project` leaves alone. */
export function ownedBy(project: Project, projects: Project[], cwd: string): boolean {
  if (!inProject(project, cwd)) return false
  const own = new Set([project.root, ...checkoutRoots(project)])
  return !projects.some(
    (other) =>
      other.id !== project.id &&
      [other.root, ...checkoutRoots(other)].some((root) => !own.has(root) && inProject(project, root) && within(root, cwd))
  )
}

function projectRow(group: SessionGroup, projects: Project[]): Project | undefined {
  return projects.find((project) => projectGroup(project).sessions === group.sessions)
}

/** The project whose row, or one of whose checkouts' rows, `group` is. */
export function groupProject(group: SessionGroup, projects: Project[]): Project | undefined {
  return projects.find(
    (project) => [projectGroup(project), ...(project.worktrees ?? []).map(worktreeGroup)].some((row) => row.sessions === group.sessions)
  )
}

/** Whether the row `group` lists sessions in `cwd`. A project's row lists
 * those in each of its checkouts too. */
export function groupHolds(group: SessionGroup, cwd: string, projects: Project[]): boolean {
  const project = projectRow(group, projects)
  return project === undefined ? within(group.root, cwd) : inProject(project, cwd)
}

/** The rows of `projects` that hold `cwd`, the checkouts' first, the
 * innermost first. */
export function groupsHolding(cwd: string, projects: Project[]): SessionGroup[] {
  const trees = projects.flatMap((project) => (project.worktrees ?? []).map(worktreeGroup)).filter((row) => within(row.root, cwd))
  const rows = projects.filter((project) => inProject(project, cwd)).map(projectGroup)
  return [...trees.sort((a, b) => b.root.length - a.root.length), ...rows.sort((a, b) => b.root.length - a.root.length)]
}

/** Whether a listed checkout, or a project outside git, holds `cwd`. */
export function covers(projects: Project[], cwd: string): boolean {
  return projects.flatMap(checkoutRoots).some((root) => within(root, cwd))
}

/** Which tabs on `node` showed what its listing `before` held and `after`
 * no longer does: a gone checkout's files, diffs, graph, commits and
 * merges, a gone project's browser, and the chats of the sessions in a gone
 * project, wherever `cwdOf` places them, but not in a project still listed
 * inside it. */
export function goneTabs(
  node: NodeId,
  before: Project[],
  after: Project[],
  cwdOf: (session: string) => string | undefined
): (tab: CenterTab) => boolean {
  const kept = new Set(after.flatMap((project) => [project, ...(project.worktrees ?? [])].map(({ id }) => id)))
  const projects = before.filter((project) => !kept.has(project.id))
  const trees = new Set(before.flatMap((project) => project.worktrees ?? []).map(({ id }) => id).filter((id) => !kept.has(id)))
  return (tab) => {
    if (!("node" in tab) || tab.node !== node) return false
    if (isWorktreeTab(tab)) return trees.has(tab.worktree)
    if (tab.kind === "browser" || tab.kind === "browser-new") return projects.some((project) => project.id === tab.project)
    if (tab.kind !== "chat") return false
    const cwd = cwdOf(tab.session)
    return cwd !== undefined && projects.some((project) => ownedBy(project, after, cwd))
  }
}

const blockerSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("session"), id: z.string(), name: z.string(), state: z.enum(["working", "stopping", "open", "elsewhere"]) }),
  z.object({ kind: z.literal("file"), path: z.string() }),
  z.object({ kind: z.literal("terminal"), id: z.number() }),
])

/** What keeps a removal from going ahead, as a refusal names it. */
export type Blocker = z.infer<typeof blockerSchema>

const blockedSchema = z.object({ blockers: z.array(blockerSchema) })

/** The blockers a refusal names, none for any other error. */
export function blockersOf(error: unknown): Blocker[] {
  if (!(error instanceof Refused)) return []
  return blockedSchema.safeParse(error.details).data?.blockers ?? []
}

const foldersSchema = z.object({
  path: z.string(),
  parent: z.string().nullable(),
  repository: z.boolean(),
  folders: z.array(z.object({ name: z.string(), repository: z.boolean() })),
  truncated: z.boolean(),
  home: z.string().nullish(),
  roots: z.array(z.string()).nullish(),
})

/** One folder of a machine, its subfolders, and where a browser of them starts. */
export type Folders = z.infer<typeof foldersSchema>

const missingSchema = z.object({ missing: z.string() })

/** The folder a refused listing names as not there yet, which may be created, else null. */
export function missingOf(error: unknown): string | null {
  if (!(error instanceof Refused)) return null
  return missingSchema.safeParse(error.details).data?.missing ?? null
}

export interface AddOptions {
  /** Makes the folder a git repository first, unless one holds it. */
  git?: boolean
}

export interface FreshWorktree {
  project: string
  source: string
  expected_branch: string | null
  branch?: string
  base?: string
}

const freshSuggestionSchema = z.object({ branch: z.string() })

export interface ProjectsApi {
  freshWorktree: (request: FreshWorktree) => Promise<Worktree>
  /** A branch name for a fresh worktree of the project, as the node would generate one. */
  suggestWorktreeName: (projectId: string) => Promise<string>
  clone: (request: CloneRequest) => Promise<Project>
  cancelClone: (id: string) => Promise<void>
  list: () => Promise<Project[]>
  add: (path: string, options?: AddOptions) => Promise<Project>
  /** The subfolders of `path`, or of the machine's home or first root when absent. */
  folders: (path: string | undefined, hidden: boolean) => Promise<Folders>
  /** Creates `path` and the folders missing above it, and lists it. */
  createFolder: (path: string) => Promise<Folders>
  /** Hides the project, archives its sessions, and closes its sessions, terminals and browser. */
  remove: (projectId: string) => Promise<void>
  /** A worktree on `branch`, or on a branch named for it when empty. */
  createWorktree: (projectId: string, branch: string, base?: string, upstream?: string) => Promise<Worktree>
  removeWorktree: (worktreeId: string) => Promise<void>
}

const JSON_BODY = { "Content-Type": "application/json" }

/** What `node` listed, naming the node when it is not the server's own. */
export function placed(project: Project, node: NodeId): Project {
  if (node === SELF_NODE) return project
  return { ...project, node, worktrees: project.worktrees?.map((tree) => ({ ...tree, node })) ?? null }
}

/** Reads and changes a node's projects, as the signed-in browser. */
export function projectsApi(fetch: Fetch, storage: TokenStorage, node: NodeId): ProjectsApi {
  const send = signedIn(fetch, storage)
  async function post<T>(path: string, body: object): Promise<T> {
    const response = await send(path, { method: "POST", headers: JSON_BODY, body: JSON.stringify(body) })
    return (await response.json()) as T
  }
  return {
    clone: async request => placed(await post(`${projectsPath(node)}/clone`, request), node),
    cancelClone: async id => { await send(`${projectsPath(node)}/clone/${encodeURIComponent(id)}`, { method: "DELETE" }) },
    list: async () => ((await (await send(projectsPath(node))).json()) as Project[]).map((project) => placed(project, node)),
    add: async (path, options) => placed(await post(projectsPath(node), { path, ...(options?.git ? { git: true } : {}) }), node),
    folders: async (path, hidden) => {
      const query = new URLSearchParams({ ...(path === undefined ? {} : { path }), hidden: String(hidden) })
      return foldersSchema.parse(await (await send(`${foldersPath(node)}?${query}`)).json())
    },
    createFolder: async (path) => foldersSchema.parse(await post(foldersPath(node), { path })),
    remove: async (projectId) => {
      await send(projectPath(projectId, node), { method: "DELETE" })
    },
    freshWorktree: async ({ project, source, expected_branch, branch, base }) => {
      const response = await send(`${projectWorktreesPath(project, node)}/fresh`, {
        method: "POST", headers: JSON_BODY,
        body: JSON.stringify({ source, expected_branch, branch: branch?.trim() || undefined, base: base || undefined }),
      })
      const created = await response.json() as Worktree
      if (response.status !== 201 || !created.root || !created.id || created.main || created.id === source) throw new Error("Unexpected worktree response")
      return node === SELF_NODE ? created : { ...created, node }
    },
    suggestWorktreeName: async projectId =>
      freshSuggestionSchema.parse(await (await send(`${projectWorktreesPath(projectId, node)}/fresh`)).json()).branch,
    createWorktree: async (projectId, branch, base, upstream) => {
      const created = await post<Worktree>(projectWorktreesPath(projectId, node), { branch, ...(base ? { base } : {}), ...(upstream ? { upstream } : {}) })
      return node === SELF_NODE ? created : { ...created, node }
    },
    removeWorktree: async (worktreeId) => {
      await send(worktreePath(worktreeId, node), { method: "DELETE" })
    },
  }
}
