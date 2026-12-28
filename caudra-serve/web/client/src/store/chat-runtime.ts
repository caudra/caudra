import { RequestError } from "@agentclientprotocol/sdk"
import type { StoreApi } from "zustand/vanilla"

import { connectAcp, type AcpChannel, type AcpEvents, type AskAnswer } from "@/acp/connection"
import { OPTION_UNAVAILABLE, STALE_GOAL_REVISION, type OptionOutcome } from "@/acp/controls"
import { limitRefusal, peerCommission, signInRefusal } from "@/acp/meta"
import { projectQuestion } from "@/acp/project-question"
import type { OpenSocket } from "@/acp/socket"
import { TICKET_PATH } from "@/acp/wire"
import { chatTab, shownSessions } from "@/center/model"
import type { ModelCatalog } from "@/composer/catalog"
import { joinedDrafts, withoutDraft } from "@/composer/draft"
import { Refused } from "@/lib/api"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { saveEditors } from "@/media/editors"
import { ActionLog, actionLogEnabled, exposeActionLog } from "@/lib/action-log"
import type { RequestId } from "@/chat/types"
import { keyOf, sessionKey } from "@/chat/machine/ctx"
import type { Effect } from "@/chat/machine/effects"
import type { Failure, Msg } from "@/chat/machine/messages"
import { changedView, initialModel, viewOf, type ChatModel, type World } from "@/chat/machine/model"
import { mayHaveSent, outboxText, type OutboxEntry, type StoredText } from "@/chat/outbox"
import { update } from "@/chat/machine/update"
import { scopedRequestId } from "@/chat/machine/asks"
import type { SocketTarget } from "@/nodes/routing"
import { sessionsApi, type SessionsApi } from "@/sessions/api"
import type { AppState } from "@/store"
import { appOpener } from "@/store/apps"
import { agentDesktopOpener, agentTerminalOpener } from "@/store/computers"
import { createSendGate, type SendGate } from "@/store/send-gate"
import { DEVICE_TOKEN, SignedOut, UNAUTHORIZED, type Fetch, type TokenStorage } from "@/store/shell"

type Done = Extract<Effect, { type: "Done" }>

const NO_TICKET = "The Caudra server gave no chat ticket"
export const CLOSE_UNANSWERED = "The chat lost the server before it let go of the session"
const NOT_FOUND = 404
/** How long a prompt waits for `beforePrompt` before it goes anyway. */
export const BEFORE_PROMPT_WAIT_MS = 3000
export const OUTBOX_UNSAVED = "This device could not save the waiting messages, so nothing changed. Free up some storage, then try again."
/** The person's changes to the held prompts, which count only once the file keeps them. */
const REFUSABLE = new Set<Msg["type"]>(["SentPrompt", "EditedHeld", "CancelledHeld", "ResentHeld", "AdoptedHeld"])

/** Which session is open, kept across reloads and shared with other tabs. */
export interface SessionRoute {
  read: () => string | null
  /** The node the route names its session on, where the route says. */
  readNode?: () => NodeId | undefined
  /** Names `sessionId` in the address. `takesOver` replaces an address that
   * names no session, which the tab the session takes over showed. `asked`,
   * as the user opened the session, also leaves a page that covers its chat. */
  write: (sessionId: string, takesOver?: boolean, node?: NodeId, asked?: boolean) => void
}

export interface ChatDeps {
  fetch: Fetch
  storage: TokenStorage
  openSocket: OpenSocket
  route: SessionRoute
  /** Runs `flush` once before the next paint, so a burst of frames costs one render. */
  schedule: (flush: () => void) => void
  newPromptId: () => string
  /** Runs `run` after `ms`, unless the cancel it returns runs first. */
  setTimeout: (run: () => void, ms: number) => () => void
  /** Hears how many events a load of the session holds, as each arrives. */
  held?: (sessionId: string, count: number) => void
  /** A development build, which always keeps the action log. */
  dev?: boolean
  /** Without an outbox, held prompts live only in memory. */
  outbox?: StoredText
  /** Runs as a prompt that starts or queues a turn goes out, which waits for
   * it at most `BEFORE_PROMPT_WAIT_MS`. */
  beforePrompt?: (sessionId: string) => Promise<void>
  /** Whether the page shows apps' UIs in tabs, which an agent may then open. */
  appTabs?: boolean
}

