import { useCallback, useEffect, useMemo, useRef, useState } from "react"

import { computerRefusal, type Computer, type ComputerRefusal } from "@/computers/api"
import type { ApprovalAnswer, FundingView, ModelChoice, NodeBuilds, NodeStatus, SessionEntry, SessionItem, SessionTarget, TranscriptPage, TurnView } from "@/computers/node-api"
import { unseenTurn, withView, type LiveTurn } from "@/computers/sessions"
import { Refused } from "@/lib/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { nodeComputers, useApp } from "@/store"
import { useWatchComputers } from "./use-computers"

const DOWNLOAD_POLL_MS = 1000
const WATCH_RETRY_MS = 3000
/** What the hub answers for a turn it no longer knows, as after it restarted. */
const NOT_FOUND = 404

/** Another object whenever the page read the computers of `node` or of the hub again, which both tell of Caudra in
 * them: the hub's clock also moves when a turn starts or ends in a linked machine's computer. The page that shows the
 * computer watches `node` itself. */
function useComputersClock(node: NodeId): object {
  useWatchComputers(SELF_NODE)
  const here = useApp((state) => nodeComputers(state, node).listing)
  const hub = useApp((state) => nodeComputers(state, SELF_NODE).listing)
  const failed = useApp((state) => nodeComputers(state, SELF_NODE).error)
  return useMemo(() => ({ here, hub, failed }), [here, hub, failed])
}

export interface NodeBuildsView {
  /** The builds of the machine that holds the computer. */
  builds: NodeBuilds | null
  /** The hub's own builds, for a computer of a linked machine. */
  hubBuilds: NodeBuilds | null
  /** Why the builds of the machine or of the hub are not known. */
  buildsError: ComputerRefusal | null
  /** Why a linked machine told nothing of its builds, as while it does not let this hub reach its computers. */
  unreached: ComputerRefusal | null
  refresh: () => void
}

export interface ComputerNodeView extends NodeBuildsView {
  status: NodeStatus | null
  funding: FundingView | null
  error: ComputerRefusal | null
}

type Builds = Omit<NodeBuildsView, "refresh">
type Read = Omit<ComputerNodeView, keyof NodeBuildsView>
const NO_BUILDS: Builds = { builds: null, hubBuilds: null, buildsError: null, unreached: null }
const UNREAD: Read = { status: null, funding: null, error: null }

/** The verified builds of Caudra that `node` has, read while `reading`, again with each new `clock` and while one
 * downloads. */
export function useNodeBuilds(node: NodeId, reading = true, clock: object | null = null): NodeBuildsView {
  const api = useApp((state) => state.computerNodeApi)
  const [view, setView] = useState(NO_BUILDS)
  const [asked, setAsked] = useState(0)
  const refresh = useCallback(() => setAsked((count) => count + 1), [])
  useEffect(() => {
    if (!reading) return
    let current = true
    void Promise.allSettled([api.builds(node, false), node === SELF_NODE ? null : api.builds(SELF_NODE, false)]).then(([here, hub]) => {
      if (!current) return
      if (here.status === "fulfilled" && hub.status === "fulfilled") return setView({ ...NO_BUILDS, builds: here.value, hubBuilds: hub.value })
      const refused = here.status === "rejected" ? here : hub
      const buildsError = refused.status === "rejected" ? computerRefusal(refused.reason) : null
      setView((before) => ({ ...before, buildsError, unreached: node !== SELF_NODE && here.status === "rejected" ? buildsError : null }))
    })
    return () => {
      current = false
    }
  }, [api, node, reading, clock, asked])
  const downloading = reading && view.builds?.download.state === "downloading"
  useEffect(() => {
    if (!downloading) return
    const timer = setInterval(refresh, DOWNLOAD_POLL_MS)
    return () => clearInterval(timer)
  }, [downloading, refresh])
  return { ...view, refresh }
}

