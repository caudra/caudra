import type { AppSessionUser } from "@/apps/api"
import { worktreeFileMention, worktreePathIn, type Attachment, type Context } from "@/composer/draft"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { within } from "@/lib/paths"
import { checkoutAt, inProject, placeLabel, type Project, type ProjectSession } from "@/projects/api"
import type { ListedSession, SessionMatch } from "@/sessions/api"
import { needsUser, sessionAttention } from "@/sessions/organization"
import { sourceKey, type Source, type WorktreeFile } from "@/sessions/source"
import { changedAt, TRIAGE_LABELS } from "@/sessions/triage"
import { visitScore, type Visits } from "@/sessions/visits"
import type { AppState } from "@/store"
import { machineLabel, nodeOffline, projectNode, remoteMachines } from "@/store/nodes"
import { projectsOf } from "@/store/projects"
import type { ProjectChoice, TargetRef } from "@/store/send-targets"

export const UNTITLED = "Untitled session"
export const NEW_SESSION = "New session"
/** How many of the sessions that suit the source lead the list. */
export const MAX_SUGGESTED = 5
/** How many sessions that rest list before a search finds older ones. */
export const MAX_FINISHED = 20
export const CHOSEN_BEFORE = "Chosen before"
export const OPEN_NOW = "Open now"
export const SAME_WORKTREE = "Same worktree"
export const SAME_PROJECT = "Same project"
export const RAN_THIS_APP = "Ran this app"
export const CHECKED_OUT_THIS_APP = "Checked out this app"
export const PUBLISHED_THIS_APP = "Published this app"
export const MADE_THIS = "Made this"
export const SEARCH_SESSIONS = "Search sessions"
export const SEARCHING = "Searching…"
export const INDEXING = "Still indexing older sessions…"
export const NO_MATCHES = "No sessions match."

export type TargetGroup = "suggested" | "needs" | "working" | "finished" | "older" | "archived"
export const TARGET_GROUPS: readonly TargetGroup[] = ["suggested", "needs", "working", "finished", "older", "archived"]
export const GROUP_LABELS: Record<TargetGroup, string> = {
  suggested: "Suggested",
  needs: TRIAGE_LABELS.needs,
  working: TRIAGE_LABELS.working,
  finished: "Finished",
  older: "Older",
  archived: "Archived",
}

/** A session a source can add to, the group the picker lists it under, and why it suits the source. */
export interface Candidate {
  id: string
  title: string
  node: NodeId
  instance?: string
  cwd: string
  group: TargetGroup
  reasons: string[]
}

/** A session the source names itself, such as the one that drives a browser tab, and why. */
export interface Linked {
  id: string
  reason: string
  /** When the session last used the source, unix milliseconds. Such a session ranks ahead of the
   * open one, the latest first. */
  usedAt?: number
}

/** What ranks the sessions beside the store: the session the address shows, the sessions this
 * browser opened, and the ones the source names. */
export interface Signals {
  routed: string | null
  visits: Visits
  linked: readonly Linked[]
  now: number
  /** A session left out, such as the one a quote comes from. */
  except?: string
  /** What the source adds names files of its worktree, so only a session working where they are
   * can take it. */
  mentions?: boolean
}

/** What of the store ranks the sessions for a source, so a control ranks them again only once
 * this changes: the session the source chose before, and for an app the sessions that used it. */
export type RankState = Pick<
  AppState,
  "listed" | "known" | "archived" | "sessions" | "statuses" | "unseenSessions" | "projectTree" | "nodeProjects" | "nodeListing" | "targetSessions"
> & { remembered: string | null; users: readonly AppSessionUser[] }

/** The sessions a source can add to, and the one it adds to in one click: null when none suits
 * it, or while the one it chose before is out of reach, which `lost` names when the page knows it. */
export interface Ranked {
  candidates: Candidate[]
  target: Candidate | null
  lost: TargetRef | null
}

/** Where a new session for a source starts. */
export interface SessionPlace extends ProjectChoice {
  name: string
}