/** The reason a server error carries beside its bare JSON-RPC message, as
 * Caudra puts it: the whole `data`, or its `details`. */
function reason(data: unknown): string | null {
  if (typeof data === "string") return data
  const details = typeof data === "object" && data !== null ? (data as { details?: unknown }).details : undefined
  return typeof details === "string" ? details : null
}

export function message(error: unknown): string {
  if (!(error instanceof Error)) return String(error)
  const why = error instanceof RequestError ? reason(error.data) : null
  return why === null || why === error.message ? error.message : `${error.message}: ${why}`
}

/** `request`, failing with the server's reason in the error's message. */
export async function explained<T>(request: Promise<T>): Promise<T> {
  try {
    return await request
  } catch (error) {
    throw new Error(message(error))
  }
}

/** What kind of refusal a server error names in `data.kind`, where it names one. */
function kindOf(data: unknown): string | null {
  const kind = typeof data === "object" && data !== null ? (data as { kind?: unknown }).kind : undefined
  return typeof kind === "string" ? kind : null
}

export function failure(error: unknown): Failure {
  if (error instanceof SignedOut) return { message: error.message, signedOut: true }
  if (!(error instanceof RequestError)) return { message: message(error) }
  const kind = kindOf(error.data)
  const details = reason(error.data)
  const signInRefused = signInRefusal(error)
  const limitRefused = limitRefusal(error)
  const confirmProject = projectQuestion(error.data)
  return { message: message(error), code: error.code, ...(signInRefused && { signInRefused }), ...(limitRefused && { limitRefused }), ...(confirmProject && { confirmProject }), ...(kind === null ? {} : { kind }), ...(details === null ? {} : { details }) }
}

/** A one-time ticket that opens one ACP socket. */
export async function socketTicket({ fetch, storage }: Pick<ChatDeps, "fetch" | "storage">): Promise<string> {
  const token = storage.getItem(DEVICE_TOKEN)
  const response = await fetch(TICKET_PATH, { method: "POST", headers: token ? { Authorization: `Bearer ${token}` } : {} })
  if (response.status === UNAUTHORIZED) throw new SignedOut()
  if (!response.ok) throw new Error(`${NO_TICKET}: ${response.status}`)
  return ((await response.json()) as { ticket: string }).ticket
}

function thrown(error: Failure): Error {
  return error.signedOut ? new SignedOut() : new Error(error.message)
}

export interface ChatRuntime {
  /** False when the device could not keep the person's change to the held prompts, which then did not happen. */
  dispatch: (msg: Msg) => boolean
  /** Dispatches the message `build` makes for a fresh request id, done once
   * the update says so. */
  request: (build: (request: string) => Msg) => Promise<void>
  /** Like `request`, for a `ChangedOption`: what the session answered. */
  changeOption: (build: (request: string) => Msg) => Promise<OptionOutcome>
  /** Like `request`, for a `StartedNewSession`: the session it started, null when it started none, or undefined when
   * the person gave it up. */
  startSession: (build: (request: string) => Msg) => Promise<string | null | undefined>
  /** The open channel to `key`, or null while there is none. */
  channel: (key: string) => AcpChannel | null
  /** The open channel `sessionId` goes over. */
  channelFor: (sessionId: string) => AcpChannel | null
  /** Whether `through` is still the open channel to its key. */
  live: (through: AcpChannel) => boolean
  /** Runs `run` on the channel to `target`, which stays open while it runs. */
  withChannel: <T>(target: SocketTarget, run: (through: AcpChannel) => Promise<T>) => Promise<T>
  /** Shows the models `through` listed, while it is still open. */
  receiveModels: (through: AcpChannel, models: ModelCatalog) => void
  /** What a failure shows: none once the browser is signed out. */
  shown: (error: unknown) => string | null
  api: (node: NodeId) => SessionsApi
  flushBeforeSend: SendGate["register"]
}

const SHOWN = new WeakMap<AppState["center"], readonly string[]>()

/** The sessions `center` shows, the same array while the layout is the same. */
function shownIn(center: AppState["center"]): readonly string[] {
  let shown = SHOWN.get(center)
  if (shown === undefined) {
    shown = shownSessions(center)
    SHOWN.set(center, shown)
  }
  return shown
}

