import type { StateCreator } from "zustand/vanilla"

import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { covers, projectGroup, projectsApi, worktreeGroup, type Project, type SessionGroup, type Worktree } from "@/projects/api"
import type { AppState } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"

/** Where a refusal to add a project shows, beside the rows it would add. */
export const ADDING = "adding"

/** The projects of `node`, once listed. */
export function projectsOf(state: Pick<ProjectsState, "projectTree" | "nodeProjects">, node: NodeId): Project[] | null {
  return node === SELF_NODE ? state.projectTree : (state.nodeProjects[node] ?? null)
}

export interface ProjectsState {
  /** The projects of the server's own node, which the sidebar lists,
   * ordered by root, once listed. */
  projectTree: Project[] | null
  /** The projects of each linked node a shown session is on, once listed. */
  nodeProjects: Record<NodeId, Project[]>
  projectsError: string | null
  /** What the server last refused, by the project or worktree ID it
   * answers, or {@link ADDING}. */
  refusals: Record<string, string>
  refreshProjects: () => Promise<void>
  /** Lists the projects of `node`, the server's own unless given, again
   * when they are listed and none holds `cwd`, so a session opened in a
   * repository the list has not seen gets its files. A linked node's are
   * listed the first time too. */
  refreshProjectsFor: (cwd: string, node?: NodeId) => Promise<void>
  /** Lists the project `path` is in from now on and picks it. False when
   * the server refused, which `refusals` then names. */
  addProject: (path: string) => Promise<boolean>
  /** Creates a worktree of the project on `branch`, named for it when
   * empty, picks it, and opens a chat there. */
  createWorktree: (projectId: string, branch: string) => Promise<boolean>
  /** Removes a worktree, keeping its branch; its sessions move to the main
   * checkout. */
  removeWorktree: (worktree: Worktree) => Promise<boolean>
  dismissRefusal: (row: string) => void
  /** Picks `group` and opens a new chat at its root. */
  chatIn: (group: SessionGroup) => Promise<void>
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

export function createProjectsSlice(
  fetch: Fetch,
  storage: TokenStorage
): StateCreator<AppState, [], [], ProjectsState> {
  return (set, get) => {
    const api = projectsApi(fetch, storage, SELF_NODE)
    /** Counts the lists asked for, so only the latest one shows. */
    let listing = 0

    /** A linked node's projects, which panels of its sessions read. A
     * failure leaves what was listed, as the node may be offline. */
    async function refreshNodeProjects(node: NodeId) {
      try {
        const listed = await projectsApi(fetch, storage, node).list()
        set({ nodeProjects: { ...get().nodeProjects, [node]: listed } })
      } catch (error) {
        console.debug("Caudra did not list a node's projects", node, error)
      }
    }

    async function refreshProjects() {
      const attempt = ++listing
      try {
        const projectTree = await api.list()
        if (attempt === listing) {
          set({ projectTree, projectsError: null })
        }
      } catch (error) {
        if (attempt === listing) {
          set({ projectsError: message(error) })
        }
      }
    }

    function refuse(row: string, error: unknown): false {
      set({ refusals: { ...get().refusals, [row]: message(error) } })
      return false
    }

    function dismissRefusal(row: string) {
      const { [row]: _dismissed, ...refusals } = get().refusals
      set({ refusals })
    }

    async function chatIn(group: SessionGroup) {
      get().pickProject(group)
      await get().newSession(group.root, undefined, nodeOf(group))
    }

    return {
      projectTree: null,
      nodeProjects: {},
      projectsError: null,
      refusals: {},
      refreshProjects,
      refreshProjectsFor: async (cwd, node = SELF_NODE) => {
        const listed = projectsOf(get(), node)
        if (node !== SELF_NODE && listed === null) {
          await refreshNodeProjects(node)
        } else if (listed !== null && !covers(listed, cwd)) {
          await (node === SELF_NODE ? refreshProjects() : refreshNodeProjects(node))
        }
      },
      dismissRefusal,
      chatIn,
      addProject: async (path) => {
        dismissRefusal(ADDING)
        try {
          const added = await api.add(path)
          get().pickProject(projectGroup(added))
        } catch (error) {
          return refuse(ADDING, error)
        }
        await refreshProjects()
        return true
      },
      createWorktree: async (projectId, branch) => {
        dismissRefusal(projectId)
        let created: Worktree
        try {
          created = await api.createWorktree(projectId, branch.trim())
        } catch (error) {
          return refuse(projectId, error)
        }
        await refreshProjects()
        await chatIn(worktreeGroup(created))
        return true
      },
      removeWorktree: async (worktree) => {
        dismissRefusal(worktree.id)
        try {
          await api.removeWorktree(worktree.id)
        } catch (error) {
          return refuse(worktree.id, error)
        }
        if (get().group?.root === worktree.root) {
          get().pickProject(null)
        } else {
          void get().refreshSessions()
        }
        await refreshProjects()
        return true
      },
    }
  }
}