/** What goes to a session, and what the toast calls it when not its own name. */
export type Payload = ({ attachments: Attachment[] } | { context: Context }) & { label?: string }
export type Made = Payload | { refused: string }
/** What goes to `target`, or why it cannot take it. */
export type Build = (target: Candidate, state: AppState) => Made
/** A {@link Build} that may take a while, such as one that draws a picture first, and that makes
 * null when it already showed why it made nothing. */
export type Prepare = (target: Candidate, state: AppState) => Made | null | Promise<Made | null>
export type Sent = { sent: true; title: string; label: string } | { sent: false; refused: string | null }

/** How far ahead of what the source does not name a session ranks. */
const TIER = { none: 0, linked: 1, routed: 2, used: 3, remembered: 4 } as const
const USED_VIA: Record<AppSessionUser["via"], string> = { run: RAN_THIS_APP, checkout: CHECKED_OUT_THIS_APP, publish: PUBLISHED_THIS_APP }

function attachmentsLabel(attachments: Attachment[]): string {
  return attachments.length === 1 ? attachments[0]!.name : `${attachments.length} files`
}

export function payloadLabel(payload: Payload): string {
  return payload.label ?? ("context" in payload ? payload.context.label : attachmentsLabel(payload.attachments))
}

export function outsideFiles(title: string, count: number): string {
  return `${title} works in another folder, so it cannot open ${count === 1 ? "this file" : "these files"}.`
}

export function noLongerAvailable(title: string): string {
  return `${title} is no longer available. Pick another session.`
}

/** Whether a session working in `cwd` on `node` can name `path`, a file of the worktree at
 * `source.root`: it works in that worktree, on the same machine. */
function canMention(state: Pick<AppState, "nodeListing">, source: WorktreeFile, node: NodeId, cwd: string, path = source.path): boolean {
  return projectNode(state, node) === projectNode(state, source.node) && worktreePathIn(cwd, source.root, path) !== null
}

/** Mentions of `paths`, files of the worktree at `source.root`, for a session that works in that
 * worktree on the same machine. Any other refuses them. */
export function fileMentions(source: WorktreeFile, paths: readonly string[]): Build {
  return (target, state) => {
    if (!paths.every((path) => canMention(state, source, target.node, target.cwd, path))) return { refused: outsideFiles(target.title, paths.length) }
    const mentions = paths.map((path) => worktreeFileMention(target.cwd, source.root, path))
    return mentions.every((mention) => mention !== null) ? { attachments: mentions } : { refused: outsideFiles(target.title, paths.length) }
  }
}

export function attachmentsWaiting(count: number): string {
  return `${count} attachment${count === 1 ? "" : "s"} waiting`
}

function projectRow(session: ProjectSession, project: Project, node: NodeId): ListedSession {
  return {
    id: session.id,
    cwd: session.cwd,
    title: session.title || null,
    name: session.title || UNTITLED,
    updatedAt: new Date(session.updated_at * 1000).toISOString(),
    ...(node === SELF_NODE ? {} : { node, instance: project.instance }),
  }
}

/** The sessions the store says are archived or deleted, whatever a row cached before says. */
function goneSessions(state: Pick<AppState, "listed" | "known" | "archived" | "sessions">): Set<string> {
  const archived = [...(state.listed ?? []), ...Object.values(state.known)].filter((row) => row.archivedAt != null)
  const missing = Object.values(state.sessions).filter((session) => session.missing)
  return new Set([...(state.archived ?? []), ...archived, ...missing].map((row) => row.id))
}

/** Whether `target` is out of reach now: archived, deleted, or on a machine that is offline. */
export function targetGone(state: AppState, target: Pick<TargetRef, "id" | "node">): boolean {
  return goneSessions(state).has(target.id) || nodeOffline(state, target.node)
}

function refRow(ref: TargetRef): ListedSession {
  return { id: ref.id, cwd: ref.cwd, title: ref.title, name: ref.title, node: ref.node, ...(ref.instance === undefined ? {} : { instance: ref.instance }) }
}

