import { signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"
import { SELF_PREFIX } from "@/lib/node"

export const PROJECTS_PATH = `${SELF_PREFIX}/projects`

export function projectWorktreesPath(projectId: string): string {
  return `${PROJECTS_PATH}/${encodeURIComponent(projectId)}/worktrees`
}

export function worktreePath(worktreeId: string): string {
  return `${SELF_PREFIX}/worktrees/${encodeURIComponent(worktreeId)}`
}

/** A project's or a worktree's row: its root, and where the server lists
 * every session grouped under it, in any directory below the root. */
export interface SessionGroup {
  root: string
  sessions: string
}

export function projectGroup(project: Project): SessionGroup {
  return { root: project.root, sessions: `${PROJECTS_PATH}/${encodeURIComponent(project.id)}/sessions` }
}

export function worktreeGroup(worktree: Worktree): SessionGroup {
  return { root: worktree.root, sessions: `${worktreePath(worktree.id)}/sessions` }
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
  /** The main checkout, which is never removed. */
  main: boolean
  sessions: ProjectSession[]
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
}

/** Whether a listed checkout, or a project outside git, holds `cwd`. */
export function covers(projects: Project[], cwd: string): boolean {
  return projects
    .flatMap((project) => project.worktrees?.map((tree) => tree.root) ?? [project.root])
    .some((root) => cwd === root || cwd.startsWith(`${root}/`))
}

export interface ProjectsApi {
  list: () => Promise<Project[]>
  add: (path: string) => Promise<Project>
  /** A worktree on `branch`, or on a branch named for it when empty. */
  createWorktree: (projectId: string, branch: string, base?: string) => Promise<Worktree>
  removeWorktree: (worktreeId: string) => Promise<void>
}

const JSON_BODY = { "Content-Type": "application/json" }

/** Reads and changes the projects, as the signed-in browser. */
export function projectsApi(fetch: Fetch, storage: TokenStorage): ProjectsApi {
  const send = signedIn(fetch, storage)
  async function post<T>(path: string, body: object): Promise<T> {
    const response = await send(path, { method: "POST", headers: JSON_BODY, body: JSON.stringify(body) })
    return (await response.json()) as T
  }
  return {
    list: async () => (await (await send(PROJECTS_PATH)).json()) as Project[],
    add: (path) => post(PROJECTS_PATH, { path }),
    createWorktree: (projectId, branch, base) => post(projectWorktreesPath(projectId), { branch, ...(base ? { base } : {}) }),
    removeWorktree: async (worktreeId) => {
      await send(worktreePath(worktreeId), { method: "DELETE" })
    },
  }
}
