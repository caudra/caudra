import type { StateCreator } from "zustand/vanilla"

import { covers, projectGroup, projectsApi, worktreeGroup, type Project, type SessionGroup, type Worktree } from "@/projects/api"
import type { AppState } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"

/** Where a refusal to add a project shows, beside the rows it would add. */
export const ADDING = "adding"

export interface ProjectsState {
  /** The projects, ordered by root, once listed. */
  projectTree: Project[] | null
  projectsError: string | null
  /** What the server last refused, by the project or worktree ID it
   * answers, or {@link ADDING}. */
  refusals: Record<string, string>
  refreshProjects: () => Promise<void>
  /** Lists the projects again when they are listed and none holds `cwd`,
   * so a session opened in a repository the list has not seen gets its
   * files. */
  refreshProjectsFor: (cwd: string) => Promise<void>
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
    const api = projectsApi(fetch, storage)
    /** Counts the lists asked for, so only the latest one shows. */
    let listing = 0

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
      await get().newSession(group.root)
    }

    return {
      projectTree: null,
      projectsError: null,
      refusals: {},
      refreshProjects,
      refreshProjectsFor: async (cwd) => {
        const listed = get().projectTree
        if (listed !== null && !covers(listed, cwd)) {
          await refreshProjects()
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
