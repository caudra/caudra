import { signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"
import { nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"
import { baseName } from "@/lib/paths"
import { instancePath } from "@/nodes/routing"

export const PLACE_SEPARATOR = " · "
export const NO_PROJECTS = "No projects yet."
export type CloneRequest = { id: string; https_url: string; ssh_url: string | null; parent: string; name?: string }

export function projectsPath(node?: NodeId): string {
  return `${nodePrefix(node)}/projects`
}

export function projectWorktreesPath(projectId: string, node?: NodeId): string {
  return `${projectsPath(node)}/${encodeURIComponent(projectId)}/worktrees`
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
  instance?: string
}

export function projectGroup(project: Project): SessionGroup {
  const sessions = `${projectsPath(project.node)}/${encodeURIComponent(project.id)}/sessions`
  return { root: project.root, sessions, ...(project.node ? { node: project.node, instance: project.instance } : {}) }
}

export function worktreeGroup(worktree: Worktree): SessionGroup {
  const sessions = `${worktreePath(worktree.id, worktree.node)}/sessions`
  return { root: worktree.root, sessions, ...(worktree.node ? { node: worktree.node, instance: worktree.instance } : {}) }
}

export interface ProjectSession {
  id: string
  title: string
  cwd: string
  updated_at: number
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
  instance?: string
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
  instance?: string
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
      const holds = cwd === place.root || cwd.startsWith(`${place.root}/`)
      if (holds && place.root.length >= (found?.root.length ?? 0)) found = place
    }
  }
  return found
}

/** Where `cwd` is, as {@link placeOf} names it, else the directory's own name. */
export function placeLabel(cwd: string, projects: Project[]): string {
  return placeOf(cwd, projects)?.label ?? baseName(cwd)
}

/** Whether a listed checkout, or a project outside git, holds `cwd`. */
export function covers(projects: Project[], cwd: string): boolean {
  return projects
    .flatMap((project) => project.worktrees?.map((tree) => tree.root) ?? [project.root])
    .some((root) => cwd === root || cwd.startsWith(`${root}/`))
}

export interface ProjectsApi {
  clone: (request: CloneRequest) => Promise<Project>
  cancelClone: (id: string) => Promise<void>
  list: () => Promise<Project[]>
  add: (path: string) => Promise<Project>
  /** A worktree on `branch`, or on a branch named for it when empty. */
  createWorktree: (projectId: string, branch: string, base?: string, upstream?: string) => Promise<Worktree>
  removeWorktree: (worktreeId: string) => Promise<void>
}

const JSON_BODY = { "Content-Type": "application/json" }

/** What `node` listed, naming the node when it is not the server's own. */
export function placed(project: Project, node: NodeId, instance?: string): Project {
  if (node === SELF_NODE) return project
  return { ...project, node, instance, worktrees: project.worktrees?.map((tree) => ({ ...tree, node, instance })) ?? null }
}

/** Reads and changes a node's projects, as the signed-in browser. */
export function projectsApi(fetch: Fetch, storage: TokenStorage, node: NodeId, instance?: string): ProjectsApi {
  const signed = signedIn(fetch, storage)
  const send = (path: string, init?: RequestInit) => signed(instancePath(path, instance), init)
  async function post<T>(path: string, body: object): Promise<T> {
    const response = await send(path, { method: "POST", headers: JSON_BODY, body: JSON.stringify(body) })
    return (await response.json()) as T
  }
  return {
    clone: async request => placed(await post(`${projectsPath(node)}/clone`, request), node, instance),
    cancelClone: async id => { await send(`${projectsPath(node)}/clone/${encodeURIComponent(id)}`, { method: "DELETE" }) },
    list: async () => ((await (await send(projectsPath(node))).json()) as Project[]).map((project) => placed(project, node, instance)),
    add: async (path) => placed(await post(projectsPath(node), { path }), node, instance),
    createWorktree: async (projectId, branch, base, upstream) => {
      const created = await post<Worktree>(projectWorktreesPath(projectId, node), { branch, ...(base ? { base } : {}), ...(upstream ? { upstream } : {}) })
      return node === SELF_NODE ? created : { ...created, node, instance }
    },
    removeWorktree: async (worktreeId) => {
      await send(worktreePath(worktreeId, node), { method: "DELETE" })
    },
  }
}
