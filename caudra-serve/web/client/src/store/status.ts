import type { StateCreator } from "zustand/vanilla"

import {
  APPS_EVENT,
  APPS_SNAPSHOT_EVENT,
  BOARD_EVENT,
  BROWSER_EVENT,
  COMPUTERS_EVENT,
  DEVICES_EVENT,
  INBOX_EVENT,
  INFO_EVENT,
  NODE_EVENT,
  PROJECTS_EVENT,
  readEvents,
  RENEW_EVENT,
  SESSIONS_EVENT,
  SNAPSHOT_EVENT,
  SPACES_EVENT,
  STATUS_EVENT,
  StreamRefused,
  TERMINALS_EVENT,
  type SessionStatus,
  type StreamEvent,
} from "@/events/stream"
import { shownSessions } from "@/center/model"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import type { AppState } from "@/store"
import { UNAUTHORIZED, type Fetch, type ServerInfo, type TokenStorage } from "@/store/shell"

export const STATUS_RETRY_FIRST_MS = 1000
export const STATUS_RETRY_MAX_MS = 15000
/** Twice the server's keep-alive: a stream silent this long lost its
 * network without a word, so it is dropped and opened again. */
export const STREAM_SILENCE_MS = 30_000
export const STREAM_SILENT = "the event stream went silent"
export const UNSEEN_KEY = "caudra-unseen-sessions"
/** How long a session that stops working still reads as working, so a
 * pause between its runs moves nothing: longer than the second a linked
 * process waits between its reports, plus the way to the page. */
export const WORKING_GRACE_MS = 2000

/** The key of a repository's board on `node` in {@link StatusState.boardClocks}. */
export function boardKey(node: NodeId, repository: string): string {
  return `${node}\n${repository}`
}

/** The sessions this browser saw finish and has not opened since. */
function storedUnseen(storage: TokenStorage): Record<string, true> {
  try {
    const ids: unknown = JSON.parse(storage.getItem(UNSEEN_KEY) ?? "[]")
    return Array.isArray(ids) ? Object.fromEntries(ids.filter((id) => typeof id === "string").map((id) => [id, true])) : {}
  } catch {
    return {}
  }
}

export interface StatusDeps {
  fetch: Fetch
  storage: TokenStorage
  /** Runs `run` after `ms`, unless the cancel it returns runs first. */
  setTimeout: (run: () => void, ms: number) => () => void
  /** The version this page was built for, `null` when the build names none. */
  bundleVersion: string | null
  /** The stamp of the web UI build this page came from, `null` when the
   * page names none, as the Vite dev server serves it. */
  bundleBuild: string | null
  /** Tells the user the server runs something this page was not built for. */
  announceUpdate: (update: Update) => void
}

/** What the server runs that this page was not built for: another version,
 * or another build of the web UI on the same version. */
export type Update = { kind: "version"; version: string } | { kind: "build"; build: string }

export interface StatusState {
  unseenSessions: Record<string, true>
  seeSession: (id: string) => void
  /** Clears the done mark of every session in `ids`, and tells the server the user looked at each. */
  seeSessions: (ids: string[]) => void
  /** What each session open anywhere does, by session id. */
  statuses: Record<string, SessionStatus>
  /** The sessions that work, by when this page saw each start, the newest first. */
  workingOrder: readonly string[]
  /** Whether `statuses` is live, rather than what was last heard before the
   * stream dropped. */
  statusLive: boolean
  /** The clock each board last told on this stream, by {@link boardKey}. */
  boardClocks: Record<string, number>
  /** The session clock each node last told, which moves as its sessions are
   * saved, renamed or deleted. */
  sessionClocks: Record<NodeId, number>
  /** Follows the event stream, reconnecting with backoff, until
   * `stopEvents`. */
  followEvents: () => void
  stopEvents: () => void
}

/** A session held as working, what it does now, and whether the page showed it when it stopped. */
interface Hold {
  status: SessionStatus
  cancel: () => void
  seen: boolean
}

function working(status: SessionStatus | undefined): boolean {
  return status !== undefined && !status.offline && status.state === "working"
}

/** Whether `status` only rests: open still, and waiting on nobody. */
function rests(status: SessionStatus): boolean {
  const blocked = status.state !== null && typeof status.state === "object"
  return status.holder !== null && !working(status) && status.state !== "error" && !blocked
}

function applied(
  statuses: Record<string, SessionStatus>,
  status: SessionStatus
): Record<string, SessionStatus> {
  const next = { ...statuses }
  if (status.holder === null) {
    delete next[status.session]
  } else {
    next[status.session] = status
  }
  return next
}