/** Every session the page knows of and could add to: those lists showed, those the projects of
 * each machine hold, those the page opened, and the one the source chose before as it was chosen,
 * each once and none of `gone`. */
function knownSessions(state: RankState, gone: ReadonlySet<string>): ListedSession[] {
  const rows = new Map<string, ListedSession>()
  const add = (row: ListedSession) => {
    if (!gone.has(row.id) && !rows.has(row.id)) rows.set(row.id, row)
  }
  for (const row of state.listed ?? []) add(row)
  for (const row of Object.values(state.known)) add(row)
  for (const node of [SELF_NODE, ...remoteMachines(state).map((machine) => machine.id)]) {
    for (const project of projectsOf(state, node) ?? []) {
      for (const session of [...project.sessions, ...(project.worktrees ?? []).flatMap((tree) => tree.sessions)]) add(projectRow(session, project, node))
    }
  }
  for (const session of Object.values(state.sessions)) {
    if (session.cwd !== null) add({ id: session.id, cwd: session.cwd, title: session.title, name: session.title ?? UNTITLED, node: session.node, instance: session.instance })
  }
  const { remembered } = state
  if (remembered !== null && Object.hasOwn(state.targetSessions, remembered)) add(refRow(state.targetSessions[remembered]!))
  return [...rows.values()]
}

/** Why `row` suits `source` by where it works, null when it does not, or undefined for a source
 * that is nowhere. */
function suitsFor(state: RankState, source: Source): ((row: ListedSession) => string | null) | undefined {
  const sameNode = (node: NodeId, row: ListedSession) => projectNode(state, nodeOf(row)) === projectNode(state, node)
  switch (source.kind) {
    case "file": {
      const project = checkoutAt(source.root, projectsOf(state, projectNode(state, source.node)) ?? [])?.project
      return (row) =>
        canMention(state, source, nodeOf(row), row.cwd) ? SAME_WORKTREE
        : project !== undefined && sameNode(source.node, row) && inProject(project, row.cwd) ? SAME_PROJECT
        : null
    }
    case "media":
      return (row) => (sameNode(source.node, row) && within(row.cwd, source.path) ? SAME_WORKTREE : null)
    case "browser": {
      const project = projectsOf(state, projectNode(state, source.node))?.find((listed) => listed.id === source.project)
      return (row) => (project !== undefined && sameNode(source.node, row) && inProject(project, row.cwd) ? SAME_PROJECT : null)
    }
    default:
      return undefined
  }
}

/** The session `source` added to last, if it chose one. */
export function rememberedTarget(state: AppState, source: Source): string | null {
  if (source.kind !== "browser") {
    const key = sourceKey(source)
    return Object.hasOwn(state.sendTargets, key) ? state.sendTargets[key]! : null
  }
  const tab = state.center.tabs[source.tab]
  return (tab?.kind === "browser" || tab?.kind === "browser-new") && tab.target !== undefined ? tab.target : null
}

const NO_USERS: readonly AppSessionUser[] = []

/** What of `state` ranks the sessions for `source`, as {@link RankState} says. */
export function rankState(state: AppState, source: Source): RankState {
  const { listed, known, archived, sessions, statuses, unseenSessions, projectTree, nodeProjects, nodeListing, targetSessions } = state
  const users = source.kind === "app" && Object.hasOwn(state.appSessionUsers, source.app) ? state.appSessionUsers[source.app]! : NO_USERS
  return { listed, known, archived, sessions, statuses, unseenSessions, projectTree, nodeProjects, nodeListing, targetSessions, remembered: rememberedTarget(state, source), users }
}

/** The sessions that used `users`' app, as signals for {@link rankTargets}. */
export function appSessionUsers(users: readonly AppSessionUser[]): Linked[] {
  return users.map((user) => ({ id: user.session_id, reason: USED_VIA[user.via], usedAt: user.last_used_ms }))
}

