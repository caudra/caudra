import type { StateCreator } from "zustand/vanilla"

import { scopeKey } from "@/center/model"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { shared } from "@/lib/share"
import { instanceKey, selectTarget } from "@/nodes/routing"
import { blockersOf, covers, goneTabs, groupHolds, groupProject, ownedBy, placed, projectGroup, projectsApi, worktreeGroup, type Blocker, type CloneRequest, type Folders, type Project, type SessionGroup, type Worktree } from "@/projects/api"
import { linkedMachines, remoteMachines, type AppState } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"

/** Where a refusal to add a project shows, beside the rows it would add. */
export const ADDING = "adding"
export type CloneJob = { request: CloneRequest; node: NodeId; instance?: string; running: boolean; error: string | null }

/** The projects of `node`, once listed. */
export function projectsOf(state: Pick<ProjectsState, "projectTree" | "nodeProjects">, node: NodeId): Project[] | null {
  return node === SELF_NODE ? state.projectTree : (state.nodeProjects[node] ?? null)
}

/** The instance that listed project `project` on `node`, which serves its
 * browser: none on the server's own node or while the project is unlisted. */
export function projectInstance(state: Pick<ProjectsState, "projectTree" | "nodeProjects">, node: NodeId, project: string): string | undefined {
  return projectsOf(state, node)?.find((listed) => listed.id === project)?.instance
}

/** Every machine's listed projects, the server's own first. */
export function everyProject(state: AppState): Project[] {
  return [SELF_NODE, ...remoteMachines(state).map((machine) => machine.id)].flatMap((node) => projectsOf(state, node) ?? [])
}

/** Where `refusals` keeps what `node` refused for `row`: under the row
 * itself on the server's own node, so rows of two nodes never share one. */
export function refusalRow(row: string, node: NodeId = SELF_NODE, instance?: string): string {
  return node === SELF_NODE ? row : `${instanceKey(node, instance)}/${row}`
}

/** Whether the picked row lists sessions in `cwd` on `node`, as every
 * place is while none is picked. */
export function scopeHolds(state: AppState, node: NodeId, cwd: string): boolean {
  const { group } = state
  return group === null || (nodeOf(group) === node && groupHolds(group, cwd, projectsOf(state, node) ?? []))
}

/** Whether the picked row is project `project` on `node` or one of its
 * checkouts, as every project is while none is picked. */
export function scopeHasProject(state: AppState, node: NodeId, project: string): boolean {
  const { group } = state
  return group === null || (nodeOf(group) === node && groupProject(group, projectsOf(state, node) ?? [])?.id === project)
}

export interface ProjectsState {
  clones: Record<string, CloneJob>
  cloneProject: (request: CloneRequest, node?: NodeId, instance?: string) => Promise<void>
  cancelClone: (id: string) => Promise<void>
  dismissClone: (id: string) => void
  /** The projects of the server's own node, ordered by root, once listed. */
  projectTree: Project[] | null
  /** The projects of each linked node the page listed. */
  nodeProjects: Record<NodeId, Project[]>
  projectsError: string | null
  /** What a node last refused, by {@link refusalRow} of the project or
   * worktree ID it answers, or of {@link ADDING}. */
  refusals: Record<string, string>
  /** What blocked each refusal in `refusals` that names its blockers. */
  refusalBlockers: Record<string, Blocker[]>
  /** Lists the projects of the server's own node and of every linked machine. */
  refreshProjects: () => Promise<void>
  /** Shows the projects the event stream told `node` lists. */
  hearProjects: (node: NodeId, tree: Project[]) => void
  /** Lists the projects of a linked `node` again when none holds `cwd`, so
   * a session opened in a repository the list has not seen gets its files,
   * or when they were never listed. The event stream keeps the server's
   * own node's projects current. */
  refreshProjectsFor: (cwd: string, node?: NodeId) => Promise<void>
  /** Lists the project `path` is in on `node` from now on and picks it.
   * False when the node refused, which `refusals` then names. */
  addProject: (path: string, node?: NodeId, instance?: string) => Promise<boolean>
  /** The subfolders of `path` on `node`, or of where its folders start when absent. */
  listFolders: (path: string | undefined, hidden: boolean, node?: NodeId) => Promise<Folders>
  /** Creates a worktree of the project on `branch`, named for it when
   * empty, picks it, and opens a chat there. */
  createWorktree: (projectId: string, branch: string, node?: NodeId, instance?: string, options?: { base?: string; upstream?: string }) => Promise<boolean>
  /** Removes a worktree, keeping its branch; its sessions move to the main
   * checkout. */
  removeWorktree: (worktree: Worktree) => Promise<boolean>
  /** Hides the project until it is used again, archiving its sessions and
   * closing its sessions, terminals and browser. False when the node
   * refused, which `refusals` then names. */
  removeProject: (project: Project) => Promise<boolean>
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

