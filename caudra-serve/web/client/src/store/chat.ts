import type { ContentBlock } from "@agentclientprotocol/sdk"
import type { StateCreator } from "zustand/vanilla"

import { DIFF_FEATURE, type ChangeView, type EditRequest } from "@/acp/changes"
import type { AcpChannel, AskAnswer, SessionDefaults } from "@/acp/connection"
import type { StartMode } from "@/acp/wire"
import { CHANGE_REQUEST_COMPOSE_FEATURE, type ComposeRequest } from "@/acp/meta"
import { messageId, RETRY_FEATURE, NEWER_SERVER } from "@/acp/composer"
import {
  IMPLEMENT_PLAN_FEATURE,
  implementedSchema,
  OPTION_UNAVAILABLE,
  QUEUE_LANES_FEATURE,
  SESSION_IMPLEMENT_PLAN,
  TASK_QUEUE_FEATURE,
  type OptionOutcome,
  type PlanChoice,
  type QueuedDelivery,
  type RevertAnchor,
} from "@/acp/controls"
import { STRUCTURED_OUTPUT_PAGE_BYTES, type OutputPage } from "@/acp/structured"
import { SHELL_CONTROL_FEATURE } from "@/acp/shell"
import { TASK_OUTPUT_FEATURE } from "@/acp/tasks"
import { TOKENS_ESTIMATE_FEATURE, type TokenEstimate } from "@/acp/tokens"
import { chatTabId, groupOf, type ChatPlacement } from "@/center/model"
import { draftFromBlocks, promptBlocks, type Draft } from "@/composer/draft"
import type { AskDraft } from "@/chat/question"
import { childOf, type CallSite, type ChatReveal, type ChatTarget } from "@/chat/reveal"
import { openChildOf, type ShellTarget, type SideView } from "@/chat/side-view"
import type { ChatSession, RequestId, TakeOverWhen } from "@/chat/types"
import { readOutbox, type OutboxEntry } from "@/chat/outbox"
import { initialView, type ChatConnection, type HeldPrompt, type NodeChat, type Start } from "@/chat/machine/model"
import type { OpenTarget } from "@/chat/machine/messages"
import { NOT_CONNECTED } from "@/chat/machine/links"
import { chatOpenFor, sessionFeatures, sessionNode, waitsForChat } from "@/chat/machine/selectors"
import { splitChildSession } from "@/chat/children/session"
import { keyOf } from "@/chat/machine/ctx"
import { decidedMeanwhile, hubProjectsClient } from "@/hub-projects/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { sessionOn, sessionTarget, type SocketTarget } from "@/nodes/routing"
import { BACKGROUND_FEATURE, GUIDE_FEATURE, LIST_FEATURE, TRANSCRIPT_FEATURE, type BackgroundAnswer, type TaskRun, type TranscriptSaved } from "@/orchestration/model"
import { listedSession, type ListedSession, type SessionPage } from "@/sessions/api"
import { sessionFeatures as loadedFeatures, type RenameParams } from "@/sessions/rename"
import { GENERAL, type SpaceId } from "@/spaces/api"
import { askedSpace } from "@/spaces/scope"
import type { AppState } from "@/store"
import { createChatRuntime, explained, type ChatDeps } from "@/store/chat-runtime"
import type { SendGate } from "@/store/send-gate"
import { failureText } from "@/store/shell"

export { RETRY_FIRST_MS, RETRY_MAX_MS, type ChatConnection, type NodeChat } from "@/chat/machine/model"
export { NOT_CONNECTED, TOO_BIG_TO_SHOW } from "@/chat/machine/links"
export {
  DIRECTORY_ASKS_AT_ONCE,
  openFailure,
  SESSION_IN_USE,
  TRY_AGAIN,
  TRY_AGAIN_ATTEMPTS,
  TRY_AGAIN_FIRST_MS,
} from "@/chat/machine/loads"
export { cancelAnswer } from "@/chat/machine/handover"
export {
  chatConnectionOf,
  chatOpenFor,
  featuresOf,
  linkEndedText,
  modelsOf,
  sessionFeatures,
  sessionNode,
  targetFeatures,
  waitsForChat,
} from "@/chat/machine/selectors"
export { CLOSE_UNANSWERED, explained, type ChatDeps, type SessionRoute } from "@/store/chat-runtime"
export { openChildOf, openShellOf, type ShellTarget, type SideView } from "@/chat/side-view"