function sameSessions(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((sessionId, index) => sessionId === b[index])
}

function worldOf(state: AppState): World {
  return {
    connection: state.connection,
    nodeListing: state.nodeListing,
    statuses: state.statuses,
    statusLive: state.statusLive,
    hubNode: state.info?.node_id ?? null,
    sessionControls: state.sessionControls,
    commands: state.commands,
    serverFeatures: state.serverFeatures,
    shown: shownIn(state.center),
  }
}

/** Runs the chat's update: keeps the model, publishes what the page shows,
 * and runs the effects each step returns, turning what they come back with
 * into messages. Messages dispatched while a step runs wait their turn. */
export function createChatRuntime(
  deps: ChatDeps,
  set: StoreApi<AppState>["setState"],
  get: () => AppState,
  api: Pick<StoreApi<AppState>, "subscribe">
): ChatRuntime {
  let model: ChatModel = initialModel()
  const queue: Msg[] = []
  let stepping = false
  const channels = new Map<number, AcpChannel>()
  const numbers = new WeakMap<AcpChannel, { key: string; channel: number }>()
  const resolvers = new Map<RequestId, ((answer: AskAnswer) => void)[]>()
  const timers = new Map<string, () => void>()
  const asks = new Map<string, Set<AbortController>>()
  const waiters = new Map<string, { resolve: (done: Done) => void; reject: (error: Error) => void }>()
  const leases = new Map<string, { resolve: (through: AcpChannel) => void; reject: (error: Error) => void }>()
  const apis = new Map<string, SessionsApi>()
  /** Each session's latest send waiting on its saves or `beforePrompt`, which the next waits for. */
  const sending = new Map<string, Promise<void>>()
  const gate = createSendGate(deps.setTimeout)
  let requests = 0
  const log = actionLogEnabled(deps.storage, deps.dev ?? false) ? new ActionLog() : null
  if (log !== null) exposeActionLog(globalThis, log)

  function current(): ChatModel {
    return { ...model, ...viewOf(get()) }
  }

  /** Runs one step, unless it is the person's change to the held prompts and
   * the file could not keep it: then nothing changes, and false says so. */
  function step(msg: Msg): boolean {
    const before = current()
    const now = Date.now()
    const next = update(before, msg, worldOf(get()), now)
    const saved = next.model.outbox === before.outbox || saveOutbox(before.outbox, next.model.outbox)
    if (!saved && REFUSABLE.has(msg.type)) {
      set({ outboxError: OUTBOX_UNSAVED })
      return false
    }
    model = next.model
    log?.record(msg, next.effects, now)
    const changed = changedView(before, next.model)
    if (changed !== null) (set as (partial: Partial<AppState>, replace: false, action: string) => void)(changed, false, msg.type)
    if (saved && REFUSABLE.has(msg.type) && get().outboxError !== null) set({ outboxError: null })
    for (const effect of next.effects) run(effect)
    return true
  }

  /** Writes the outbox before the page shows the change, when what it keeps
   * changed; false when the file could not keep it. */
  function saveOutbox(before: readonly OutboxEntry[], after: readonly OutboxEntry[]): boolean {
    const kept = (entry: OutboxEntry, other: OutboxEntry) => entry.messageId === other.messageId && mayHaveSent(entry) === mayHaveSent(other)
    if (deps.outbox === undefined || (before.length === after.length && before.every((entry, index) => kept(entry, after[index]!)))) return true
    try {
      deps.outbox.write(outboxText(after))
      return true
    } catch (error) {
      console.warn("Caudra could not save the prompts waiting to be sent", error)
      return false
    }
  }

  /** Steps `msg` and what it dispatches; false when the step was refused. A
   * message dispatched while a step runs waits its turn, and counts as taken. */
  function dispatch(msg: Msg): boolean {
    queue.push(msg)
    if (stepping) return true
    stepping = true
    let taken = true
    try {
      while (queue.length > 0) {
        const next = queue.shift()!
        const stepped = step(next)
        if (next === msg) taken = stepped
      }
    } finally {
      stepping = false
    }
    return taken
  }

  function sessions(node: NodeId): SessionsApi {
    let found = apis.get(node)
    if (found === undefined) {
      found = sessionsApi(deps.fetch, deps.storage, node)
      apis.set(node, found)
    }
    return found
  }

  const ticket = () => socketTicket(deps)
  const openApp = appOpener(get)
  const openComputerTerminal = agentTerminalOpener(get)
  const openComputerDesktop = agentDesktopOpener(get)

  /** What a channel to `key` hears, as messages tagged with its number. */
  function eventsFor(key: string, channel: number, opening: { features: string[]; models: ModelCatalog | null; open: boolean }, node: NodeId): AcpEvents {
    const over = { key, channel }
    return {
      saveEditors: (paths, link) => saveEditors(node, paths, link),
      // A linked node's agent runs that node's apps, which this page does not show, and its computers, which it does.
      ...(deps.appTabs && node === SELF_NODE && { openApp }),
      ...(deps.appTabs && {
        openComputerTerminal: (terminal: number, computer: string, sessionId: string, on?: NodeId) => openComputerTerminal(terminal, computer, sessionId, on ?? node),
        openComputerDesktop: (computer: string, sessionId: string, on?: NodeId) => openComputerDesktop(computer, sessionId, on ?? node),
      }),
      features: (features) => void (opening.features = features),
      models: (models) => (opening.open ? dispatch({ type: "ModelsChanged", ...over, models }) : void (opening.models = models)),
      rewound: (sessionId, messageId) => dispatch({ type: "Rewound", ...over, sessionId, messageId }),
      sessionRenamed: ({ sessionId, title }) => get().sessionRenamed(sessionId, title),
      structured: (notification) => dispatch({ type: "ReceivedStructured", ...over, notification }),
      backgroundTask: (report) => dispatch({ type: "ReceivedTask", ...over, report }),
      btwStarted: (started) => get().receiveBtw(started.sessionId, { type: "started", started }),
      btwUpdate: (update) => get().receiveBtw(update.sessionId, { type: "update", update, receivedAt: Date.now() }),
      btwEnded: (ended) => get().receiveBtw(ended.sessionId, { type: "ended", ended, receivedAt: Date.now() }),
      update: ({ sessionId, update, _meta }) => {
        dispatch({ type: "ReceivedUpdate", ...over, sessionId, update, meta: _meta })
        const commission = update.sessionUpdate === "user_message_chunk" ? peerCommission(update._meta) : null
        if (commission !== null) get().heardOfCommission(commission)
      },
      ask: (sessionId, ask, signal) =>
        new Promise((resolve) => {
          const requestId = scopedRequestId(key, ask.requestId)
          resolvers.set(requestId, [...(resolvers.get(requestId) ?? []), resolve])
          signal.addEventListener("abort", () => dispatch({ type: "AskAborted", ...over, requestId: ask.requestId }))
          dispatch({ type: "AskArrived", ...over, sessionId, ask })
        }),
      turnStarted: ({ sessionId, promptId }) => dispatch({ type: "TurnStarted", ...over, sessionId, promptId }),
      turnEnded: (notice) => dispatch({ type: "TurnEnded", ...over, ...notice }),
      resolved: (requestId) => dispatch({ type: "RequestResolved", ...over, requestId }),
      refused: ({ sessionId, requestId, kind, message }) => dispatch({ type: "RequestRefused", ...over, sessionId, requestId: requestId as RequestId, kind, message }),
      delivery: (notice) => dispatch({ type: "ReceivedDelivery", ...over, notice }),
      subagent: (report) => dispatch({ type: "ReceivedSubagent", ...over, report }),
      sessionClosed: ({ sessionId, worktree }) => dispatch({ type: "SessionClosed", ...over, sessionId, worktree }),
      hostEnded: (sessionId) => dispatch({ type: "HostEnded", ...over, sessionId }),
      unshown: (sessionId) => dispatch({ type: "Unshown", ...over, sessionId }),
      interruptionEnded: (sessionId) => dispatch({ type: "InterruptionEnded", ...over, sessionId }),
      runSeen: (sessionId, runId) => dispatch({ type: "RunSeen", ...over, sessionId, runId }),
      revertPending: (sessionId, pending) => dispatch({ type: "RevertPending", ...over, sessionId, pending }),
      goalState: ({ sessionId, ...state }) => dispatch({ type: "GoalStateChanged", ...over, sessionId, state }),
      runtime: (sessionId, event) => get().receiveRuntime(sessionId, event),
      ownerQueue: (sessionId, queue) => get().receiveOwnerQueue(sessionId, queue),
      taskQueue: (changed) => {
        get().receiveTaskQueue(changed)
        if (changed.ended && changed.withdrawn?.length) {
          dispatch({ type: "GuidanceUnread", ...over, sessionId: changed.sessionId, taskId: changed.taskId })
        }
      },
      questionResolved: (resolved) => dispatch({ type: "QuestionResolved", ...over, resolved }),
      permissionResolved: (resolved) => dispatch({ type: "PermissionResolved", ...over, resolved }),
      boundary: ({ sessionId, runId, cwd, reason }) => dispatch({
        type: "BoundaryCrossed", ...over, sessionId, runId: runId ?? null,
        ...(cwd === undefined ? {} : { cwd }),
        ...(reason === "replayOverflow" && { refresh: true }),
      }),
    }
  }

  async function openSocket(key: string, target: SocketTarget, channel: number) {
    const opening = { features: [] as string[], models: null as ModelCatalog | null, open: false }
    try {
      const socket = await deps.openSocket(await ticket(), target)
      const through = connectAcp(socket, eventsFor(key, channel, opening, nodeOf(target)))
      const initialized = await Promise.race([through.closed, through.initialize()])
      if (typeof initialized === "number") {
        dispatch({ type: "SocketFailed", key, channel, code: initialized, error: { message: "The chat socket closed before the session opened." } })
        return
      }
      channels.set(channel, through)
      numbers.set(through, { key, channel })
      opening.open = true
      void through.closed.then((code) => {
        channels.delete(channel)
        dispatch({ type: "SocketClosed", key, channel, code })
      })
      dispatch({ type: "SocketOpened", key, channel, features: opening.features, models: opening.models })
    } catch (error) {
      dispatch({ type: "SocketFailed", key, channel, error: failure(error) })
    }
  }

  /** Runs `call` on channel `channel`, and dispatches what it came back with. */
  function over<T>(channel: number, call: (through: AcpChannel) => Promise<T>, answered: (value: T) => Msg, failed: (error: Failure) => Msg) {
    const through = channels.get(channel)
    const sent = through === undefined ? Promise.reject(new Error(CLOSE_UNANSWERED)) : call(through)
    sent.then(
      (value) => dispatch(answered(value)),
      (error: unknown) => dispatch(failed(failure(error)))
    )
  }

  function askDirectory(target: SocketTarget, sessionId: string, restoration: number) {
    const key = keyOf(target)
    const ask = new AbortController()
    const open = asks.get(key) ?? new Set()
    asks.set(key, open.add(ask))
    sessions(target.node)
      .directory(sessionId, ask.signal)
      .then(
        (directory) => dispatch({ type: "DirectoryAnswered", restoration, cwd: directory.cwd }),
        (error: unknown) =>
          dispatch(
            error instanceof Refused && error.status === NOT_FOUND
              ? { type: "DirectoryAnswered", restoration, cwd: null }
              : { type: "DirectoryFailed", restoration, error: failure(error) }
          )
      )
      .finally(() => open.delete(ask))
  }

  /** Runs `send` after the session's earlier sends, once its saves are
   * flushed. A prompt that is no steer also waits for `beforePrompt`, at most
   * `BEFORE_PROMPT_WAIT_MS`. When a save fails, `refused` runs with the reason
   * in place of `send`. */
  function inOrder(sessionId: string, steer: boolean, send: () => void, refused: (reason: string) => void) {
    const before = deps.beforePrompt
    const earlier = sending.get(sessionId)
    if (earlier === undefined && before === undefined && !gate.holds(sessionId)) return send()
    const prepared = () => (steer || before === undefined ? send() : capped(() => before(sessionId)).then(send))
    const ready = (earlier ?? Promise.resolve()).then(() =>
      gate.holds(sessionId) ? gate.pass(sessionId).then(prepared, (error: unknown) => refused(message(error))) : prepared()
    )
    sending.set(sessionId, ready)
    void ready.finally(() => {
      if (sending.get(sessionId) === ready) sending.delete(sessionId)
    })
  }

  function capped(work: () => Promise<void>): Promise<void> {
    return new Promise((resolve) => {
      const cancel = deps.setTimeout(resolve, BEFORE_PROMPT_WAIT_MS)
      void Promise.resolve()
        .then(work)
        .catch((error: unknown) => console.warn("Caudra could not prepare the prompt", error))
        .finally(() => {
          cancel()
          resolve()
        })
    })
  }

  function settleWaiter<T>(table: Map<string, T>, id: string): T | undefined {
    const found = table.get(id)
    table.delete(id)
    return found
  }

  function run(effect: Effect) {
    switch (effect.type) {
      case "OpenSocket":
        void openSocket(effect.key, effect.target, effect.channel)
        return
      case "CloseSocket":
        channels.get(effect.channel)?.close()
        return
      case "StartTimer":
        timers.get(effect.id)?.()
        timers.set(
          effect.id,
          deps.setTimeout(() => {
            timers.delete(effect.id)
            dispatch(effect.then)
          }, effect.ms)
        )
        return
      case "CancelTimer":
        settleWaiter(timers, effect.id)?.()
        return
      case "ScheduleFlush":
        deps.schedule(() => dispatch({ type: "FlushDue" }))
        return
      case "ListPage":
        over(
          effect.channel,
          (through) => through.listSessions(effect.cursor),
          (listed) => ({
            type: "Listed",
            restoration: effect.restoration,
            sessions: listed.sessions.map(({ sessionId, cwd, title }) => ({ sessionId, cwd, title })),
            nextCursor: listed.nextCursor ?? null,
          }),
          (error) => ({ type: "ListFailed", restoration: effect.restoration, error })
        )
        return
      case "AskDirectory":
        askDirectory(effect.target, effect.sessionId, effect.restoration)
        return
      case "AbortDirectories":
        for (const ask of asks.get(effect.key) ?? []) ask.abort()
        asks.delete(effect.key)
        return
      case "Load":
        over(
          effect.channel,
          (through) => through.loadSession(effect.sessionId, effect.cwd, effect.recoverHost),
          (loaded) => ({ type: "LoadAnswered", restoration: effect.restoration, configOptions: loaded.configOptions ?? [], meta: loaded._meta, modesMeta: loaded.modes?._meta }),
          (error) => ({ type: "LoadFailed", restoration: effect.restoration, error })
        )
        return
      case "ReadSessionPage": {
        const { sessionId, read, cursor, snapshotId } = effect
        over(
          effect.channel,
          (through) => through.sessionTranscript(sessionId, cursor, snapshotId),
          (page) => ({ type: "SessionPageRead", sessionId, read, page }),
          () => ({ type: "SessionPageFailed", sessionId, read })
        )
        return
      }
      case "FetchHolder":
        void sessions(effect.target.node)
          .held()
          .catch(() => [])
          .then((held) => {
            const found = held.find((session) => session.id === effect.sessionId)
            dispatch({
              type: "HolderFound",
              restoration: effect.restoration,
              holder: found === undefined ? null : { pid: found.pid ?? null, takeOver: found.takeOver ?? false },
            })
          })
        return
      case "AskWhereReopened":
        sessions(effect.target.node)
          .directory(effect.sessionId)
          .then(
            (directory) => dispatch({ type: "ReopenPlaced", sessionId: effect.sessionId, cwd: directory.cwd }),
            (error: unknown) => dispatch({ type: "ReopenFailed", sessionId: effect.sessionId, error: failure(error) })
          )
        return
      case "Send": {
        const tag = { key: effect.key, channel: effect.channel, sessionId: effect.sessionId, promptId: effect.promptId, steer: effect.steer, queued: effect.delivery !== undefined || effect.planChoice !== undefined }
        inOrder(
          effect.sessionId,
          effect.steer,
          () => {
            if (!channels.has(effect.channel)) dispatch({ type: "PromptUnsent", key: effect.key, channel: effect.channel, sessionId: effect.sessionId, promptId: effect.promptId })
            over(
              effect.channel,
              (through) => through.prompt(effect.sessionId, effect.promptId, effect.content, effect.steer, effect.messageId, effect.delivery, effect.planChoice),
              (answered) => ({ type: "PromptAnswered", ...tag, stopReason: answered.stopReason }),
              (error) => ({ type: "PromptFailed", ...tag, error })
            )
          },
          (reason) => dispatch({ type: "PromptPreparationFailed", ...tag, messageId: effect.messageId, draft: effect.draft, reason })
        )
        return
      }
      case "CancelRun": {
        const tag = { key: effect.key, channel: effect.channel, sessionId: effect.sessionId }
        over(
          effect.channel,
          (through) => through.cancelRun(effect.sessionId, effect.runId),
          (outcome) => ({ type: "CancelAnswered", ...tag, outcome }),
          (error) => ({ type: "CancelFailed", ...tag, error })
        )
        return
      }
      case "CancelTurn":
        void channels.get(effect.channel)?.cancel(effect.sessionId)
        return
      case "ReadChildPage": {
        const { key, channel, sessionId, subagentId, read } = effect
        const held = { ...(read.snapshotId === undefined ? {} : { snapshotId: read.snapshotId }), have: read.have, ...(read.run && { invocationId: read.run.invocationId }) }
        over(
          channel,
          (through) => through.taskTranscript(sessionId, read.run?.taskId ?? subagentId, read.position, held),
          (page) => ({ type: "ChildPageRead", key, channel, sessionId, subagentId, read, page }),
          (error) => ({ type: "ChildPageFailed", key, channel, sessionId, subagentId, error })
        )
        return
      }
      case "ListTasks": {
        const { key, channel, sessionId } = effect
        over(
          channel,
          (through) => through.listTasks(sessionId),
          (listed) => {
            get().holdTaskList(sessionId, listed)
            return { type: "TasksListed", key, channel, sessionId, tasks: listed.tasks }
          },
          () => ({ type: "TasksListed", key, channel, sessionId, tasks: [] })
        )
        return
      }
      case "AnswerAsk": {
        const asked = resolvers.get(effect.requestId) ?? []
        resolvers.delete(effect.requestId)
        for (const resolve of asked) resolve(effect.answer)
        return
      }
      case "NewSession":
        over(
          effect.channel,
          (through) => through.newSession(effect.cwd, effect.model, effect.mode, effect.space),
          (opened) => ({ type: "NewSessionAnswered", request: effect.request, sessionId: opened.sessionId, configOptions: opened.configOptions ?? [], meta: opened._meta }),
          (error) => ({ type: "NewSessionFailed", request: effect.request, channel: effect.channel, error })
        )
        return
      case "CloseSession":
        over(
          effect.channel,
          (through) => {
            const lost = through.closed.then(() => {
              throw new Error(CLOSE_UNANSWERED)
            })
            return Promise.race([through.closeSession(effect.sessionId), lost])
          },
          () => ({ type: "CloseAnswered", request: effect.request, sessionId: effect.sessionId }),
          (error) => ({ type: "CloseFailed", request: effect.request, error: error.message })
        )
        return
      case "SetOption":
        over(
          effect.channel,
          (through) => through.setConfigOption(effect.sessionId, effect.configId, effect.value),
          (updated) => ({ type: "OptionAnswered", request: effect.request, sessionId: effect.sessionId, configOptions: updated.configOptions, meta: updated._meta }),
          (error) => ({ type: "OptionFailed", request: effect.request, error })
        )
        return
      case "LeaseReady":
        settleWaiter(leases, effect.lease)?.resolve(channels.get(effect.channel)!)
        return
      case "LeaseFailed":
        settleWaiter(leases, effect.lease)?.reject(thrown(effect.error))
        return
      case "Done": {
        const waiter = settleWaiter(waiters, effect.request)
        if (effect.error === undefined) waiter?.resolve(effect)
        else waiter?.reject(new Error(effect.error))
        return
      }
      case "Held":
        deps.held?.(effect.sessionId, effect.count)
        return
      case "ReceiveSessionMeta":
        get().receiveSessionMeta(effect.sessionId, effect.meta)
        return
      case "SeeRun":
        get().patchControls(effect.sessionId, { runId: effect.runId })
        return
      case "SetRevertPending":
        get().patchControls(effect.sessionId, { pendingRevert: effect.pending })
        return
      case "SetGoalState":
        get().receiveGoalState(effect.sessionId, effect.state)
        return
      case "StaleGoalState":
        get().patchControls(effect.sessionId, ({ goalState }) => ({ goalState: goalState && { ...goalState, revision: STALE_GOAL_REVISION } }))
        return
      case "DiscardReview":
        get().discardReview(effect.sessionId)
        return
      case "EndRun":
        get().patchControls(effect.sessionId, ({ runtime }) => ({ runId: null, runtime: { ...runtime, retry: null } }))
        return
      case "RefreshQueue":
        void get().refreshQueue(effect.sessionId)
        return
      case "RefreshSessions":
        void get().refreshSessions()
        return
      case "RefreshProjects":
        void (effect.cwd === undefined ? get().refreshProjects() : get().refreshProjectsFor(effect.cwd, effect.node))
        return
      case "CloseChat":
        get().reconcileCenterTabs((tab) => tab.kind === "chat" && tab.session === effect.sessionId, [])
        return
      case "ShowSession": {
        if (effect.placement === "background") return
        if (effect.placement === "follow" || effect.placement === "retarget") get().pickScopeOf(effect.sessionId)
        const shown = get().sessions[effect.sessionId]
        deps.route.write(effect.sessionId, typeof effect.placement === "object" && "bind" in effect.placement, shown?.node, effect.placement !== "route" && effect.placement !== "follow")
        get().placeChat(chatTab(effect.sessionId, nodeOf(shown)), effect.placement)
        return
      }
      case "Attribute":
        get().attribute(effect.sessionId, effect.messageId, effect.label)
        return
      case "ReturnDraft":
        get().updateOutsideDraft(effect.sessionId, (draft) => joinedDrafts(draft, effect.draft))
        return
      case "TakeDraft":
        get().updateOutsideDraft(effect.sessionId, (draft) => withoutDraft(draft, effect.draft), { quiet: true })
        return
      case "SetCommands":
        set({ commands: { ...get().commands, [effect.sessionId]: effect.commands } })
        return
      case "SetServerFeatures":
        set({ serverFeatures: effect.features })
        return
      case "SetModels":
        set({ modelCatalog: effect.models })
        return
      case "ShowSignIn":
        void get().refresh()
        return
    }
  }

  api.subscribe((state, previous) => {
    if (
      state.nodeListing !== previous.nodeListing ||
      state.statuses !== previous.statuses ||
      state.statusLive !== previous.statusLive ||
      state.info?.node_id !== previous.info?.node_id ||
      state.connection !== previous.connection ||
      (state.center !== previous.center && !sameSessions(shownIn(state.center), shownIn(previous.center)))
    ) {
      dispatch({ type: "WorldChanged" })
    } else if (state.sessionControls !== previous.sessionControls && state.outbox.length > 0) {
      dispatch({ type: "ControlsChanged" })
    }
  })

  function channel(key: string): AcpChannel | null {
    const link = model.links[key]
    return link?.open && link.channel !== null ? (channels.get(link.channel) ?? null) : null
  }

  function live(through: AcpChannel): boolean {
    const known = numbers.get(through)
    return known !== undefined && channel(known.key) === through
  }

  /** Dispatches the message `build` makes for a fresh request id, settled by `settle` once the update says it is done. */
  function awaited<T>(build: (request: string) => Msg, settle: (done: Done) => T): Promise<T> {
    const request = `request:${++requests}`
    const done = new Promise<T>((resolve, reject) => waiters.set(request, { resolve: (answer) => resolve(settle(answer)), reject }))
    dispatch(build(request))
    return done
  }

  return {
    dispatch,
    request: (build) => awaited(build, () => undefined),
    changeOption: (build) => awaited(build, ({ option }) => option ?? OPTION_UNAVAILABLE),
    startSession: (build) => awaited(build, ({ session, cancelled }) => (cancelled ? undefined : (session ?? null))),
    channel,
    channelFor: (sessionId) => channel(sessionKey(get(), sessionId)),
    live,
    withChannel: async (target, call) => {
      const lease = `lease:${++requests}`
      const ready = new Promise<AcpChannel>((resolve, reject) => leases.set(lease, { resolve, reject }))
      dispatch({ type: "TookLease", lease, target })
      try {
        return await call(await ready)
      } finally {
        leases.delete(lease)
        dispatch({ type: "ReleasedLease", lease })
      }
    },
    receiveModels: (through, models) => {
      const known = numbers.get(through)
      if (known !== undefined && live(through)) dispatch({ type: "ModelsChanged", ...known, models })
    },
    shown: (error) => {
      if (error instanceof SignedOut) {
        void get().refresh()
        return null
      }
      return message(error)
    },
    api: sessions,
    flushBeforeSend: gate.register,
  }
}