    function cwdOf(session: string): string | undefined {
      const { known, sessions } = get()
      if (Object.hasOwn(known, session)) return known[session]!.cwd
      return (Object.hasOwn(sessions, session) && sessions[session]!.cwd) || undefined
    }

    /** Shows what `node` lists now, closing the tabs of what it no longer
     * lists. A linked process that went away keeps its tabs, as it may come
     * back. */
    function showListed(node: NodeId, reply: Project[]) {
      const instances = linkedMachines(get()).find((machine) => machine.id === node)?.instances ?? []
      const previous = projectsOf(get(), node)
      const before = previous?.filter((project) => node === SELF_NODE || instances.some(({ instance }) => instance === project.instance))
      const tree = shared(previous, reply)
      if (node === SELF_NODE) {
        if (tree !== previous || get().projectsError !== null) set({ projectTree: tree, projectsError: null })
      } else if (tree !== previous) set({ nodeProjects: { ...get().nodeProjects, [node]: tree } })
      if (before !== undefined) get().reconcileCenterTabs(goneTabs(node, before, tree, cwdOf), [])
      const listed = new Set(tree.flatMap((project) => [projectGroup(project), ...(project.worktrees ?? []).map(worktreeGroup)]).map(scopeKey))
      get().dropScopes((scope) => nodeOf(scope) === node && (node === SELF_NODE || instances.some(({ instance }) => instance === scope.instance)) && !listed.has(scopeKey(scope)))
      get().projectsListed(node)
    }

    /** A linked node's projects. A failure leaves what was listed, as the
     * node may be offline. */
    async function refreshNodeProjects(node: NodeId) {
      try {
        const machine = linkedMachines(get()).find((machine) => machine.id === node)
        if (!machine) return
        const listed = await Promise.all(machine.instances.map(({ instance }) => projectsApi(fetch, storage, node, instance).list()))
        showListed(node, listed.flat())
      } catch (error) {
        console.debug("Caudra did not list a node's projects", node, error)
      }
    }

    async function refreshOwnProjects() {
      const attempt = ++listing
      try {
        const projectTree = await api.list()
        if (attempt === listing) showListed(SELF_NODE, projectTree)
      } catch (error) {
        if (attempt === listing) {
          set({ projectsError: message(error) })
        }
      }
    }

    async function refreshProjects() {
      await Promise.all([refreshOwnProjects(), ...linkedMachines(get()).map((node) => refreshNodeProjects(node.id))])
    }

    function refreshProjectsOf(node: NodeId) {
      return node === SELF_NODE ? refreshOwnProjects() : refreshNodeProjects(node)
    }

    function refuse(row: string, error: unknown): false {
      set({
        refusals: { ...get().refusals, [row]: message(error) },
        refusalBlockers: { ...get().refusalBlockers, [row]: blockersOf(error) },
      })
      return false
    }

    function dismissRefusal(row: string) {
      const { [row]: _dismissed, ...refusals } = get().refusals
      const { [row]: _blockers, ...refusalBlockers } = get().refusalBlockers
      set({ refusals, refusalBlockers })
    }

    async function chatIn(group: SessionGroup) {
      get().pickProject(group)
      await get().newSession(group.root, undefined, nodeOf(group), group.instance)
    }