export const NOT_OPEN = "The chat is not connected to this session"

export interface ChatState {
  composeChangeRequest: (session: ListedSession, request: Omit<ComposeRequest, "sessionId">, signal: AbortSignal) => Promise<{ title: string; body: string }>
  listTasks: AcpChannel["listTasks"]
  guideTask: AcpChannel["guideTask"]
  taskTranscript: AcpChannel["taskTranscript"]
  /** What a background shell printed so far, kept in its session's `taskOutputs` while it runs. */
  taskOutput: AcpChannel["taskOutput"]
  /** Rejects with the server's error as sent, so `shellConflict` can read why a refusal changed nothing. */
  stopShell: AcpChannel["stopShell"]
  /** Answers the background task the command runs on. Rejects as `stopShell` does. */
  backgroundShell: AcpChannel["backgroundShell"]
  btwAsk: AcpChannel["btwAsk"]
  btwCancel: AcpChannel["btwCancel"]
  sessionChanges: AcpChannel["sessionChanges"]
  changeDiff: AcpChannel["changeDiff"]
  /** One edit's change as the server of `sessionId` diffs it, or null where it cannot. */
  editDiff: (sessionId: string, request: EditRequest) => Promise<ChangeView | null>
  mcpResources: AcpChannel["mcpResources"]
  mcpRead: AcpChannel["mcpRead"]
  /** What each item would add to `sessionId`'s context, or null where its server cannot say. */
  estimateTokens: (sessionId: string, items: ContentBlock[][]) => Promise<TokenEstimate | null>
  orchestrationRevision: Record<string, number>
  taskTranscriptSaves: Record<string, Record<string, TranscriptSaved>>
  /** What each session shows beside or over its own conversation, by session id. */
  sideViews: Record<string, SideView>
  /** What each session's chat scrolls to once it shows the session, by session id. */
  chatReveal: Record<string, ChatReveal>
  /** Shows `session`'s own conversation and scrolls it to `target`. */
  revealInChat: (session: OpenTarget, target: ChatTarget) => void
  /** Scrolls the conversation of `sessionId` that holds `site` to it: the
   * session's own, with the side view left open where it shows `beside` the
   * conversation, or the child's in the side view. */
  showCallInChat: (sessionId: string, site: CallSite, beside: boolean) => void
  /** Forgets what `sessionId`'s chat was to scroll to, once it did or cannot,
   * and opens the subagent conversation the target names. */
  revealedInChat: (sessionId: string) => void
  queuePrompt: (sessionId: string, content: ContentBlock[], delivery?: QueuedDelivery, draft?: Draft) => boolean
  /** The prompts each session's server refused until the person says how they run in Plan, oldest first. */
  planChoices: Record<string, HeldPrompt[]>
  /** Sends the oldest prompt `sessionId` holds for a Plan choice again, with `choice`. */
  choosePlan: (sessionId: string, choice: PlanChoice) => void
  /** Leaves the oldest prompt `sessionId` holds for a Plan choice in its composer, and sends nothing. */
  keepEditing: (sessionId: string) => void
  /** Lists the session's queue and its tasks' waiting guidance, where it offers them. */
  refreshQueue: (sessionId: string) => Promise<void>
  favoriteModel: (modelId: string, favorite: boolean, target?: SocketTarget) => Promise<void>
  rewindPrompt: (sessionId: string, messageId: string) => Promise<void>
  /** Implements the plan `sessionId` finished in Plan: in it, or with `clearContext` in a fresh
   * session that opens in a tab. Answers why the plan did not come over whole, when it did not. */
  implementPlan: (sessionId: string, clearContext: boolean) => Promise<string | null>
  retryPrompt: (sessionId: string) => Promise<void>
  /** Forks `id`, before `messageId` if given, and opens the child as
   * `placement` says, beside `id`'s chat unless given, and it loads before
   * it takes prompts. The draft the owner handed it goes in its composer,
   * and its warning shows there. */
  forkSession: (id: string, at?: string | RevertAnchor, placement?: ChatPlacement) => Promise<void>
  renameOpenSession: (params: RenameParams) => Promise<{ title: string }>
  canRenameSession: (sessionId: string) => boolean
  outputPage: (sessionId: string, toolCallId: string, handle: string, offset: number) => Promise<OutputPage>
  stopChild: (sessionId: string, id: string, kind: "subagent" | "task") => Promise<void>
  /** Moves the running child `subagentId` out of the turn waiting on it, as
   * the server answers; null while an earlier ask is still out. */
  backgroundChild: (sessionId: string, subagentId: string) => Promise<BackgroundAnswer | null>
  /** Shows the conversation of the child `subagentId` of `sessionId`, reading
   * its saved pages where the page holds none of it; null shows the parent alone.
   * With `run`, `subagentId` is the key the past run is kept under, and the
   * conversation reads that run alone. Forgets where the chat was to scroll. */
  openChild: (sessionId: string, subagentId: string | null, run?: TaskRun) => void
  /** Shows what the shell command `shell` prints beside or over the conversation of `sessionId`, in place of
   * whatever showed there. `openChild` with null closes it. Forgets where the chat was to scroll. */
  openShell: (sessionId: string, shell: ShellTarget) => void
  /** Reads the page before the first one a child's conversation holds. */
  readEarlier: (sessionId: string, subagentId: string) => void
  requestEarlierHistory: (sessionId: string) => void
  /** The channel to `sessionId` while it takes prompts, for a request about it. */
  readyChannel: (sessionId: string) => AcpChannel
  /** The chat socket to the server's own node. */
  chatConnection: ChatConnection
  /** The chat sockets to linked nodes the page opened sessions on. */
  nodeChats: Record<string, NodeChat>
  sessions: Record<string, ChatSession>
  activeSessionId: string | null
  chatError: string | null
  /** Opens a fresh session in `cwd` on `node`, the server's own unless
   * given, on `model` and in `mode` when given, and shows it as `placement`
   * says, in a new tab unless given. It asks for `space`, else for the one
   * {@link askedSpace} names now. Null leaves it to the server. Resolves to the
   * session it started, null when it started none, or undefined when the
   * person gave it up. */
  newSession: (cwd: string, model?: string, node?: NodeId, placement?: ChatPlacement, mode?: StartMode, space?: SpaceId | null) => Promise<string | null | undefined>
  /** The new sessions the page is asking for, by request, oldest first. */
  starts: Record<string, Start>
  /** Says whether the folder of the start `request` belongs to the project its server matched it with, and sends the
   * start again for the space of that answer: the project's, else the one it asked for, else General. The server refuses
   * that start where someone decided the folder otherwise meanwhile. Resolves to why the server did not take the answer,
   * after which the start still waits. */
  answerProject: (request: string, belongs: boolean) => Promise<string | null>
  /** Gives up the start `request`, which waits for an answer about its folder. */
  cancelStart: (request: string) => void
  /** Prompts kept until their server takes them, oldest first. */
  outbox: readonly OutboxEntry[]
  /** Why the last change to the held prompts did not happen: the device could not save it. */
  outboxError: string | null
  /** Takes a prompt waiting to go out back to its composer. */
  editHeld: (messageId: string) => void
  /** Drops a prompt waiting to go out. */
  cancelHeld: (messageId: string) => void
  /** Sends again a prompt that may have reached a session that could run it twice. */
  resendHeld: (messageId: string) => void
  /** Holds the prompts another entry for this server held, after these, each
   * once, to send as these do. False when the device could not save them,
   * and then none is held. */
  adoptHeld: (prompts: readonly OutboxEntry[]) => boolean
  /** Shows the saved `session` if it isn't open yet, then loads it. */
  openSaved: (session: ChatSession) => void
  /** Runs `flush` to save what the person changed before each prompt to
   * `sessionId` goes out. When a save fails or takes longer than
   * `SEND_GATE_WAIT_MS`, the prompt stays unsent and its draft goes back to
   * the composer. Registering `key` again replaces its flush, and the
   * returned function unregisters it. */
  flushBeforeSend: SendGate["register"]
  /** Prompts the session, or steers its running turn; while its chat
   * connects, the outbox holds the prompt. False when the session takes no
   * prompt, so the text is not sent. */
  send: (sessionId: string, text: string, draft?: Draft) => boolean
  sendContent: (sessionId: string, text: string, content: ContentBlock[], draft?: Draft) => boolean
  /** Lists the models of `node`, the server's own unless given, which a
   * linked node's channel opens to list. */
  refreshModels: (target?: SocketTarget) => Promise<void>
  /** The defaults a session `target`'s node starts in `cwd` without naming
   * them opens with, or null when the node could not say. */
  sessionDefaults: (cwd: string, target?: SocketTarget) => Promise<SessionDefaults | null>
  /** Stops the session's run: the run the page last saw, where the session
   * fences a cancel, which says so in the chat when that run ended. */
  stop: (sessionId: string) => void
  /** Changes a session option for its next prompt, and says what the session answered. */
  setOption: (sessionId: string, configId: string, value: string) => Promise<OptionOutcome>
  answer: (requestId: RequestId, answer: AskAnswer) => void
  /** What the person holds on each session's open asks, by `askDraftKey`. */
  askDrafts: Record<string, Record<string, AskDraft>>
  /** Changes what the person holds on an ask the session shows. */
  editAsk: (sessionId: string, key: string, change: Partial<AskDraft>) => void
  /** Stops what asked: the child `asker`, or else the session's run, and
   * moves the ask's note to the composer. */
  stopFromAsk: (sessionId: string, requestId: RequestId, asker: string | null) => void
  /** Reopens the session the route names, once the server is reachable. */
  resume: () => void
  /** Moves each open chat socket to a better route to the server that just
   * opened, keeping it until the one in its place opened. */
  moveChatSockets: () => void
  /** Opens the session the server closed for a worktree removal again,
   * where the server has it working now. */
  reopen: (sessionId: string) => void
  /** The session's host stopped by hand: its chat waits, loading nothing, until it starts. */
  hostStopped: (sessionId: string) => void
  /** The session's host started: a chat that waited for it loads again. */
  hostStarted: (sessionId: string) => void
  /** Opens the session in `cwd`, when the server does not list it. */
  openIn: (sessionId: string, cwd: string) => void
  /** Shows a session the server lists as `placement` says, in the focused
   * chat unless given, loading it unless it shows already; one that failed
   * or was held elsewhere is loaded again. */
  open: (session: OpenTarget, placement?: ChatPlacement) => void
  /** Loads a session a chat tab shows, leaving the address as it is. */
  openInBackground: (session: OpenTarget) => void
  /** Connects again to a linked node whose link ended for good. */
  reconnectNode: (target: SocketTarget) => void
  /** Closes a session the page shows and stops showing it, so another
   * program may open it. */
  release: (sessionId: string) => Promise<void>
  /** Deletes `session` from its server's store and stops showing it. A session the
   * server runs stops first, which takes this page attached to it. */
  deleteSession: (session: ListedSession) => Promise<void>
  /** Asks the terminal holding a session it is not serving here to let
   * go of it as `when` says, then loads it here. Throws what the server
   * said when the terminal keeps it. */
  takeOver: (sessionId: string, when: TakeOverWhen) => Promise<void>
  /** A page of the server's sessions, or of the linked process `target`
   * names, newest first: the newest page, or the one `cursor` starts. `space`
   * lists only those in it and in the spaces in it. */
  listSessions: (cursor?: string, archived?: boolean, target?: SocketTarget, space?: SpaceId) => Promise<SessionPage>
}