/** The sessions `source` can add to, the one it adds to by default first. The session it chose
 * last leads, then those that used the source, the latest first, then the open one where it suits
 * the source, then the sessions the source names or that work where it is, then those this browser
 * opened most and last, then the latest. The leading few that suit it are Suggested; the rest list
 * as what needs the user, what works, and the latest that rest.
 *
 * The one it adds to in one click is the session it chose last while that is in reach and can take
 * what it adds, else the first that suits it and works on a machine in reach. */
export function rankTargets(state: RankState, source: Source, signals: Signals): Ranked {
  const gone = goneSessions(state)
  const remembered = state.remembered === signals.except ? null : state.remembered
  const suits = suitsFor(state, source)
  const takes = (row: Pick<Candidate, "node" | "cwd">) => !signals.mentions || source.kind !== "file" || canMention(state, source, row.node, row.cwd)
  const named = new Map<string, { reasons: string[]; usedAt: number | null }>()
  for (const { id, reason, usedAt } of [...appSessionUsers(state.users), ...signals.linked]) {
    const known = named.get(id) ?? { reasons: [], usedAt: null }
    named.set(id, { reasons: [...known.reasons, reason], usedAt: usedAt === undefined ? known.usedAt : Math.max(usedAt, known.usedAt ?? usedAt) })
  }
  const ranked = knownSessions(state, gone)
    .filter((row) => row.id !== signals.except)
    .map((row) => {
      const suited = suits?.(row)
      const { reasons: linked, usedAt } = named.get(row.id) ?? { reasons: [], usedAt: null }
      const tier =
        row.id === remembered ? TIER.remembered
        : usedAt !== null ? TIER.used
        : row.id === signals.routed && suited !== null ? TIER.routed
        : linked.length > 0 || suited ? TIER.linked
        : TIER.none
      const reasons = [
        ...(row.id === remembered ? [CHOSEN_BEFORE] : []),
        ...(row.id === signals.routed && suited !== null ? [OPEN_NOW] : []),
        ...linked,
        ...(suited ? [suited] : []),
      ]
      const visit = Object.hasOwn(signals.visits, row.id) ? signals.visits[row.id]! : null
      return { row, tier, reasons, suited, used: usedAt ?? 0, visited: visit ? visitScore(visit.last, visit.count, signals.now) : 0, changed: changedAt(row) }
    })
    .sort((a, b) => b.tier - a.tier || b.used - a.used || b.visited - a.visited || b.changed - a.changed || a.row.id.localeCompare(b.row.id))
  let suggested = 0
  let finished = 0
  let target: Candidate | null = null
  const listed = ranked.flatMap(({ row, tier, reasons, suited }): Candidate[] => {
    const pill = sessionAttention(state, row.id)
    let group: TargetGroup
    if (tier !== TIER.none && suggested < MAX_SUGGESTED) {
      suggested++
      group = "suggested"
    } else if (needsUser(pill)) group = "needs"
    else if (pill === "working") group = "working"
    else if (finished++ < MAX_FINISHED) group = "finished"
    else return []
    const candidate: Candidate = { id: row.id, title: row.title || state.sessions[row.id]?.title || row.name, node: nodeOf(row), ...(row.instance === undefined ? {} : { instance: row.instance }), cwd: row.cwd, group, reasons }
    const reachable = !nodeOffline(state, candidate.node) && takes(candidate)
    if (remembered === null && target === null && reachable && suited !== null) target = candidate
    if (row.id === remembered && reachable) target = candidate
    return [candidate]
  })
  const lost = remembered !== null && target === null && Object.hasOwn(state.targetSessions, remembered) ? state.targetSessions[remembered]! : null
  return { candidates: listed.sort((a, b) => TARGET_GROUPS.indexOf(a.group) - TARGET_GROUPS.indexOf(b.group)), target, lost }
}

/** {@link rankTargets} on the whole of `state`. */
export function targetCandidates(state: AppState, source: Source, signals: Signals): Ranked {
  return rankTargets(rankState(state, source), source, signals)
}