    return {
      clones: {},
      cloneProject: async (request, node = SELF_NODE, instance) => {
        if (get().clones[request.id]?.running) return
        let job: CloneJob = { request, node, instance, running: true, error: null }
        set({ clones: { ...get().clones, [request.id]: job } })
        try {
          const target = selectTarget(get(), node, { instance, cwd: request.parent, http: true })
          job = { ...job, instance: target.instance }
          set({ clones: { ...get().clones, [request.id]: job } })
          const added = await projectsApi(fetch, storage, node, target.instance).clone(request)
          get().pickProject(projectGroup(added))
          await refreshProjectsOf(node)
          set({ clones: { ...get().clones, [request.id]: { ...job, running: false } } })
          get().dismissClone(request.id)
        } catch (error) {
          set({ clones: { ...get().clones, [request.id]: { ...job, running: false, error: message(error) } } })
        }
      },
      cancelClone: async id => {
        const job = get().clones[id]
        if (!job?.running) return
        try { await projectsApi(fetch, storage, job.node, job.instance).cancelClone(id) }
        catch (error) { if (get().clones[id]) set({ clones: { ...get().clones, [id]: { ...get().clones[id]!, error: message(error) } } }) }
      },
      dismissClone: id => {
        if (get().clones[id]?.running) return
        const { [id]: _dismissed, ...clones } = get().clones
        set({ clones })
      },
      projectTree: null,
      nodeProjects: {},
      projectsError: null,
      refusals: {},
      refusalBlockers: {},
      refreshProjects,
      hearProjects: (node, tree) => {
        if (node === SELF_NODE) listing++
        showListed(node, node === SELF_NODE ? tree : tree.map((project) => placed(project, node, project.instance)))
      },
      refreshProjectsFor: async (cwd, node = SELF_NODE) => {
        if (node === SELF_NODE) return
        const listed = projectsOf(get(), node)
        if (listed === null || !covers(listed, cwd)) {
          await refreshNodeProjects(node)
        }
      },
      dismissRefusal,
      chatIn,
      addProject: async (path, node = SELF_NODE, instance) => {
        const row = refusalRow(ADDING, node, instance)
        dismissRefusal(row)
        try {
          const target = selectTarget(get(), node, { instance, cwd: path, http: true })
          const added = await projectsApi(fetch, storage, node, target.instance).add(path)
          get().pickProject(projectGroup(added))
        } catch (error) {
          return refuse(row, error)
        }
        await refreshProjectsOf(node)
        return true
      },
      listFolders: async (path, hidden, node = SELF_NODE) => {
        const target = selectTarget(get(), node, { ...(path === undefined ? {} : { cwd: path }), http: true })
        return projectsApi(fetch, storage, node, target.instance).folders(path, hidden)
      },
      createWorktree: async (projectId, branch, node = SELF_NODE, instance, options) => {
        const row = refusalRow(projectId, node, instance)
        dismissRefusal(row)
        let created: Worktree
        try {
          const target = selectTarget(get(), node, { instance })
          created = await projectsApi(fetch, storage, node, target.instance).createWorktree(projectId, branch.trim(), options?.base, options?.upstream)
        } catch (error) {
          return refuse(row, error)
        }
        await refreshProjectsOf(node)
        await chatIn(worktreeGroup(created))
        return true
      },
      removeWorktree: async (worktree) => {
        const node = nodeOf(worktree)
        const row = refusalRow(worktree.id, node, worktree.instance)
        dismissRefusal(row)
        try {
          await projectsApi(fetch, storage, node, worktree.instance).removeWorktree(worktree.id)
        } catch (error) {
          return refuse(row, error)
        }
        if (get().group?.root === worktree.root) {
          get().pickProject(null)
        }
        await refreshProjectsOf(node)
        return true
      },
      removeProject: async (project) => {
        const node = nodeOf(project)
        const row = refusalRow(project.id, node, project.instance)
        dismissRefusal(row)
        try {
          await projectsApi(fetch, storage, node, project.instance).remove(project.id)
        } catch (error) {
          return refuse(row, error)
        }
        const { group } = get()
        if (group !== null && nodeOf(group) === node && group.instance === project.instance && ownedBy(project, projectsOf(get(), node) ?? [], group.root)) {
          get().pickProject(null)
        }
        await refreshProjectsOf(node)
        return true
      },
    }
  }
}
