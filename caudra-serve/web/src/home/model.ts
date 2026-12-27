import type { WorktreeRef } from "@/center/model"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { groupHolds, groupProject, PLACE_SEPARATOR, placeLabel, projectGroup, worktreeGroup, worktreeName, type Project, type SessionGroup, type Worktree } from "@/projects/api"
import { worktreeForest, type WorktreeNode } from "@/projects/forest"
import type { ListedSession } from "@/sessions/api"
import { byWorkingOrder, needsUser, ROLL_UP, sessionAttention, type Attention } from "@/sessions/organization"
import { pickedName } from "@/spaces/place"
import { projectInPickedSpace } from "@/spaces/scope"
import { projectsOf, remoteMachines, type AppState, type RecentFile } from "@/store"
import { projectNode } from "@/store/nodes"
import { browsable } from "@/workbench/model"

/** What Home reads of the store. */
export type HomeState = Pick<
  AppState,
  "statuses" | "sessions" | "unseenSessions" | "known" | "listed" | "projectTree" | "nodeProjects" | "group" | "space" | "spaces" | "nodeListing" | "workingOrder"
>

export const RECENT_SESSIONS = 8
const MS_PER_SECOND = 1000

export function homeSessionRows() {
  let shown: HomeState["sessions"] = {}
  return (next: HomeState["sessions"]) => {
    if (next === shown) return shown
    const ids = Object.keys(shown)
    const incoming = Object.keys(next)
    if (ids.length !== incoming.length || ids.some((id, index) => {
      if (id !== incoming[index]) return true
      const a = shown[id]!
      const b = next[id]!
      return a !== b && (a.cwd !== b.cwd || a.title !== b.title || a.node !== b.node || a.asks !== b.asks || a.turn !== b.turn || a.failure !== b.failure)
    })) shown = next
    return shown
  }
}

/** Every machine's listed projects, the server's own first. */
function homeProjects(state: HomeState): Project[] {
  return [SELF_NODE, ...remoteMachines(state).map((machine) => machine.id)].flatMap((node) => projectsOf(state, node) ?? [])
}

/** Whether the picked row lists `session`, as every session is while none is picked. A picked space hides nothing that
 * waits on the user or works, as the names of the spaces tell them apart. */
export function inScope(state: HomeState, session: { node?: NodeId; cwd: string }): boolean {
  const { group } = state
  return group === null || (nodeOf(group) === nodeOf(session) && groupHolds(group, session.cwd, projectsOf(state, nodeOf(group)) ?? []))
}

function updated(session: ListedSession): number {
  const time = session.updatedAt === undefined ? Number.NaN : Date.parse(session.updatedAt)
  return Number.isNaN(time) ? 0 : time
}

const newestFirst = (a: ListedSession, b: ListedSession) => updated(b) - updated(a)

/** The sessions the project listing names, as rows. */
function projectRows(projects: Project[]): ListedSession[] {
  return projects.flatMap((project) =>
    [project, ...(project.worktrees ?? [])].flatMap((owner) =>
      owner.sessions.map((session) => ({
        id: session.id,
        cwd: session.cwd,
        title: session.title || null,
        name: session.title || session.id,
        updatedAt: new Date(session.updated_at * MS_PER_SECOND).toISOString(),
        space: session.space,
        ...(project.node === undefined ? {} : { node: project.node }),
      }))
    )
  )
}

/** Every session the page knows a row of, a list's row over the project listing's. The project tells which space its
 * sessions work in now, while the row of an older list can name the one they were in before it moved. */
function sessionIndex(state: HomeState): Map<string, ListedSession> {
  const projects = new Map(projectRows(homeProjects(state)).map((row) => [row.id, row]))
  const index = new Map(projects)
  for (const row of [...Object.values(state.known), ...(state.listed ?? [])]) {
    const inProject = projects.get(row.id)
    index.set(row.id, inProject && projectNode(state, nodeOf(row)) === nodeOf(inProject) ? { ...row, space: inProject.space } : row)
  }
  return index
}

/** The open chat of `id` as a row, while it knows its directory. */
function openRow(state: HomeState, id: string): ListedSession | undefined {
  const session = Object.hasOwn(state.sessions, id) ? state.sessions[id]! : undefined
  if (session?.cwd == null) return undefined
  return { id, cwd: session.cwd, title: session.title, name: session.title ?? id, node: session.node }
}

export interface HomeSessions {
  /** Waiting on a permission, a question, or after a failure, the most pressing first. */
  needs: ListedSession[]
  /** The latest to start working first. */
  working: ListedSession[]
  /** The newest of the rest. */
  recent: ListedSession[]
  /** Sessions that need the user or work, whose rows no list showed yet. */
  unknown: string[]
}

/** The sessions Home shows, in the picked row's scope. A picked space decides over the newest alone, which the list of
 * its sessions names. */
