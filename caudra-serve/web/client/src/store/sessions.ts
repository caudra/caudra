import { z } from "zod"
import type { StateCreator } from "zustand/vanilla"

import { activeTab, chatTabId, type CenterTab } from "@/center/model"
import type { SessionStatus } from "@/events/stream"
import { canonicalNodePath, nodeIdSchema, nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { offerUndo, type Notifier } from "@/lib/notifier"
import { within } from "@/lib/paths"
import { shared, sharedBy } from "@/lib/share"
import { groupHolds, groupProject, groupsHolding, type SessionGroup } from "@/projects/api"
import {
  sessionsApi,
  type HeldSession,
  type ListedSession,
  type SessionMatch,
  type SessionPage,
  type SessionPatch,
  type SessionSearch,
} from "@/sessions/api"
import { pinOrder } from "@/sessions/organization"
import { renameSession } from "@/sessions/rename"
import type { SpaceId } from "@/spaces/api"
import { divided, spaceOf } from "@/spaces/model"
import { inPickedSpace, projectInPickedSpace } from "@/spaces/scope"
import type { AppState } from "@/store"
import { projectsOf } from "@/store/projects"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

export const GROUP_KEY = "caudra-picked-project"
export const SPACE_KEY = "caudra-picked-space"
const spaceSchema = z.string().nullable()
const groupSchema = z
  .object({
    root: z.string(),
    sessions: z.string().transform(canonicalNodePath),
    node: nodeIdSchema.optional(),
  })
  .nullable()

/** What this tab last kept under `key`, else what any tab kept last. */
function stored<T>(key: string, schema: z.ZodType<T>, tab: TokenStorage, browser: TokenStorage): T | null {
  try {
    return schema.parse(JSON.parse(tab.getItem(key) ?? browser.getItem(key) ?? "null"))
  } catch {
    return null
  }
}

/** The row this tab last picked, else the one picked last in any tab. */
export function storedGroup(tab: TokenStorage, browser: TokenStorage): SessionGroup | null {
  return stored(GROUP_KEY, groupSchema, tab, browser)
}

/** How long a told change waits for the changes after it, so a burst of
 * them lists the sessions once. */
export function sessionsArchived(count: number): string {
  return count === 1 ? "1 session archived" : `${count} sessions archived`
}

export function sessionsDeleted(count: number): string {
  return count === 1 ? "1 session deleted" : `${count} sessions deleted`
}

export const SESSIONS_SETTLE_MS = 250

export interface SessionsDeps {
  fetch: Fetch
  storage: TokenStorage
  /** What only this tab keeps, `storage` when absent. */
  tabStorage?: TokenStorage
  setTimeout: (run: () => void, ms: number) => () => void
  notify: Notifier
}

/** The words searched for, what matched them once the server answers, and
 * whether its message index was still catching up. */
export interface Search {
  words: string
  matches: SessionMatch[] | null
  indexing: boolean
  error: string | null
}

export interface SessionsState {
  archived: ListedSession[] | null
  archivedCursor: string | null
  archiveLoading: boolean
  archiveError: string | null
  sessionActionBusy: boolean
  showArchived: (more?: boolean) => Promise<void>
  changeSession: (row: ListedSession, patch: SessionPatch, label: string) => Promise<void>
  /** Archives `rows` as one change, which one Undo restores. */
  archiveSessions: (rows: ListedSession[]) => Promise<void>
  /** Deletes `rows` one after another, stopping at the first the server
   * refuses, and drops each from every list once it is gone. No Undo. */
  deleteSessions: (rows: ListedSession[]) => Promise<void>
  reorderPin: (id: string, before: string | null) => Promise<void>
  sessionRenamed: (id: string, title: string) => void
  /** The session whose rename dialog is open, which its chat tab's menus and its Session menu open. */
  renaming: string | null
  setRenaming: (id: string | null) => void
  /** The project or worktree row the sidebar lists, or every project while
   * none is picked. */
  group: SessionGroup | null
  /** The space the sidebar lists with the spaces in it, null for all spaces. A row picked beside it is in that space. */
  space: SpaceId | null
  /** The sessions of `group`, or of `space`, listed so far, newest first, once listed. */
  listed: ListedSession[] | null
  /** Where the next page of `listed` starts, while there is one. */
  nextCursor: string | null
  /** The sessions another process holds open, each with its pid where the
   * platform names it. */
  held: Record<string, number | null>
  listError: string | null
  search: Search | null
  /** Every row a list showed, by session id, so a session outside the
   * picked row can still show. */
  known: Record<string, ListedSession>
  /** Lists the newest sessions of whatever holds each of the `ids` no
   * list showed, once for each until a list changes. */
  learnSessions: (ids: string[]) => Promise<void>
  /** Lists the sessions of `group`, which this tab picks again when it
   * next loads, as does a tab that has picked none. */
  pickProject: (group: SessionGroup | null) => void
  /** Lists the sessions of `space`, or of every space for null. A picked row stays picked while `space` holds its project.
   * The open chat and the tab in front stay in any case. */
  pickSpace: (space: SpaceId | null) => void
  /** Picks a row that lists the session `id` when neither the row picked
   * nor its tabs hold it: of those, the one whose tabs showed last, else the
   * innermost, else every project. Without a picked row it changes nothing,
   * so a picked space stays picked. */
  pickScopeOf: (id: string) => void
  /** Picks a row that lists `cwd` on `node`, as {@link pickScopeOf} does,
   * when the row picked does not. */
  pickScopeAt: (node: NodeId, cwd: string) => void
  /** Lets go of what cannot stay picked now that the spaces or the projects changed: a space that is gone or that is General
   * without another, a row outside the picked space, and a row of an earlier load that its machine lists no more. */
  checkPicked: () => void
  refreshSessions: () => Promise<void>
  /** Lists the sessions again, once the burst of changes `node` told of
   * settled and no list is on its way, when the sidebar lists them. Else it
   * asks again only for those of `node` that {@link learnSessions} missed. */
  hearSessions: (node: NodeId) => void
  /** Appends the next page of `listed`, in the same row. */
  showMore: () => Promise<void>
  searchSessions: (words: string) => Promise<void>
  clearSearch: () => void
  /** What `node`'s server finds for `words` in every project, among the archived sessions when
   * `archived`, without showing it. */
  findSessions: (node: NodeId, words: string, archived: boolean) => Promise<SessionSearch>
}

const rowId = (row: ListedSession) => row.id

function byId(rows: ListedSession[]): Record<string, ListedSession> {
  return Object.fromEntries(rows.map((row) => [row.id, row]))
}

/** `row` as learned, keeping the title, name, prompts, reply, and model `known`
 * gave it where the row has none of its own. */
function learned(row: ListedSession, known: ListedSession | undefined): ListedSession {
  if (!known) return row
  return {
    ...row,
    title: row.title ?? known.title,
    name: row.name === row.id ? known.name : row.name,
    firstPrompt: row.firstPrompt ?? known.firstPrompt,
    lastPrompt: row.lastPrompt ?? known.lastPrompt,
    lastReply: row.lastReply ?? known.lastReply,
    model: row.model ?? known.model,
  }
}

/** The node that holds a session, as `status` tells it. */
function holderOf(status: SessionStatus | undefined): NodeId {
  return status?.held_by?.node ?? status?.node ?? SELF_NODE
}

function heldById(sessions: HeldSession[]): Record<string, number | null> {
  return Object.fromEntries(sessions.map((session) => [session.id, session.pid]))
}

export function createSessionsSlice({ fetch, storage, tabStorage = storage, setTimeout, notify }: SessionsDeps): StateCreator<AppState, [], [], SessionsState> {
  return (set, get) => {
    /** The session routes of the node the picked row is on. */
    const api = (group = get().group) => sessionsApi(fetch, storage, nodeOf(group))
    const message = (error: unknown) => failureText(error, get().refresh)
    /** Counts lists and searches asked for, so only the latest one shows. */
    let listing = 0
    let searching = 0
    /** The latest list asked for that has answered, so `listing` differs
     * while a list is on its way. */
    let answered = 0
    /** Counts the lists and pages shown, so a page appends only to the list
     * it continues. */
    let revision = 0
    let archiveRequest = 0
    /** The row picked on an earlier load, until its node lists its projects
     * or the user picks another. */
    let restored = storedGroup(tabStorage, storage)
    let mutation: Promise<unknown> = Promise.resolve()
    function serialize<T>(run: () => Promise<T>): Promise<T> {
      const next = mutation
        .catch(() => undefined)
        .then(async () => {
          set({ sessionActionBusy: true })
          try {
            return await run()
          } finally {
            set({ sessionActionBusy: false })
          }
        })
      mutation = next
      return next
    }

    async function apply(row: ListedSession, change: SessionPatch) {
      const group = get().group
      if (change.title !== undefined) {
        const title = await renameSession(
          { sessionId: row.id, title: change.title },
          sessionsApi(fetch, storage, nodeOf(row)).patch,
          get().sessions[row.id]?.readiness === "ready" ||
            get().statuses[row.id]?.holder === "server",
          () => get().canRenameSession(row.id),
          (params) => get().renameOpenSession(params)
        )
        get().sessionRenamed(row.id, title)
        return
      }
      const placement = await sessionsApi(fetch, storage, nodeOf(row)).patch(row.id, change)
      const updated = { ...row, ...placement }
      const { listed, archived, search } = get()
      const replace = (rows: ListedSession[] | null, belongs: boolean) => {
        if (rows === null) return null
        const next = rows.filter((item) => item.id !== row.id)
        const inScope =
          (get().group === null && inPickedSpace(get(), row)) ||
          rows.some((item) => item.id === row.id) ||
          (get().group === group &&
            group !== null &&
            within(group.root, row.cwd))
        if (belongs && inScope) {
          const index = rows.findIndex((item) => item.id === row.id)
          next.splice(index < 0 ? 0 : index, 0, updated)
        }
        return next
      }
      answered = ++listing
      showList({
        listed: replace(listed, placement.archivedAt === null),
        archived: replace(archived, placement.archivedAt !== null),
        search: search
          ? {
              ...search,
              matches:
                search.matches?.flatMap((item) =>
                  item.id === row.id
                    ? placement.archivedAt === null
                      ? [{ ...item, ...placement }]
                      : []
                    : [item]
                ) ?? null,
            }
          : null,
      })
      set({ known: { ...get().known, [row.id]: updated } })
    }
    /** Drops the deleted session `id` from every list, before the next one
     * the server sends leaves it out. */
    function forgetRow(id: string) {
      const { listed, archived, search, known } = get()
      const others = (rows: ListedSession[] | null) => rows?.filter((row) => row.id !== id) ?? null
      const { [id]: _deleted, ...kept } = known
      answered = ++listing
      showList({
        listed: others(listed),
        archived: others(archived),
        search: search && { ...search, matches: search.matches?.filter((match) => match.id !== id) ?? null },
      })
      set({ known: kept })
    }
    function current(row: ListedSession): ListedSession {
      return (
        get().listed?.find((item) => item.id === row.id) ??
        get().archived?.find((item) => item.id === row.id) ??
        row
      )
    }
    function inverse(row: ListedSession, change: SessionPatch): SessionPatch {
      if (change.title !== undefined) return { title: row.title || row.name }
      if (change.archived !== undefined) return { archived: row.archivedAt != null }
      return row.pinned
        ? { pinned: true, ...(row.pinOrder != null ? { pinOrder: row.pinOrder } : {}) }
        : { pinned: false }
    }

    function sessionRenamed(id: string, title: string) {
      const state = get()
      const update = <T extends { id: string; title: string | null }>(row: T): T =>
        row.id === id ? { ...row, title } : row
      set({
        listed: state.listed?.map(update) ?? null,
        archived: state.archived?.map(update) ?? null,
        search: state.search
          ? { ...state.search, matches: state.search.matches?.map(update) ?? null }
          : null,
        ...(Object.hasOwn(state.known, id)
          ? { known: { ...state.known, [id]: update(state.known[id]!) } }
          : {}),
        ...(Object.hasOwn(state.sessions, id)
          ? { sessions: { ...state.sessions, [id]: { ...state.sessions[id]!, title } } }
          : {}),
      })
    }

    /** Shows `fields`, keeping every row, and every list, that a reply left unchanged, and asks
     * again for the sessions no list held when they were asked for, as the list may now. */
    function showList(fields: Partial<SessionsState>) {
      revision++
      const state = get()
      const unlearned = [...asked].filter((id) => !Object.hasOwn(state.known, id))
      asked.clear()
      const kept: Partial<SessionsState> = { ...fields }
      if (fields.listed) kept.listed = sharedBy(state.listed, fields.listed, rowId)
      if (fields.archived) kept.archived = sharedBy(state.archived, fields.archived, rowId)
      if (fields.held) kept.held = shared(state.held, fields.held)
      if (kept.listed) kept.known = shared(state.known, { ...state.known, ...byId(kept.listed) })
      set(kept)
      const missing = unlearned.filter((id) => !Object.hasOwn(get().known, id))
      if (missing.length > 0) void learnSessions(missing)
    }

    /** The ids asked about since the last list, so one that no list holds
     * is asked about again only once a list changed, as when it was saved. */
    const asked = new Set<string>()

    async function learnSessions(ids: string[]) {
      const unasked = ids.filter((id) => !asked.has(id))
      const byHolder = new Map<NodeId, string[]>()
      for (const id of unasked) {
        asked.add(id)
        const node = holderOf(get().statuses[id])
        byHolder.set(node, [...(byHolder.get(node) ?? []), id])
      }
      await Promise.all(
        [...byHolder].map(async ([node, ids]) => {
          try {
            const page = await get().listSessions(undefined, undefined, { node })
            const known = get().known
            const rows = page.sessions
              .filter((row) => ids.includes(row.id))
              .map((row) => learned(row, known[row.id]))
            set({ known: { ...known, ...byId(rows) } })
          } catch (error) {
            for (const id of ids) asked.delete(id)
            console.debug("could not list the sessions of", node, error)
          }
        })
      )
    }

    /** Asks `node` again for its sessions that it did not list when they were asked for, once its burst of changes settled. */
    function askAgain(node: NodeId) {
      const { known, statuses } = get()
      const missed = [...asked].filter((id) => !Object.hasOwn(known, id) && holderOf(statuses[id]) === node)
      if (missed.length === 0) return
      for (const id of missed) asked.delete(id)
      setTimeout(() => void learnSessions(missed), SESSIONS_SETTLE_MS)
    }

    /** Learns the sessions of the open chats that the list of a picked space leaves out, which their tabs name. */
    function learnOpenChats() {
      const { space, center, known } = get()
      if (space === null) return
      void learnSessions(Object.values(center.tabs).flatMap((tab) => (tab.kind === "chat" && !Object.hasOwn(known, tab.session) ? [tab.session] : [])))
    }

    /** The sessions the picked row groups, else those of the picked space, else every session. */
    async function listPage(cursor?: string, archived = false): Promise<SessionPage> {
      const { group, space } = get()
      if (group !== null) {
        const page = await api(group).grouped(group.sessions, cursor, archived)
        // The list also has the sessions of the spaces in the picked one, which are known once the spaces are read.
        if (space !== null && get().spaces === null) await get().refreshSpaces()
        return { ...page, sessions: page.sessions.filter((row) => inPickedSpace(get(), row)) }
      }
      if (space !== null) return get().listSessions(cursor, archived, undefined, space)
      return archived ? get().listSessions(cursor, true) : get().listSessions(cursor)
    }

    async function refreshSessions() {
      const attempt = ++listing
      if (get().space !== null && get().spaces === null) void get().refreshSpaces()
      try {
        const [page, held] = await Promise.all([
          listPage(),
          api().held().catch((): HeldSession[] => []),
        ])
        if (attempt !== listing) {
          return
        }
        answered = attempt
        showList({
          listed: page.sessions,
          nextCursor: page.nextCursor,
          held: heldById(held),
          listError: null,
        })
        learnOpenChats()
      } catch (error) {
        if (attempt === listing) {
          answered = attempt
          showList({ listError: message(error) })
        }
      }
    }

    let settling = false
    let relisting: Promise<void> | null = null
    let toldSince = false

    function hearSessions(node: NodeId) {
      const { group, listed } = get()
      if (group !== null && nodeOf(group) !== node) return askAgain(node)
      if (settling) return
      settling = true
      setTimeout(
        () => {
          settling = false
          void relist()
        },
        listed === null ? 0 : SESSIONS_SETTLE_MS
      )
    }

    async function relist() {
      if (relisting !== null) {
        toldSince = true
        return
      }
      relisting = refreshSessions()
      await relisting
      relisting = null
      if (toldSince) {
        toldSince = false
        await relist()
      }
    }

    /** Asks for nothing while a list is on its way, which starts again from
     * the newest page. */
    async function showMore() {
      const { listed, nextCursor } = get()
      if (listed === null || nextCursor === null || answered !== listing) {
        return
      }
      const continued = revision
      try {
        const page = await listPage(nextCursor)
        if (revision === continued) {
          const shown = new Set(listed.map((session) => session.id))
          showList({
            listed: [...listed, ...page.sessions.filter((session) => !shown.has(session.id))],
            nextCursor: page.nextCursor,
          })
        }
      } catch (error) {
        if (revision === continued) {
          showList({ listError: message(error) })
        }
      }
    }

    function clearSearch() {
      searching++
      set({ search: null })
    }

    function keep(key: string, picked: SessionGroup | SpaceId | null) {
      tabStorage.setItem(key, JSON.stringify(picked))
      if (picked === null) storage.removeItem(key)
      else storage.setItem(key, JSON.stringify(picked))
    }

    /** Lists the sessions of `group`, else those of `space`, else every one. The tabs `kept` stay open, the last in front. */
    function pick(group: SessionGroup | null, space: SpaceId | null, kept?: CenterTab[]) {
      if (group !== restored) restored = null
      get().showScope(group, kept)
      keep(GROUP_KEY, group)
      keep(SPACE_KEY, space)
      archiveRequest++
      showList({
        group,
        space,
        listed: null,
        nextCursor: null,
        archived: null,
        archivedCursor: null,
        archiveLoading: false,
        archiveError: null,
      })
      void refreshSessions()
      const { search } = get()
      if (search !== null) {
        void get().searchSessions(search.words)
      }
    }

    /** Whether `space` or a space in it may use the project of the row `group`. */
    function holdsRow(space: SpaceId, group: SessionGroup): boolean {
      const project = groupProject(group, projectsOf(get(), nodeOf(group)) ?? [])
      return project !== undefined && projectInPickedSpace({ space, spaces: get().spaces }, project)
    }

    /** Lists all of `space`, which does not hold the picked row. The open chat and the tab in front stay. */
    function pickAllOf(space: SpaceId) {
      const { center } = get()
      pick(null, space, [center.chat, activeTab(center)].flatMap((id) => (id === null ? [] : [center.tabs[id]!])))
    }

    return {
      renaming: null,
      setRenaming: (renaming) => set({ renaming }),
      archived: null,
      archivedCursor: null,
      archiveLoading: false,
      archiveError: null,
      sessionActionBusy: false,
      sessionRenamed,
      showArchived: async (more = false) => {
        const { archived, archivedCursor } = get()
        if (more && archivedCursor === null) return
        const attempt = ++archiveRequest
        set({ archiveLoading: true, archiveError: null })
        try {
          const page = await listPage(more ? archivedCursor! : undefined, true)
          if (attempt === archiveRequest)
            set({
              archived: more
                ? [
                    ...(archived ?? []),
                    ...page.sessions.filter((row) => !archived?.some((old) => old.id === row.id)),
                  ]
                : page.sessions,
              archivedCursor: page.nextCursor,
            })
        } catch (error) {
          if (attempt === archiveRequest) set({ archiveError: message(error) })
        } finally {
          if (attempt === archiveRequest) set({ archiveLoading: false })
        }
      },
      changeSession: (row, change, label) =>
        serialize(async () => {
          const before = current(row)
          const undo = inverse(before, change)
          await apply(before, change)
          offerUndo(notify, label, () => serialize(() => apply(current(before), undo)))
        }),
      archiveSessions: (rows) =>
        serialize(async () => {
          const archived: ListedSession[] = []
          try {
            for (const row of rows) {
              const before = current(row)
              await apply(before, { archived: true })
              archived.push(before)
            }
          } finally {
            if (archived.length > 0)
              offerUndo(notify, sessionsArchived(archived.length), () =>
                serialize(async () => {
                  for (const row of archived) await apply(current(row), { archived: false })
                })
              )
          }
        }),
      deleteSessions: (rows) =>
        serialize(async () => {
          let deleted = 0
          try {
            for (const row of rows) {
              await get().deleteSession(row)
              get().forgetCardLink(row.id)
              forgetRow(row.id)
              deleted++
            }
          } finally {
            if (deleted > 0) {
              (notify.success ?? notify.message)(sessionsDeleted(deleted))
              if (get().sessionHosts?.hosts.length) void get().refreshSessionHosts()
            }
          }
        }),
      reorderPin: (id, beforeId) =>
        serialize(async () => {
          const rows = (get().listed ?? []).filter((row) => row.pinned).sort(pinOrder)
          const moved = rows.find((row) => row.id === id)
          if (!moved || id === beforeId) return
          const order = rows.filter((row) => row.id !== id)
          const target =
            beforeId === null ? order.length : order.findIndex((row) => row.id === beforeId)
          if (target < 0) return
          order.splice(target, 0, moved)
          if (order.every((row, index) => row.id === rows[index]?.id)) return
          const numbered = rows.every((row) => row.pinOrder != null)
          const restore = async () => {
            for (const [index, row] of rows.entries())
              await apply(current(row), {
                pinned: true,
                pinOrder: numbered ? row.pinOrder! : index,
              })
          }
          try {
            for (const [index, row] of order.entries())
              await apply(current(row), { pinned: true, pinOrder: index })
          } catch (error) {
            await restore()
            throw error
          }
          offerUndo(notify, "Pinned sessions reordered", () => serialize(restore))
        }),
      group: restored,
      space: stored(SPACE_KEY, spaceSchema, tabStorage, storage),
      listed: null,
      nextCursor: null,
      held: {},
      listError: null,
      search: null,
      known: {},
      learnSessions,
      checkPicked: () => {
        const { group, space, spaces } = get()
        const kept = space === null || spaces === null || (divided(spaces) && spaceOf(spaces, space)) ? space : null
        const projects = group && projectsOf(get(), nodeOf(group))
        const isListed = group !== null && projects !== null && groupProject(group, projects) !== undefined
        const isGone = projects !== null && group === restored && !isListed
        if (projects !== null) restored = null
        if (isGone) pick(null, kept)
        else if (isListed && kept !== null && spaces !== null && !holdsRow(kept, group)) pickAllOf(kept)
        else if (kept !== space) pick(group, kept)
      },
      pickProject: (group) => {
        const { space } = get()
        pick(group, space === null || group === null || holdsRow(space, group) ? space : null)
      },
      pickSpace: (space) => {
        const { group, space: picked } = get()
        if (space === picked) return
        if (group === null || space === null || holdsRow(space, group)) pick(group, space)
        else pickAllOf(space)
      },
      pickScopeOf: (id) => {
        const { known, sessions } = get()
        const session = Object.hasOwn(known, id) ? known[id] : sessions[id]
        if (!session?.cwd || get().center.tabs[chatTabId(id)] !== undefined) return
        get().pickScopeAt(nodeOf(session), session.cwd)
      },
      pickScopeAt: (node, cwd) => {
        const { group } = get()
        if (group === null) return
        const projects = projectsOf(get(), node)
        if (projects === null || projectsOf(get(), nodeOf(group)) === null) return
        if (nodeOf(group) === node && groupHolds(group, cwd, projects)) return
        const shownAt = (row: SessionGroup) => get().scopeShownAt(row) ?? -Infinity
        const { space } = get()
        const rows = groupsHolding(cwd, projects).filter((row) => space === null || holdsRow(space, row))
        if (rows.length === 0 && space !== null) return
        get().pickProject(rows.reduce<SessionGroup | null>((best, row) => (best === null || shownAt(row) > shownAt(best) ? row : best), null))
      },
      refreshSessions,
      hearSessions,
      showMore,
      searchSessions: async (words) => {
        const trimmed = words.trim()
        if (trimmed === "") {
          return clearSearch()
        }
        const attempt = ++searching
        set({ search: { words: trimmed, matches: null, indexing: false, error: null } })
        try {
          // Asks again after each answer the index was still catching up for,
          // until one is complete or a newer search or a clear replaces it.
          let indexing = true
          while (indexing) {
            const { group, space } = get()
            const answer = await api().search(trimmed, group?.root ?? null, false, space)
            if (attempt !== searching) return
            indexing = answer.indexing
            set({ search: { words: trimmed, ...answer, error: null } })
          }
        } catch (error) {
          if (attempt === searching) {
            set({ search: { words: trimmed, matches: [], indexing: false, error: message(error) } })
          }
        }
      },
      clearSearch,
      findSessions: (node, words, archived) => sessionsApi(fetch, storage, node).search(words, null, archived),
    }
  }
}