export function createStatusSlice(deps: StatusDeps): StateCreator<AppState, [], [], StatusState> {
  return (set, get) => {
    let following: AbortController | null = null
    let cancelRetry: (() => void) | null = null
    let cancelSilence: (() => void) | null = null
    let retryMs = STATUS_RETRY_FIRST_MS
    /** The server ended the stream at its age, so the next opens at once and
     * what was heard stays live until its snapshot replaces it, even when the
     * connection drops before the stream's end arrives. */
    let renewed = false
    /** The linked nodes the page asked the hub about, so rows of their
     * sessions can name their machine. */
    const named = new Set<NodeId>()
    /** The session clock each node last told on this stream and the ones it
     * renewed into, so a renewed stream's opening lists nothing again. */
    const clocks = new Map<NodeId, number>()
    /** The devices clock last told, so an open Devices panel lists again only
     * when a browser signed in or out. */
    let devicesClock: number | null = null
    /** The revision of the spaces last told on this stream and the ones it renewed into. */
    let spacesRevision: number | null = null
    /** The versions and builds the user was told of, once each for the page's life. */
    const announced = new Set<string>()
    /** The sessions that stopped working less than {@link WORKING_GRACE_MS}
     * ago, each with what it does now, which the page hears once its hold ends. */
    const holds = new Map<string, Hold>()

    function update(info: ServerInfo): Update | null {
      if (deps.bundleVersion === null) return null
      if (info.version !== deps.bundleVersion) return { kind: "version", version: info.version }
      if (deps.bundleBuild === null || info.web_ui === undefined || info.web_ui === deps.bundleBuild) return null
      return { kind: "build", build: info.web_ui }
    }

    function announce(info: ServerInfo) {
      const news = update(info)
      if (news === null) return
      const key = news.kind === "version" ? `version:${news.version}` : `build:${news.build}`
      if (announced.has(key)) return
      announced.add(key)
      deps.announceUpdate(news)
    }

    function nameNodes(statuses: SessionStatus[]) {
      const unnamed = statuses.map(nodeOf).filter((node) => node !== SELF_NODE && !named.has(node))
      if (unnamed.length === 0) return
      for (const node of unnamed) named.add(node)
      void get().refreshNodes()
    }

    function unseen(sessions: Record<string, true>) {
      deps.storage.setItem(UNSEEN_KEY, JSON.stringify(Object.keys(sessions)))
      set({ unseenSessions: sessions })
    }

    /** `seen` tells that the page showed the session when it stopped working, so its end was watched. */
    function hearStatus(status: SessionStatus, seen = false) {
      const state = get()
      const finished =
        !seen &&
        state.statuses[status.session]?.state === "working" &&
        (status.state === "idle" || status.state === "done") &&
        !shownSessions(state.center).includes(status.session)
      set({ statuses: applied(state.statuses, status) })
      if (finished) unseen({ ...state.unseenSessions, [status.session]: true })
    }

    function endHold(id: string, hold: Hold) {
      if (holds.get(id) !== hold) return
      holds.delete(id)
      hearStatus(hold.status, hold.seen)
    }

    function dropHolds() {
      for (const hold of holds.values()) hold.cancel()
      holds.clear()
    }

    function hear(event: StreamEvent) {
      if (event.kind === INFO_EVENT) {
        set({ info: event.info })
        announce(event.info)
      } else if (event.kind === SNAPSHOT_EVENT) {
        dropHolds()
        retryMs = STATUS_RETRY_FIRST_MS
        set({
          statuses: Object.fromEntries(event.sessions.map((status) => [status.session, status])),
          statusLive: true,
        })
        get().reached("online")
        nameNodes(event.sessions)
        // A stream tells of the spaces only while they are used, so nothing tells that they no longer are.
        if (get().spaces?.used) void get().refreshSpaces()
      } else if (event.kind === STATUS_EVENT) {
        nameNodes([event.status])
        const id = event.status.session
        const held = holds.get(id)
        if (rests(event.status) && (held !== undefined || working(get().statuses[id]))) {
          if (held !== undefined) {
            held.status = event.status
          } else {
            const hold = { status: event.status, cancel: () => {}, seen: shownSessions(get().center).includes(id) }
            hold.cancel = deps.setTimeout(() => endHold(id, hold), WORKING_GRACE_MS)
            holds.set(id, hold)
          }
          return
        }
        held?.cancel()
        holds.delete(id)
        hearStatus(event.status)
      } else if (event.kind === NODE_EVENT) {
        get().hearNodes(event.presences)
      } else if (event.kind === PROJECTS_EVENT) {
        get().hearProjects(event.node, event.tree)
      } else if (event.kind === SESSIONS_EVENT) {
        if (clocks.get(event.node) === event.clock) return
        clocks.set(event.node, event.clock)
        set({ sessionClocks: { ...get().sessionClocks, [event.node]: event.clock } })
        get().hearSessions(event.node)
      } else if (event.kind === TERMINALS_EVENT) {
        get().hearTerminals(event.node, event.terminals)
      } else if (event.kind === BROWSER_EVENT) {
        get().hearBrowser(event.browser)
      } else if (event.kind === BOARD_EVENT) {
        set({ boardClocks: { ...get().boardClocks, [boardKey(event.node, event.repository)]: event.clock } })
      } else if (event.kind === COMPUTERS_EVENT) {
        get().hearComputers(event.node, event.clock)
      } else if (event.kind === DEVICES_EVENT) {
        if (devicesClock === event.clock) return
        devicesClock = event.clock
        if (get().devices !== null) void get().refreshDevices()
      } else if (event.kind === APPS_EVENT) {
        get().hearAppChange(event.change)
      } else if (event.kind === APPS_SNAPSHOT_EVENT) {
        get().hearApps(event.apps)
      } else if (event.kind === INBOX_EVENT) {
        get().hearInbox(event.version)
      } else if (event.kind === SPACES_EVENT) {
        if (spacesRevision === event.revision) return
        spacesRevision = event.revision
        get().hearSpaces()
      } else if (event.kind === RENEW_EVENT) {
        renewed = true
      }
    }

    /** A signed-out browser waits for its next sign-in instead. */
    function retry(error: unknown) {
      if (error instanceof StreamRefused && error.status === UNAUTHORIZED) {
        return
      }
      cancelRetry = deps.setTimeout(() => {
        cancelRetry = null
        followEvents()
      }, retryMs)
      retryMs = Math.min(retryMs * 2, STATUS_RETRY_MAX_MS)
    }

    function followEvents() {
      if (following !== null || cancelRetry !== null) {
        return
      }
      const attempt = new AbortController()
      following = attempt
      renewed = false
      heard(attempt)
      readEvents(deps.fetch, deps.storage, attempt.signal, hear, () => heard(attempt)).then(
        () => settle(attempt, null),
        (error: unknown) => settle(attempt, error)
      )
    }

    /** Gives `attempt` another {@link STREAM_SILENCE_MS} to say something. */
    function heard(attempt: AbortController) {
      cancelSilence?.()
      cancelSilence = deps.setTimeout(() => attempt.abort(new Error(STREAM_SILENT)), STREAM_SILENCE_MS)
    }

    function settle(attempt: AbortController, error: unknown) {
      if (following !== attempt) {
        return
      }
      following = null
      cancelSilence?.()
      cancelSilence = null
      if (renewed) {
        followEvents()
        return
      }
      clocks.clear()
      spacesRevision = null
      get().forgetComputerClocks()
      set({ statusLive: false })
      if (error !== null) {
        console.debug("event stream dropped", error)
      }
      if (error instanceof StreamRefused) {
        get().reached(error.status === UNAUTHORIZED ? "signed-out" : "unreachable", error.message)
      } else {
        get().reached("unreachable")
      }
      retry(error)
    }

    return {
      unseenSessions: storedUnseen(deps.storage),
      seeSession: (id) => {
        if (!Object.hasOwn(get().unseenSessions, id)) return
        const next = { ...get().unseenSessions }
        delete next[id]
        unseen(next)
      },
      seeSessions: (ids) => {
        const marked = ids.filter((id) => Object.hasOwn(get().unseenSessions, id))
        if (marked.length > 0) {
          const next = { ...get().unseenSessions }
          for (const id of marked) delete next[id]
          unseen(next)
        }
        for (const id of ids) get().markLooked(id)
      },
      statuses: {},
      workingOrder: [],
      statusLive: false,
      boardClocks: {},
      sessionClocks: {},
      followEvents,
      stopEvents: () => {
        following?.abort()
        following = null
        cancelRetry?.()
        cancelRetry = null
        cancelSilence?.()
        cancelSilence = null
        dropHolds()
        retryMs = STATUS_RETRY_FIRST_MS
        clocks.clear()
        spacesRevision = null
        get().forgetComputerClocks()
        set({ statusLive: false })
      },
    }
  }
}