export function homeSessions(state: HomeState, limit = RECENT_SESSIONS): HomeSessions {
  const index = sessionIndex(state)
  const pressing: { row: ListedSession; pill: Attention }[] = []
  const working: ListedSession[] = []
  const unknown: string[] = []
  for (const id of new Set([...Object.keys(state.statuses), ...Object.keys(state.sessions)])) {
    const pill = sessionAttention(state, id)
    if (pill === null || !(needsUser(pill) || pill === "working")) continue
    const row = index.get(id) ?? openRow(state, id)
    if (row === undefined) unknown.push(id)
    else if (row.archivedAt == null && inScope(state, row)) {
      if (pill === "working") working.push(row)
      else pressing.push({ row, pill })
    }
  }
  const needs = pressing.sort((a, b) => ROLL_UP.indexOf(a.pill) - ROLL_UP.indexOf(b.pill) || newestFirst(a.row, b.row)).map(({ row }) => row)
  const shown = new Set([...needs, ...working].map((row) => row.id))
  const candidates = state.group === null && state.space === null ? [...index.values()] : (state.listed ?? [])
  const recent = candidates.filter((row) => !shown.has(row.id) && row.archivedAt == null && inScope(state, row)).sort(newestFirst).slice(0, limit)
  return { needs, working: byWorkingOrder(working, state.workingOrder), recent, unknown }
}

/** A checkout of a repository, or a project outside git, to work in. */
export interface HomePlace {
  key: string
  label: string
  group: SessionGroup
  project: Project
  /** Null outside git. */
  worktree: Worktree | null
  /** When a session there last changed, in Unix seconds. */
  updated: number
  /** How many linked worktrees it sits under, as a session working in each added the next. */
  depth: number
}

/** A place and the places under it, with when a session in any of them last changed. */
interface PlaceTree {
  place: HomePlace
  children: PlaceTree[]
  updated: number
}

function lastActive(owner: { sessions: Project["sessions"] }): number {
  return Math.max(0, ...owner.sessions.map((session) => session.updated_at))
}

const at = (row: SessionGroup) => `${nodeOf(row)}/${row.root}`

function worktreePlace(project: Project, worktree: Worktree): HomePlace {
  const row = worktreeGroup(worktree)
  return { key: at(row), label: `${project.name}${PLACE_SEPARATOR}${worktreeName(worktree)}`, group: row, project, worktree, updated: lastActive(worktree), depth: 0 }
}

function placeTree(project: Project, node: WorktreeNode): PlaceTree {
  const place = worktreePlace(project, node.worktree)
  const children = node.children.map((child) => placeTree(project, child))
  return { place, children, updated: Math.max(place.updated, ...children.map((child) => child.updated)) }
}

/** `trees`, the most recently worked in first, each followed by the places under it. */
function flatten(trees: PlaceTree[], depth: number): HomePlace[] {
  return trees.sort((a, b) => b.updated - a.updated).flatMap((tree) => [{ ...tree.place, depth }, ...flatten(tree.children, depth + 1)])
}

/** The checkouts in the scope of the picked row or space, the most recently worked in
 * first, each followed by the linked worktrees sessions working in it added. */
export function homePlaces(state: HomeState): HomePlace[] {
  const { group } = state
  const projects = homeProjects(state).filter((project) => group === null ? projectInPickedSpace(state, project) : nodeOf(project) === nodeOf(group) && groupProject(group, [project]) !== undefined)
  const alone = (place: HomePlace): PlaceTree => ({ place, children: [], updated: place.updated })
  const trees = projects.flatMap((project): PlaceTree[] => {
    if (project.worktrees === null) {
      const row = projectGroup(project)
      return [alone({ key: at(row), label: project.name, group: row, project, worktree: null, updated: lastActive(project), depth: 0 })]
    }
    const main = project.worktrees.filter((worktree) => worktree.main).map((worktree) => alone(worktreePlace(project, worktree)))
    return [...main, ...worktreeForest(project).map((node) => placeTree(project, node))]
  })
  const places = flatten(trees, 0)
  const picked = group === null ? undefined : places.find((place) => place.worktree !== null && place.group.sessions === group.sessions)
  return picked === undefined ? places : [{ ...picked, depth: 0 }]
}

/** The one git checkout `places` hold, when they hold one and nothing else. */
export function soleCheckout(places: HomePlace[]): { place: HomePlace; worktree: Worktree; ref: WorktreeRef } | null {
  const [place, ...rest] = places
  if (place === undefined || rest.length > 0 || place.worktree === null) return null
  return { place, worktree: place.worktree, ref: { node: nodeOf(place.group), worktree: place.worktree.id } }
}

/** A recent file in the scope of the picked row or space, and the place that holds it. */
export interface HomeFile {
  file: RecentFile
  place: string
}

/** The files this browser opened last in the scope of the picked row or space, newest first, at most `limit`. */
export function homeFiles(state: HomeState, files: RecentFile[], limit: number): HomeFile[] {
  const found: HomeFile[] = []
  for (const file of files) {
    if (found.length === limit) break
    const project = projectsOf(state, file.node)?.find((listed) => browsable(listed).some((tree) => tree.id === file.worktree))
    const tree = project && browsable(project).find((listed) => listed.id === file.worktree)
    if (project === undefined || tree === undefined || !inScope(state, { node: file.node, cwd: tree.root }) || !projectInPickedSpace(state, project)) continue
    found.push({ file, place: project.worktrees === null ? project.name : `${project.name}${PLACE_SEPARATOR}${worktreeName(tree)}` })
  }
  return found
}

/** What Home calls the picked row or space, or null while none is picked. */
export function scopeName(state: HomeState): string | null {
  return state.group === null ? pickedName(state) : placeLabel(state.group.root, projectsOf(state, nodeOf(state.group)) ?? [])
}

/** The name of project `id` on `node`, or the id until listed. */
export function projectName(state: Pick<AppState, "projectTree" | "nodeProjects">, node: NodeId, id: string): string {
  return projectsOf(state, node)?.find((project) => project.id === id)?.name ?? id
}