/** How Caudra stands in `computer` of `node`, read again whenever the computers change and while a build downloads. */
export function useComputerNode(node: NodeId, computer: Pick<Computer, "id">): ComputerNodeView {
  const api = useApp((state) => state.computerNodeApi)
  const clock = useComputersClock(node)
  const { refresh: readBuilds, ...builds } = useNodeBuilds(node, true, clock)
  const [read, setRead] = useState<Read>(UNREAD)
  const [asked, setAsked] = useState(0)
  const refresh = useCallback(() => {
    setAsked((count) => count + 1)
    readBuilds()
  }, [readBuilds])
  const { id } = computer
  useEffect(() => {
    let current = true
    const status = async () => {
      try {
        const status = await api.status(node, id)
        const funding = status.state === "connected" ? await api.funding(hostOf(node, status), id, status.enrollment) : null
        if (current) setRead({ status, funding, error: null })
      } catch (error) {
        if (current) setRead((before) => ({ ...before, error: computerRefusal(error) }))
      }
    }
    void status()
    return () => {
      current = false
    }
  }, [api, node, id, clock, asked])
  return { ...builds, ...read, refresh }
}

/** The ID the hub's session, archive and funding calls name the machine by. */
export function hostOf(node: NodeId, status: Pick<NodeStatus, "hub">): string {
  return node === SELF_NODE ? status.hub : node
}

/** The models this hub can allow in computers, read when the hook mounts. */
export function useModelChoices(): { choices: ModelChoice[] | null; error: ComputerRefusal | null } {
  const api = useApp((state) => state.computerNodeApi)
  const [view, setView] = useState<{ choices: ModelChoice[] | null; error: ComputerRefusal | null }>({ choices: null, error: null })
  useEffect(() => {
    let current = true
    api.models().then(
      (choices) => current && setView({ choices, error: null }),
      (error: unknown) => current && setView({ choices: null, error: computerRefusal(error) }),
    )
    return () => {
      current = false
    }
  }, [api])
  return view
}

/** The MCP servers a session in the computer can pick, read when the hook mounts. None while the computer does not tell. */
export function useComputerServers({ host, id, enrollment, boot }: SessionTarget): string[] {
  const api = useApp((state) => state.computerNodeApi)
  const [names, setNames] = useState<string[]>([])
  useEffect(() => {
    let current = true
    api.servers({ host, id, enrollment, boot }).then(
      (offered) => current && setNames(offered),
      () => current && setNames([]),
    )
    return () => {
      current = false
    }
  }, [api, host, id, enrollment, boot])
  return names
}

export interface SessionsView {
  sessions: SessionEntry[] | null
  answering: string[]
  /** Whether an older page may follow. */
  more: boolean
  error: ComputerRefusal | null
  older: () => void
  refresh: () => void
}

/** The sessions of computer `id` that `host` runs and this hub keeps, newest first. */
export function useComputerSessions(node: NodeId, host: string, id: string): SessionsView {
  const api = useApp((state) => state.computerNodeApi)
  const clock = useComputersClock(node)
  const [asked, setAsked] = useState(0)
  const [pages, setPages] = useState(1)
  const [view, setView] = useState<Pick<SessionsView, "sessions" | "answering" | "more" | "error">>({ sessions: null, answering: [], more: false, error: null })
  useEffect(() => {
    let current = true
    const read = async () => {
      try {
        const first = await api.sessions(host, id, null)
        let sessions = first.sessions
        let last = first.sessions
        for (let page = 1; page < pages && last.length > 0; page++) {
          last = (await api.sessions(host, id, sessions.at(-1)?.session ?? null)).sessions
          sessions = [...sessions, ...last]
        }
        const more = last.length > 0 && (await api.sessions(host, id, sessions.at(-1)?.session ?? null)).sessions.length > 0
        if (current) setView({ sessions, answering: first.answering, more, error: null })
      } catch (error) {
        if (current) setView((before) => ({ ...before, error: computerRefusal(error) }))
      }
    }
    void read()
    return () => {
      current = false
    }
  }, [api, host, id, pages, clock, asked])
  return { ...view, older: () => setPages((count) => count + 1), refresh: () => setAsked((count) => count + 1) }
}

export interface TranscriptView {
  page: TranscriptPage | null
  items: SessionItem[]
  error: ComputerRefusal | null
  more: () => void
}

/** The hub's copy of a session, read again whenever the computers change. A copy that changed between two pages is read
 * from the start. */