/** The chat: a pure update in `chat/machine`, which a runtime runs, and the
 * requests about a session that ride on its open channel. */
export function createChatSlice(deps: ChatDeps): StateCreator<AppState, [], [], ChatState> {
  return (set, get, api) => {
    const runtime = createChatRuntime(deps, set, get, api)
    const { dispatch } = runtime
    const projects = hubProjectsClient(deps.fetch, deps.storage)

    function ready(sessionId: string): AcpChannel | null {
      const through = runtime.channelFor(sessionId)
      return get().sessions[sessionId]?.readiness === "ready" ? through : null
    }

    /** The channel to `sessionId` while it takes prompts, for a request about it. */
    function opened(sessionId: string): AcpChannel {
      const through = ready(sessionId)
      if (through === null) throw new Error(NOT_OPEN)
      return through
    }

    function connected(sessionId: string): AcpChannel {
      const through = ready(sessionId)
      if (through === null) throw new Error(NOT_CONNECTED)
      return through
    }

    function supports(sessionId: string, feature: string): boolean {
      return sessionFeatures(get(), sessionId).includes(feature)
    }

    function takes(sessionId: string): boolean {
      return ready(sessionId) !== null || waitsForChat(get(), sessionId)
    }

    function forgetReveal(sessionId: string) {
      if (!Object.hasOwn(get().chatReveal, sessionId)) return
      const { [sessionId]: _forgotten, ...rest } = get().chatReveal
      set({ chatReveal: rest })
    }

    let held: OutboxEntry[] = []
    try {
      held = readOutbox(deps.outbox?.read() ?? null)
    } catch (error) {
      console.warn("Caudra could not read the prompts waiting to be sent", error)
    }

    return {
      ...initialView(),
      outbox: held,
      outboxError: null,
      editHeld: (messageId) => void dispatch({ type: "EditedHeld", messageId }),
      cancelHeld: (messageId) => void dispatch({ type: "CancelledHeld", messageId }),
      resendHeld: (messageId) => void dispatch({ type: "ResentHeld", messageId }),
      adoptHeld: (prompts) => dispatch({ type: "AdoptedHeld", prompts }),
      flushBeforeSend: runtime.flushBeforeSend,
      openSaved: (session) => dispatch({ type: "OpenedSaved", session }),
      queuePrompt: (sessionId, content, delivery = "queue", draft) => {
        if (ready(sessionId) === null) return false
        dispatch({ type: "QueuedPrompt", sessionId, messageId: messageId(), content, delivery, ...(draft === undefined ? {} : { draft }) })
        return true
      },
      choosePlan: (sessionId, choice) => dispatch({ type: "ChosePlan", sessionId, choice, promptId: deps.newPromptId(), messageId: messageId() }),
      keepEditing: (sessionId) => dispatch({ type: "KeptEditing", sessionId }),
      refreshQueue: async (sessionId) => {
        const through = runtime.channelFor(sessionId)
        if (!through) return
        const listed = async <T>(feature: string, list: () => Promise<T>, receive: (listing: T) => void) => {
          if (!supports(sessionId, feature)) return
          try {
            const listing = await list()
            if (runtime.live(through)) receive(listing)
          } catch (error) {
            if (runtime.live(through)) set({ chatError: runtime.shown(error) })
          }
        }
        await Promise.all([
          listed(QUEUE_LANES_FEATURE, () => through.ownerQueue(sessionId), (queue) => get().receiveOwnerQueue(sessionId, queue)),
          listed(TASK_QUEUE_FEATURE, () => through.taskQueues(sessionId), (tasks) => get().receiveTaskQueues(sessionId, tasks)),
        ])
      },
      favoriteModel: async (modelId, favorite, target = { node: SELF_NODE }) => {
        const through = runtime.channel(keyOf(target))
        if (!through) throw new Error(NOT_CONNECTED)
        const catalog = await through.favoriteModel(modelId, favorite)
        if (catalog) runtime.receiveModels(through, catalog)
      },
      rewindPrompt: async (sessionId, messageId) => {
        const content = await connected(sessionId).rewind(sessionId, messageId)
        get().cancelQueueEdit(sessionId)
        get().setDraft(sessionId, draftFromBlocks(content))
      },
      implementPlan: async (sessionId, clearContext) => {
        const through = connected(sessionId)
        if (!supports(sessionId, IMPLEMENT_PLAN_FEATURE)) throw new Error(NEWER_SERVER)
        const answer = implementedSchema.parse(await explained(through.control(sessionId, SESSION_IMPLEMENT_PLAN, { clearContext })))
        if (answer.sessionId !== undefined) {
          const node = sessionNode(get(), sessionId)
          const cwd = get().sessions[sessionId]?.cwd ?? (await runtime.api(node).directory(sessionId)).cwd
          get().open({ id: answer.sessionId, cwd, title: null, node }, "tab")
          void get().refreshSessions()
        }
        return answer.warning ?? null
      },
      retryPrompt: async (sessionId) => {
        if (!supports(sessionId, RETRY_FEATURE)) throw new Error(NEWER_SERVER)
        await connected(sessionId).retry(sessionId)
      },
      canRenameSession: (sessionId) => runtime.channel(keyOf(sessionTarget(get(), sessionId)))?.supportsSessionRename() ?? false,
      renameOpenSession: (params) => runtime.withChannel(sessionTarget(get(), params.sessionId), (through) => through.renameSession(params)),
      forkSession: (id, at, placement) => {
        const target = sessionTarget(get(), id)
        return runtime.withChannel(target, async (through) => {
          const cwd = get().sessions[id]?.cwd ?? (await runtime.api(target.node).directory(id)).cwd
          const forked = await through.forkSession({ sessionId: id, cwd, mcpServers: [], ...(typeof at === "string" ? { messageId: at } : at ? { at } : {}) })
          get().receiveFork(forked.sessionId, forked._meta)
          const { center } = get()
          const beside = groupOf(center, chatTabId(id))
          get().open({ id: forked.sessionId, cwd, title: get().sessions[id]?.title ?? null, ...target }, placement ?? (beside === undefined ? "tab" : { split: "right", beside }))
          void get().refreshSessions()
        })
      },
      outputPage: async (sessionId, toolCallId, handle, offset) => {
        const through = runtime.channelFor(splitChildSession(sessionId)?.parent ?? sessionId)
        if (!through) throw new Error(NOT_CONNECTED)
        return through.outputPage(sessionId, toolCallId, handle, offset, STRUCTURED_OUTPUT_PAGE_BYTES)
      },
      stopChild: async (sessionId, id, kind) => {
        const child = kind === "subagent"
        if (child) dispatch({ type: "StoppingChild", sessionId, subagentId: id, stopping: true })
        try {
          await explained(connected(sessionId).stopChild(sessionId, id, kind))
        } catch (error) {
          if (child) dispatch({ type: "StoppingChild", sessionId, subagentId: id, stopping: false })
          throw error
        }
      },
      backgroundChild: async (sessionId, subagentId) => {
        if (get().sessions[sessionId]?.subagents.find((row) => row.id === subagentId)?.backgrounding) return null
        const through = connected(sessionId)
        if (!supports(sessionId, BACKGROUND_FEATURE)) throw new Error(NEWER_SERVER)
        dispatch({ type: "BackgroundingChild", sessionId, subagentId, standing: "asked" })
        try {
          const answer = await explained(through.backgroundTask(sessionId, subagentId))
          dispatch({ type: "BackgroundingChild", sessionId, subagentId, standing: answer.outcome === "backgrounded" ? "moved" : "kept" })
          return answer
        } catch (error) {
          dispatch({ type: "BackgroundingChild", sessionId, subagentId, standing: "kept" })
          throw error
        }
      },
      openChild: (sessionId, subagentId, run) => {
        forgetReveal(sessionId)
        dispatch({ type: "OpenedChild", sessionId, subagentId, ...(run && { run }) })
      },
      openShell: (sessionId, shell) => {
        forgetReveal(sessionId)
        dispatch({ type: "OpenedShell", sessionId, shell })
      },
      chatReveal: {},
      revealInChat: (session, target) => {
        get().open(session)
        if (Object.hasOwn(get().sideViews, session.id)) get().openChild(session.id, null)
        set({ chatReveal: { ...get().chatReveal, [session.id]: { reopen: target } } })
      },
      showCallInChat: (sessionId, site, beside) => {
        const moves = site.lane === null ? !beside && Object.hasOwn(get().sideViews, sessionId) : openChildOf(get(), sessionId) !== site.lane
        if (moves) get().openChild(sessionId, site.lane)
        set({ chatReveal: { ...get().chatReveal, [sessionId]: site } })
      },
      revealedInChat: (sessionId) => {
        const revealing = get().chatReveal[sessionId]
        forgetReveal(sessionId)
        const child = revealing === undefined || !("reopen" in revealing) ? null : childOf(revealing.reopen)
        if (child !== null) get().openChild(sessionId, child)
      },
      readEarlier: (sessionId, subagentId) => dispatch({ type: "AskedEarlier", sessionId, subagentId }),
      requestEarlierHistory: (sessionId) => dispatch({ type: "RequestEarlierHistory", sessionId }),
      listTasks: async (sessionId) => {
        const through = connected(sessionId)
        if (!supports(sessionId, LIST_FEATURE)) throw new Error(NEWER_SERVER)
        return explained(through.listTasks(sessionId))
      },
      guideTask: async (sessionId, taskId, text, interrupt) => {
        const through = connected(sessionId)
        if (!supports(sessionId, GUIDE_FEATURE)) throw new Error(NEWER_SERVER)
        return explained(through.guideTask(sessionId, taskId, text, interrupt))
      },
      taskTranscript: async (sessionId, taskId, cursor) => {
        const through = connected(sessionId)
        if (!supports(sessionId, TRANSCRIPT_FEATURE)) throw new Error(NEWER_SERVER)
        return explained(through.taskTranscript(sessionId, taskId, cursor))
      },
      taskOutput: async (sessionId, target) => {
        const through = connected(sessionId)
        if (!supports(sessionId, TASK_OUTPUT_FEATURE)) throw new Error(NEWER_SERVER)
        const output = await explained(through.taskOutput(sessionId, target))
        dispatch({ type: "TaskOutputRead", sessionId, output })
        return output
      },
      stopShell: async (sessionId, call) => {
        const through = connected(sessionId)
        if (!supports(sessionId, SHELL_CONTROL_FEATURE)) throw new Error(NEWER_SERVER)
        return through.stopShell(sessionId, call)
      },
      backgroundShell: async (sessionId, call) => {
        const through = connected(sessionId)
        if (!supports(sessionId, SHELL_CONTROL_FEATURE)) throw new Error(NEWER_SERVER)
        return through.backgroundShell(sessionId, call)
      },
      readyChannel: opened,
      composeChangeRequest: async (session, request, signal) => runtime.withChannel(sessionOn(session.node ?? SELF_NODE, session.id), async through => {
        if (signal.aborted) throw signal.reason
        const features = ready(session.id) ? sessionFeatures(get(), session.id) : loadedFeatures((await through.loadSession(session.id, session.cwd))._meta)
        if (!features.includes(CHANGE_REQUEST_COMPOSE_FEATURE)) throw new Error(NEWER_SERVER)
        if (signal.aborted) throw signal.reason
        return explained(through.composeChangeRequest({ ...request, sessionId: session.id }, signal))
      }),
      btwAsk: async (sessionId, ...params) => explained(opened(sessionId).btwAsk(sessionId, ...params)),
      btwCancel: async (sessionId, runId) => explained(opened(sessionId).btwCancel(sessionId, runId)),
      sessionChanges: async (sessionId, request) => explained(opened(sessionId).sessionChanges(sessionId, request)),
      changeDiff: async (sessionId, messageId, path) => explained(opened(sessionId).changeDiff(sessionId, messageId, path)),
      editDiff: async (sessionId, request) => {
        const through = runtime.channelFor(sessionId)
        return through && supports(sessionId, DIFF_FEATURE) ? explained(through.editDiff(request)) : null
      },
      mcpResources: async (sessionId) => explained(opened(sessionId).mcpResources(sessionId)),
      mcpRead: async (sessionId, server, uri) => explained(opened(sessionId).mcpRead(sessionId, server, uri)),
      estimateTokens: async (sessionId, items) => {
        const through = ready(sessionId)
        return through && supports(sessionId, TOKENS_ESTIMATE_FEATURE) ? through.estimateTokens(sessionId, items) : null
      },
      newSession: (cwd, model, node = SELF_NODE, placement = "tab", mode, space = askedSpace(get(), node, cwd)) =>
        runtime.startSession((request) => ({ type: "StartedNewSession", request, cwd, node, placement, ...(model === undefined ? {} : { model }), ...(mode === undefined ? {} : { mode }), ...(space === null ? {} : { space }) })),
      answerProject: async (request, belongs) => {
        const start = get().starts[request]
        if (start?.question === undefined) return null
        const { localId, project, space } = start.question
        try {
          await projects.answer({ node: start.node === SELF_NODE ? null : start.node, local_id: localId }, project.id, belongs)
        } catch (error) {
          if (!decidedMeanwhile(error)) return failureText(error, get().refresh)
        }
        dispatch({ type: "NewSessionRetry", request, space: belongs ? space.id : start.space ?? GENERAL })
        void get().refreshProjects()
        return null
      },
      cancelStart: (request) => dispatch({ type: "CancelledStart", request }),
      send: (sessionId, text, draft) => {
        if (!takes(sessionId)) return false
        return dispatch({ type: "SentPrompt", sessionId, promptId: deps.newPromptId(), messageId: messageId(), text, ...(draft === undefined ? { content: [{ type: "text", text }] } : { content: promptBlocks(draft), draft }) })
      },
      sendContent: (sessionId, text, content, draft) => {
        if (!takes(sessionId) || (ready(sessionId) !== null && !chatOpenFor(get(), sessionId))) return false
        return dispatch({ type: "SentPrompt", sessionId, promptId: deps.newPromptId(), messageId: messageId(), text, content, draft: draft ?? draftFromBlocks(content) })
      },
      refreshModels: async (target = { node: SELF_NODE }) => {
        try {
          const list = async (through: AcpChannel) => {
            const models = await through.listModels()
            if (models) runtime.receiveModels(through, models)
          }
          if (target.node !== SELF_NODE) await runtime.withChannel(target, list)
          else {
            const through = runtime.channel(keyOf(target))
            if (through) await list(through)
          }
        } catch (error) {
          set({ chatError: runtime.shown(error) })
        }
      },
      sessionDefaults: async (cwd, target = { node: SELF_NODE }) => {
        try {
          return await runtime.withChannel(target, (through) => through.sessionDefaults(cwd))
        } catch {
          return null
        }
      },
      stop: (sessionId) => {
        if (ready(sessionId) !== null) dispatch({ type: "ClickedStop", sessionId })
      },
      setOption: async (sessionId, configId, value) =>
        ready(sessionId) === null ? OPTION_UNAVAILABLE : runtime.changeOption((request) => ({ type: "ChangedOption", request, sessionId, configId, value })),
      answer: (requestId, answer) => dispatch({ type: "AnsweredAsk", requestId, answer }),
      editAsk: (sessionId, key, change) => dispatch({ type: "EditedAsk", sessionId, key, change }),
      stopFromAsk: (sessionId, requestId, asker) => {
        dispatch({ type: "StoppedFromAsk", sessionId, requestId, asker })
        if (asker !== null) get().stopChild(sessionId, asker, "subagent").catch((error: unknown) => set({ chatError: runtime.shown(error) }))
      },
      resume: () => {
        const sessionId = deps.route.read()
        const tab = sessionId === null ? undefined : get().center.tabs[chatTabId(sessionId)]
        const node = deps.route.readNode?.() ?? (tab?.kind === "chat" ? tab.node : undefined)
        dispatch({ type: "Resumed", sessionId, node })
      },
      moveChatSockets: () => dispatch({ type: "RouteOpened" }),
      reopen: (sessionId) => dispatch({ type: "ClickedReopen", sessionId }),
      hostStopped: (sessionId) => dispatch({ type: "HostStopped", sessionId }),
      hostStarted: (sessionId) => dispatch({ type: "HostStarted", sessionId }),
      openIn: (sessionId, cwd) => dispatch({ type: "PickedDirectory", sessionId, cwd }),
      open: (listed, placement = "retarget") => dispatch({ type: "OpenedSession", listed, placement }),
      openInBackground: (listed) => dispatch({ type: "OpenedInBackground", listed }),
      reconnectNode: (target) => dispatch({ type: "ClickedReconnectNode", target }),
      release: (sessionId) => runtime.request((request) => ({ type: "ReleasedSession", request, sessionId })),
      deleteSession: (session) => {
        const target = get().sessions[session.id] === undefined ? sessionOn(session.node ?? SELF_NODE, session.id) : sessionTarget(get(), session.id)
        return runtime.withChannel(target, async (through) => {
          if (ready(session.id) === null && get().statuses[session.id]?.holder === "server") await explained(through.loadSession(session.id, session.cwd))
          await explained(through.deleteSession(session.id))
          dispatch({ type: "DeletedSession", sessionId: session.id })
        })
      },
      takeOver: async (sessionId, when) => {
        const sessions = runtime.api(sessionNode(get(), sessionId))
        await sessions.takeOver(sessionId, when)
        const session = get().sessions[sessionId]
        if (session === undefined) return
        const cwd = session.cwd ?? (await sessions.directory(sessionId)).cwd
        get().open({ id: sessionId, cwd, title: session.title, node: session.node })
      },
      listSessions: (cursor, archived, target = { node: SELF_NODE }, space) =>
        runtime.withChannel(target, async (through) => {
          if (archived && !through.supportsSessionArrangement()) throw new Error("Select a project to view archived sessions on this server")
          const listed = await through.listSessions(cursor, undefined, archived, space)
          const placed = target.node === SELF_NODE ? {} : { node: target.node }
          return { sessions: listed.sessions.map((info) => ({ ...listedSession(info), ...placed })), nextCursor: listed.nextCursor ?? null }
        }),
    }
  }
}