/** The `candidates` whose title or folder holds every word of `query`. */
export function matchingCandidates(candidates: readonly Candidate[], query: string): Candidate[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  return candidates.filter((candidate) => {
    const text = `${candidate.title}\n${candidate.cwd}`.toLowerCase()
    return words.every((word) => text.includes(word))
  })
}

/** What a server search found that `shown` leaves out, as Older or Archived candidates. */
export function foundCandidates(matches: readonly SessionMatch[], archived: boolean, shown: ReadonlySet<string>): Candidate[] {
  return matches
    .filter((match) => !shown.has(match.id))
    .map((match) => ({
      id: match.id,
      title: match.title || UNTITLED,
      node: nodeOf(match),
      ...(match.instance === undefined ? {} : { instance: match.instance }),
      cwd: match.cwd,
      group: archived ? "archived" : "older",
      reasons: [],
    }))
}

/** The project and machine a candidate shows under its title. The machine is null on a server
 * that links none. */
export function candidatePlace(state: AppState, candidate: Candidate): { project: string; machine: string | null } {
  const node = projectNode(state, candidate.node)
  return { project: placeLabel(candidate.cwd, projectsOf(state, node) ?? []), machine: machineLabel(state, node) }
}

function placeOf(project: Project, node: NodeId, root: string, name: string): SessionPlace {
  return { node, ...(project.instance === undefined ? {} : { instance: project.instance }), root, name }
}

/** Where a new session for `source` starts, or null for a source with no project, whose user picks one. */
export function sourcePlace(state: AppState, source: Source): SessionPlace | null {
  switch (source.kind) {
    case "file":
    case "media": {
      const node = projectNode(state, source.node)
      const projects = projectsOf(state, node) ?? []
      const directory = source.kind === "file" ? source.root : source.path
      const found = checkoutAt(directory, projects)
      if (found === undefined) return null
      const root = source.kind === "file" ? source.root : (found.worktree?.root ?? found.project.root)
      return placeOf(found.project, node, root, placeLabel(root, projects))
    }
    case "browser": {
      const node = projectNode(state, source.node)
      const project = projectsOf(state, node)?.find((listed) => listed.id === source.project)
      return project === undefined ? null : placeOf(project, node, project.root, project.name)
    }
    default:
      return null
  }
}

/** Every project a new session can start in, the server's own first, each named with its machine
 * where the server links any. */
export function projectChoices(state: AppState): SessionPlace[] {
  return [SELF_NODE, ...remoteMachines(state).map((machine) => machine.id)].flatMap((node) => {
    const machine = node === SELF_NODE ? null : machineLabel(state, node)
    return (projectsOf(state, node) ?? []).map((project) => placeOf(project, node, project.root, machine === null ? project.name : `${project.name} · ${machine}`))
  })
}

/** The project a new session for a source with no project starts in by default: the one used
 * last while it is still listed, else the first. */
export function defaultProject(state: AppState, choices: readonly SessionPlace[]): SessionPlace | null {
  const last = state.lastProject
  return choices.find((choice) => last !== null && choice.node === last.node && choice.root === last.root && choice.instance === last.instance) ?? choices[0] ?? null
}

/** Adds what `build` makes for `target` to its draft and keeps `target` as the session `source`
 * adds to next. A refusal from `build`, or a target out of reach by now, comes back to show; one
 * from the composer it showed. */
export function sendTo(state: AppState, source: Source, target: Candidate, build: Build): Sent {
  if (targetGone(state, target)) return { sent: false, refused: noLongerAvailable(target.title) }
  const payload = build(target, state)
  if ("refused" in payload) return { sent: false, refused: payload.refused }
  const added = "context" in payload ? state.addContext(target.id, payload.context) : state.addAttachments(target.id, payload.attachments)
  if (!added) return { sent: false, refused: null }
  state.rememberTarget(source, target)
  return { sent: true, title: target.title, label: payloadLabel(payload) }
}