export function useTranscript(node: NodeId, host: string, id: string, enrollment: number, session: string, reads: number): TranscriptView {
  const api = useApp((state) => state.computerNodeApi)
  const clock = useComputersClock(node)
  const [view, setView] = useState<Omit<TranscriptView, "more">>({ page: null, items: [], error: null })
  const [wanted, setWanted] = useState(1)
  useEffect(() => {
    let current = true
    const read = async () => {
      try {
        let page = await api.transcript(host, id, enrollment, session, 0)
        let items = page.items
        for (let count = 1; count < wanted && page.next !== null; count++) {
          const next = await api.transcript(host, id, enrollment, session, page.next)
          if (next.revision !== page.revision) {
            page = await api.transcript(host, id, enrollment, session, 0)
            items = page.items
            count = 0
            continue
          }
          items = [...items, ...next.items]
          page = next
        }
        if (current) setView({ page, items, error: null })
      } catch (error) {
        if (current) setView((before) => ({ ...before, error: computerRefusal(error) }))
      }
    }
    void read()
    return () => {
      current = false
    }
  }, [api, host, id, enrollment, session, wanted, clock, reads])
  return { ...view, more: () => setWanted((count) => count + 1) }
}

export interface TurnControl {
  turn: LiveTurn | null
  /** The turns this page showed before it in the same session, oldest first. */
  past: LiveTurn[]
  /** Why the page lost sight of the turn, while it tries again. */
  error: ComputerRefusal | null
  /** Shows the turn `view` answers and follows it to its end. */
  follow: (view: TurnView, prompt: string | null) => void
  /** Follows the turn that session `session` runs already, after the one that shows when it is of that session. */
  attach: (session: string) => void
  answer: (ask: string, answer: ApprovalAnswer) => Promise<ComputerRefusal | null>
  cancel: () => Promise<ComputerRefusal | null>
}

/** One turn in computer `id` of `host`, followed until it ends. */
export function useComputerTurn(host: string, id: string): TurnControl {
  const api = useApp((state) => state.computerNodeApi)
  const [turn, setTurn] = useState<LiveTurn | null>(null)
  const [past, setPast] = useState<LiveTurn[]>([])
  const [error, setError] = useState<ComputerRefusal | null>(null)
  const latest = useRef<LiveTurn | null>(null)
  const show = useCallback((next: LiveTurn) => {
    const before = latest.current
    if (before?.session !== next.session) setPast([])
    else if (before.started !== null && before.started !== next.started) setPast((turns) => [...turns, before])
    latest.current = next
    setTurn(next)
    setError(null)
  }, [])
  const [followed, setFollowed] = useState<{ session: string; count: number } | null>(null)
  const begin = useCallback((next: LiveTurn) => {
    show(next)
    setFollowed((before) => ({ session: next.session, count: (before?.count ?? 0) + 1 }))
  }, [show])
  useEffect(() => {
    if (followed === null) return
    let current = true
    let timer: ReturnType<typeof setTimeout> | undefined
    const look = async () => {
      for (let seen = latest.current; seen !== null; ) {
        try {
          const view = await api.watch(host, id, followed.session, seen.started, seen.revision, seen.next)
          if (!current) return
          seen = withView(seen, view)
          show(seen)
          if (seen.status.state !== "running") return
        } catch (failure) {
          if (!current) return
          if (failure instanceof Refused && failure.status === NOT_FOUND) {
            show({ ...seen, status: { state: "interrupted" }, asks: [] })
            return
          }
          setError(computerRefusal(failure))
          timer = setTimeout(() => void look(), WATCH_RETRY_MS)
          return
        }
      }
    }
    void look()
    return () => {
      current = false
      clearTimeout(timer)
    }
  }, [api, host, id, followed, show])
  const settle = async (call: (session: string) => Promise<TurnView>): Promise<ComputerRefusal | null> => {
    if (latest.current === null) return null
    try {
      await call(latest.current.session)
      return null
    } catch (failure) {
      return computerRefusal(failure)
    }
  }
  return {
    turn,
    past,
    error,
    follow: (view, prompt) => begin(withView(unseenTurn(view.turn.session, prompt), view)),
    attach: useCallback((session) => begin(latest.current?.session === session ? latest.current : unseenTurn(session)), [begin]),
    answer: (ask, answer) => settle((session) => api.answer(host, id, session, ask, answer)),
    cancel: () => settle((session) => api.cancel(host, id, session)),
  }
}

/** What a session call names the connected computer by, null while it is not connected. */
export function targetOf(node: NodeId, id: string, status: NodeStatus): SessionTarget | null {
  return status.state === "connected" ? { host: hostOf(node, status), id, enrollment: status.enrollment, boot: status.boot } : null
}
