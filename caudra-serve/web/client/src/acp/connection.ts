import {
  client,
  PROTOCOL_VERSION,
  type ClientContext,
  type ContentBlock,
  type CreateElicitationResponse,
  type ElicitationFormMode,
  type ElicitationSessionScope,
  type InitializeResponse,
  type ListSessionsResponse,
  type LoadSessionResponse,
  type NewSessionResponse,
  type PromptResponse,
  type RequestPermissionResponse,
  type SessionNotification,
  type SetSessionConfigOptionResponse,
} from "@agentclientprotocol/sdk"
import { z } from "zod"

import {
  closedNotice,
  isReplaced,
  noticedSession,
  resolvedRequest,
  subagentReport,
  turnNotice,
  type ClosedNotice,
  type SubagentReport,
  type TurnNotice,
  type ComposeRequest,
} from "@/acp/meta"
import type { AcpSocket } from "@/acp/socket"
import { APP_NAME } from "@/apps/name"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import { rewoundSchema, rewindSchema, serverFeatures } from "@/acp/composer"
import {
  CHILD_WORK_METHODS,
  CLIENT_CAPABILITIES,
  APPS_OPEN,
  CLIENT_APPS_OPEN,
  CLIENT_COMPUTERS_OPEN,
  CLIENT_COMPUTER_DESKTOPS_OPEN,
  DESKTOP_VIEW,
  COMPUTERS_OPEN,
  EDITOR_SAVE,
  INTERRUPTION_ENDED,
  MODELS_LIST,
  MODELS_CHANGED,
  MODE_BUILD,
  MODE_PLAN,
  REQUEST_RESOLVED,
  REQUEST_REFUSED,
  SESSION_CLOSE,
  SESSION_CLOSED,
  SESSION_DEFAULTS,
  SESSION_DELETE,
  SESSION_DELIVERY,
  SESSION_UNSHOWN,
  SESSION_HOST_ENDED,
  STEER_DELIVERY,
  TURN_ENDED,
  TURN_STARTED,
  type StartMode,
} from "@/acp/wire"
import type { Ask, RequestId } from "@/chat/types"
import { readCatalog, type ModelCatalog } from "@/composer/catalog"
import { outputPageSchema, RUNTIME_SHARED, structuredEventNotificationSchema, type OutputPage, type StructuredNotification } from "@/acp/structured"
import { SHELL_BACKGROUND, SHELL_STOP, shellBackgroundResultSchema, shellStopResultSchema, type ShellCall } from "@/acp/shell"
import { TASK_METHODS, TASK_OUTPUT, taskOutputSchema, taskReportSchema, type TaskOutput, type TaskOutputTarget, type TaskReport } from "@/acp/tasks"
import { FORK_METHOD, RENAME_METHOD, RENAME_FEATURE, ARRANGEMENT_FEATURE, RENAMED_NOTIFICATION, sessionFeatures, type ForkParams, type RenameParams } from "@/sessions/rename"
import { SESSION_TRANSCRIPT, sessionTranscriptResultSchema, taskBackgroundResultSchema, taskGuideResultSchema, taskListResultSchema, taskTranscriptResultSchema, type SessionPage } from "@/sessions/meta"
import { BTW_ASK, BTW_CANCEL, BTW_ENDED, BTW_STARTED, BTW_UPDATE, btwAskedSchema, btwCancelledSchema, btwEndedSchema, btwStartedSchema, btwUpdateSchema, type BtwAsked, type BtwEnded, type BtwPurpose, type BtwStarted, type BtwUpdate } from "@/acp/btw"
import { DIFF, SESSION_CHANGES, SESSION_CHANGES_DIFF, changeDiffSchema, changeViewSchema, changesPageSchema, type ChangeDiff, type ChangeView, type ChangesPage, type ChangesRequest, type EditRequest } from "@/acp/changes"
import { MCP_RESOURCES, MCP_RESOURCE_READ, mcpReadSchema, mcpResourcesSchema, type McpRead, type McpResources } from "@/acp/mcp"
import { TOKENS_ESTIMATE, tokenEstimateSchema, type TokenEstimate } from "@/acp/tokens"
import type { Link } from "@/media/editors"
import type { BackgroundAnswer, Guidance, TaskList, TranscriptPage, TranscriptPosition } from "@/orchestration/model"
import type { SpaceId } from "@/spaces/api"
import {
  NATIVE_QUESTION,
  PERMISSION_RESOLVED,
  QUEUE_CHANGED,
  QUEUE_GET,
  QUEUE_LIST,
  QUESTION_RESOLVED,
  SESSION_BOUNDARY,
  REVERT_PENDING,
  revertPendingSchema,
  GOAL_STATE,
  goalStateChangedSchema,
  SESSION_CANCEL,
  STOP_FAILED_KIND,
  TASK_QUEUE_CHANGED,
  TASK_QUEUE_LIST,
  boundarySchema,
  cancelOutcome,
  nativeQuestionSchema,
  ownerQueueChangedSchema,
  ownerQueueSchema,
  permissionResolvedSchema,
  queueEntrySchema,
  queueMutationSchema,
  questionReply,
  questionResolvedSchema,
  runIdOf,
  taskQueueChangedSchema,
  taskQueueListSchema,
  taskQueueMutationSchema,
  type Boundary,
  type CancelOutcome,
  type GoalStateChanged,
  type NativeAnswer,
  type OwnerQueue,
  type OwnerQueueChange,
  type QueueMutation,
  type PlanChoice,
  type QueuedDelivery,
  type QuestionResolved,
  type TaskQueue,
  type TaskQueueChange,
  type TaskQueueChanged,
  type TaskQueueMutation,
} from "@/acp/controls"

const CLIENT_NAME = "caudra-web"
const CLIENT_TITLE = "Caudra web"
const renamedSchema = z.object({ sessionId: z.string(), title: z.string() })
const renameResultSchema = z.object({ title: z.string() })
const forkedSchema = z.object({ sessionId: z.string(), _meta: z.unknown().optional() })
const sessionDefaultsSchema = z.object({ mode: z.enum([MODE_PLAN, MODE_BUILD]) })
export type SessionDefaults = z.infer<typeof sessionDefaultsSchema>
export const refusedRequestSchema = z.object({ sessionId: z.string(), requestId: z.union([z.string(), z.number(), z.null()]), kind: z.enum(["paused", "policy_denied"]), message: z.string() })
const deliveryNoticeSchema = z.object({ sessionId: z.string(), kind: z.enum(["retrying", "recovered", STOP_FAILED_KIND]), message: z.string() })
const editorSaveSchema = z.object({ paths: z.array(z.string()), named: z.string().optional(), file: z.string().optional() })
const appsOpenSchema = z.object({ sessionId: z.string(), name: z.string().regex(APP_NAME) })
const computersOpenSchema = z.union([
  z.object({ sessionId: z.string(), computer: z.string(), terminal: z.number().int().nonnegative(), node: nodeIdSchema.optional() }),
  z.object({ sessionId: z.string(), computer: z.string(), view: z.literal(DESKTOP_VIEW), node: nodeIdSchema.optional() }),
])
const runSeenSchema = z.looseObject({ sessionId: z.string(), runId: z.number().int().nonnegative().nullish() })
const CLIENT_VERSION = "0"

export type RequestRefusalKind = z.infer<typeof refusedRequestSchema>["kind"]
export type DeliveryNotice = z.infer<typeof deliveryNoticeSchema>

/** What the agent tells the page, each call one frame in arrival order. */
export interface AcpEvents {
  revertPending?: (sessionId: string, pending: boolean) => void
  goalState?: (changed: GoalStateChanged) => void
  delivery?: (notice: DeliveryNotice) => void
  rewound?: (sessionId: string, messageId: string) => void
  features?: (features: string[]) => void
  sessionRenamed?: (params: RenameParams) => void
  structured?: (notification: StructuredNotification) => void
  backgroundTask?: (notification: TaskReport) => void
  btwStarted?: (started: BtwStarted) => void
  btwUpdate?: (update: BtwUpdate) => void
  btwEnded?: (ended: BtwEnded) => void
  models: (catalog: ModelCatalog) => void
  update: (notification: SessionNotification) => void
  /** Settles with the person's answer. `signal` aborts when the agent
   * withdraws the question. */
  ask: (sessionId: string, ask: Ask, signal: AbortSignal) => Promise<AskAnswer>
  turnStarted: (notice: TurnNotice) => void
  turnEnded: (notice: TurnNotice) => void
  resolved: (requestId: RequestId) => void
  refused?: (notice: z.infer<typeof refusedRequestSchema>) => void
  subagent: (report: SubagentReport) => void
  /** The server closed a session because its worktree was removed. */
  sessionClosed: (notice: ClosedNotice) => void
  /** The process that ran the session ended, while the socket stays open. */
  hostEnded: (sessionId: string) => void
  /** Part of the session's turn could not be routed to the browser. */
  unshown: (sessionId: string) => void
  /** A run started, so what a restart cut off no longer describes the
   * session. */
  interruptionEnded: (sessionId: string) => void
  /** The owner replaced the conversation, so the session loads again
   * before any more control. */
  boundary?: (notice: Boundary) => void
  /** The run the session's latest update or event came from. */
  runSeen?: (sessionId: string, runId: number) => void
  /** A `_caudra/event` the structured stream does not render, such as a
   * goal or autopilot change. */
  runtime?: (sessionId: string, event: unknown) => void
  ownerQueue?: (sessionId: string, queue: OwnerQueue) => void
  taskQueue?: (changed: TaskQueueChanged) => void
  questionResolved?: (resolved: QuestionResolved) => void
  permissionResolved?: (resolved: Omit<QuestionResolved, "status">) => void
  /** Saves what the page's editors of the files `paths` names hold, settling once each save ends,
   * however it ends. `link` tells where the path the call names leads. */
  saveEditors?: (paths: readonly string[], link?: Link) => Promise<void>
  /** Opens app `app`'s UI, which session `sessionId`'s agent asked for. The page announces that
   * it opens apps only when it has this. */
  openApp?: (app: string, sessionId: string) => void
  /** Shows terminal `terminal`, which session `sessionId`'s agent opened in computer `computer` of linked node `node`,
   * or of the session's own node without one. The page announces that it shows them only when it has this. */
  openComputerTerminal?: (terminal: number, computer: string, sessionId: string, node?: NodeId) => void
  /** Shows the desktop of computer `computer` of linked node `node`, or of the session's own node without one, which
   * session `sessionId`'s agent asked for. The page announces that it shows desktops only when it has this. */
  openComputerDesktop?: (computer: string, sessionId: string, node?: NodeId) => void
}

export type AskAnswer = RequestPermissionResponse | CreateElicitationResponse | NativeAnswer

/** The requests the chat sends over one socket. */
export interface AcpChannel {
  listTasks: (sessionId: string) => Promise<TaskList>
  guideTask: (sessionId: string, taskId: string, message: string, interrupt: boolean) => Promise<Guidance>
  backgroundTask: (sessionId: string, taskId: string) => Promise<BackgroundAnswer>
  /** A page of a task's saved transcript, of the run `invocationId` names or else its newest; a child
   * session's read names the snapshot it holds and the live ids no page showed. */
  taskTranscript: (sessionId: string, taskId: string, cursor: TranscriptPosition, held?: { invocationId?: string; snapshotId?: string; have?: readonly string[] }) => Promise<TranscriptPage>
  /** What a background shell printed so far, the last of it once it ended. Needs `task/output`. */
  taskOutput: (sessionId: string, target: TaskOutputTarget) => Promise<TaskOutput>
  /** Stops a running foreground shell command and nothing else: its call ends cancelled and the turn goes on. Needs
   * `shell/control`; `shellConflict` reads why a refusal changed nothing. */
  stopShell: (sessionId: string, call: ShellCall) => Promise<void>
  /** Moves a running foreground shell command to the background, answering the task it runs on. Needs
   * `shell/control`; `shellConflict` reads why a refusal changed nothing. */
  backgroundShell: (sessionId: string, call: ShellCall) => Promise<string>
  /** The session's queue. */
  ownerQueue: (sessionId: string) => Promise<OwnerQueue>
  /** Changes the owner's queue as listed at `revision`. */
  changeOwnerQueue: (sessionId: string, revision: number, change: OwnerQueueChange) => Promise<QueueMutation>
  /** The whole content of queue entry `id`, or null once it no longer waits. */
  queueEntry: (sessionId: string, id: number) => Promise<ContentBlock[] | null>
  /** The guidance each of the session's tasks has waiting. */
  taskQueues: (sessionId: string) => Promise<TaskQueue[]>
  /** Changes task `taskId`'s guidance as listed at `revision`. */
  changeTaskQueue: (sessionId: string, taskId: string, revision: number, change: TaskQueueChange) => Promise<TaskQueueMutation>
  /** Sends a native control request about `sessionId`. */
  control: (sessionId: string, method: string, params: Record<string, unknown>) => Promise<unknown>
  /** Cancels run `runId`, or the current run without one. */
  cancelRun: (sessionId: string, runId: number | null) => Promise<CancelOutcome | null>
  /** Asks a side question about the conversation, about task `taskId`, or
   * about the question form `clarify` describes, for what `purpose` names. */
  btwAsk: (sessionId: string, question: string, newThread: boolean, taskId?: string, clarify?: string, purpose?: BtwPurpose) => Promise<BtwAsked>
  btwCancel: (sessionId: string, runId?: number) => Promise<boolean>
  composeChangeRequest: (request: ComposeRequest, signal: AbortSignal) => Promise<{ title: string; body: string }>
  sessionChanges: (sessionId: string, request: ChangesRequest) => Promise<ChangesPage>
  changeDiff: (sessionId: string, messageId: string, path: string) => Promise<ChangeDiff>
  /** One edit's change as the server diffs it. */
  editDiff: (request: EditRequest) => Promise<ChangeView>
  mcpResources: (sessionId: string) => Promise<McpResources>
  mcpRead: (sessionId: string, server: string, uri: string) => Promise<McpRead>
  /** What each item, the blocks one part of a prompt sends, would add to the session's context. */
  estimateTokens: (sessionId: string, items: ContentBlock[][]) => Promise<TokenEstimate>
  favoriteModel: (modelId: string, favorite: boolean) => Promise<ModelCatalog | null>
  rewind: (sessionId: string, messageId: string) => Promise<ContentBlock[]>
  retry: (sessionId: string) => Promise<unknown>
  forkSession: (params: ForkParams) => Promise<{ sessionId: string; _meta?: unknown }>
  renameSession: (params: RenameParams) => Promise<{ title: string }>
  supportsSessionRename: () => boolean
  supportsSessionArrangement: () => boolean
  outputPage: (sessionId: string, toolCallId: string, handle: string, offset: number, limit: number) => Promise<OutputPage>
  stopChild: (sessionId: string, id: string, kind: "subagent" | "task") => Promise<unknown>
  listModels: () => Promise<ModelCatalog | null>
  initialize: () => Promise<InitializeResponse>
  /** Opens a session in `cwd`, on `model`, in `mode` and in `space` when given, else as the server decides. */
  newSession: (cwd: string, model?: string, mode?: StartMode, space?: SpaceId) => Promise<NewSessionResponse>
  /** The mode a session started in `cwd` without naming one opens in. */
  sessionDefaults: (cwd: string) => Promise<SessionDefaults>
  loadSession: (sessionId: string, cwd: string, recoverHost?: boolean) => Promise<LoadSessionResponse>
  sessionTranscript: (sessionId: string, cursor: number, snapshotId: string) => Promise<SessionPage>
  /** The server's sessions, newest first, a page at a time; only those in
   * `cwd`, and in `space` and the spaces in it, when they are given. */
  listSessions: (cursor?: string, cwd?: string, archived?: boolean, space?: SpaceId) => Promise<ListSessionsResponse>
  prompt: (
    sessionId: string,
    promptId: string,
    content: ContentBlock[],
    steer: boolean,
    messageId?: string,
    queued?: QueuedDelivery,
    planChoice?: PlanChoice
  ) => Promise<PromptResponse>
  cancel: (sessionId: string) => Promise<void>
  /** Closes a session for every client, which lets go of its lease. */
  closeSession: (sessionId: string) => Promise<unknown>
  /** Stops a session this channel runs, then deletes it from the server's store. */
  deleteSession: (sessionId: string) => Promise<unknown>
  setConfigOption: (
    sessionId: string,
    configId: string,
    value: string
  ) => Promise<SetSessionConfigOptionResponse>
  /** Settles with the socket's close code once it has closed. */
  closed: Promise<number>
  close: () => void
}

function identity(params: unknown): unknown {
  return params
}

export function connectAcp(socket: AcpSocket, events: AcpEvents): AcpChannel {
  let features: string[] = []
  const deleting = new Map<string, { hostEnded: boolean }>()
  // ACP v1 reads one frame per await, then walks registered handlers with one
  // await per handler. Keep these synchronous transcript handlers adjacent:
  // with a handler between them, the next frame can overtake its host.
  const app = client({ name: CLIENT_NAME })
    .onNotification(SESSION_DELIVERY, identity, ({ params }) => {
      const parsed = deliveryNoticeSchema.safeParse(params)
      if (parsed.success) events.delivery?.(parsed.data)
    })
    .onNotification(MODELS_CHANGED, identity, ({ params }) => {
      const catalog = readCatalog(params)
      if (catalog) events.models(catalog)
    })
    .onNotification("_caudra/event", identity, ({ params }) => {
      const seen = runSeenSchema.safeParse(params)
      if (seen.success && seen.data.runId != null) events.runSeen?.(seen.data.sessionId, seen.data.runId)
      const parsed = structuredEventNotificationSchema.safeParse(params)
      if (parsed.success) events.structured?.(parsed.data)
      if (seen.success && (!parsed.success || ("type" in parsed.data.event && RUNTIME_SHARED.has(parsed.data.event.type)))) events.runtime?.(seen.data.sessionId, seen.data.event)
    })
    .onNotification("session/update", ({ params }) => {
      const runId = runIdOf(params._meta)
      if (runId !== null) events.runSeen?.(params.sessionId, runId)
      events.update(params)
    })
    // SDK dispatch awaits each registered handler, so refusal must precede the re-sent ask handlers.
    .onNotification(REQUEST_REFUSED, identity, ({ params }) => {
      const parsed = refusedRequestSchema.safeParse(params)
      if (parsed.success) events.refused?.(parsed.data)
    })
    .onRequest("session/request_permission", ({ params, requestId, signal }) =>
      events.ask(
        params.sessionId,
        {
          kind: "permission",
          requestId,
          toolCall: params.toolCall,
          options: params.options,
          replaced: isReplaced(params._meta),
        },
        signal
      ) as Promise<RequestPermissionResponse>
    )
    .onRequest("elicitation/create", ({ params, requestId, signal }) => {
      if (params.mode !== "form" || !("sessionId" in params)) {
        return { action: "cancel" }
      }
      const form = params as ElicitationFormMode & ElicitationSessionScope & { message: string }
      return events.ask(
        form.sessionId,
        {
          kind: "form",
          requestId,
          message: form.message,
          schema: form.requestedSchema,
          replaced: isReplaced(params._meta),
        },
        signal
      ) as Promise<CreateElicitationResponse>
    })
    .onNotification(TURN_STARTED, identity, ({ params }) => {
      const notice = turnNotice(params)
      if (notice) events.turnStarted(notice)
    })
    .onNotification(TURN_ENDED, identity, ({ params }) => {
      const notice = turnNotice(params)
      if (notice) events.turnEnded(notice)
    })
    .onNotification(REQUEST_RESOLVED, identity, ({ params }) => {
      const requestId = resolvedRequest(params)
      if (requestId !== null) events.resolved(requestId)
    })
    .onNotification(SESSION_CLOSED, identity, ({ params }) => {
      const notice = closedNotice(params)
      if (notice) events.sessionClosed(notice)
    })
    .onNotification(SESSION_HOST_ENDED, identity, ({ params }) => {
      const sessionId = noticedSession(params)
      if (sessionId === null) return
      const pending = deleting.get(sessionId)
      if (pending) pending.hostEnded = true
      else events.hostEnded(sessionId)
    })
    .onNotification(SESSION_UNSHOWN, identity, ({ params }) => {
      const sessionId = noticedSession(params)
      if (sessionId !== null) events.unshown(sessionId)
    })
    .onNotification(INTERRUPTION_ENDED, identity, ({ params }) => {
      const sessionId = noticedSession(params)
      if (sessionId !== null) events.interruptionEnded(sessionId)
    })
    .onRequest(NATIVE_QUESTION, identity, ({ params, requestId, signal }) => {
      const parsed = nativeQuestionSchema.safeParse(params)
      if (!parsed.success) {
        return new Promise<NativeAnswer>((resolve) => signal.addEventListener("abort", () => resolve(questionReply(null))))
      }
      const { sessionId, question, subagentId, _meta } = parsed.data
      return events.ask(
        sessionId,
        {
          kind: "question",
          requestId,
          nativeId: question.request_id,
          message: question.source?.message ?? question.questions[0]?.question ?? "",
          questions: question.questions,
          source: question.source ?? null,
          subagentId: subagentId ?? null,
          replaced: isReplaced(_meta),
          ...(question.call_id === undefined ? {} : { callId: question.call_id }),
          ...(question.delivery === undefined ? {} : { delivery: question.delivery }),
        },
        signal
      )
    })
    .onRequest(EDITOR_SAVE, identity, async ({ params }) => {
      const parsed = editorSaveSchema.safeParse(params)
      if (!parsed.success) return {}
      const { paths, named, file } = parsed.data
      await events.saveEditors?.(paths, named === undefined || file === undefined ? undefined : { named, file })
      return {}
    })
    .onNotification(APPS_OPEN, identity, ({ params }) => {
      const parsed = appsOpenSchema.safeParse(params)
      if (parsed.success) events.openApp?.(parsed.data.name, parsed.data.sessionId)
    })
    .onNotification(COMPUTERS_OPEN, identity, ({ params }) => {
      const parsed = computersOpenSchema.safeParse(params)
      if (!parsed.success) return
      const { computer, sessionId, node } = parsed.data
      if ("terminal" in parsed.data) events.openComputerTerminal?.(parsed.data.terminal, computer, sessionId, node)
      else events.openComputerDesktop?.(computer, sessionId, node)
    })
    .onNotification(QUESTION_RESOLVED, identity, ({ params }) => {
      const parsed = questionResolvedSchema.safeParse(params)
      if (parsed.success) events.questionResolved?.(parsed.data)
    })
    .onNotification(PERMISSION_RESOLVED, identity, ({ params }) => {
      const parsed = permissionResolvedSchema.safeParse(params)
      if (parsed.success) events.permissionResolved?.(parsed.data)
    })
    .onNotification(SESSION_BOUNDARY, identity, ({ params }) => {
      const parsed = boundarySchema.safeParse(params)
      if (parsed.success) events.boundary?.(parsed.data)
    })
    .onNotification(REVERT_PENDING, identity, ({ params }) => {
      const parsed = revertPendingSchema.safeParse(params)
      if (parsed.success) events.revertPending?.(parsed.data.sessionId, parsed.data.pending)
    })
    .onNotification(GOAL_STATE, identity, ({ params }) => {
      const parsed = goalStateChangedSchema.safeParse(params)
      if (parsed.success) events.goalState?.(parsed.data)
    })
    .onNotification(QUEUE_CHANGED, identity, ({ params }) => {
      const parsed = ownerQueueChangedSchema.safeParse(params)
      if (!parsed.success) return
      const { sessionId, ...queue } = parsed.data
      events.ownerQueue?.(sessionId, queue)
    })
    .onNotification(TASK_QUEUE_CHANGED, identity, ({ params }) => {
      const parsed = taskQueueChangedSchema.safeParse(params)
      if (parsed.success) events.taskQueue?.(parsed.data)
    })
    .onNotification("_caudra/session/rewound", identity, ({ params }) => {
      const parsed = rewoundSchema.safeParse(params)
      if (parsed.success) events.rewound?.(parsed.data.sessionId, parsed.data.messageId)
    })
  for (const method of CHILD_WORK_METHODS) {
    app.onNotification(method, identity, ({ params }) => {
      const report = subagentReport(params)
      if (report) events.subagent(report)
    })
  }
  for (const method of TASK_METHODS) {
    app.onNotification(method, identity, ({ params }) => {
      const parsed = taskReportSchema.safeParse(params)
      if (parsed.success) events.backgroundTask?.(parsed.data)
    })
  }
  app.onNotification(BTW_STARTED, identity, ({ params }) => {
    const parsed = btwStartedSchema.safeParse(params)
    if (parsed.success) events.btwStarted?.(parsed.data)
  })
  app.onNotification(BTW_UPDATE, identity, ({ params }) => {
    const parsed = btwUpdateSchema.safeParse(params)
    if (parsed.success) events.btwUpdate?.(parsed.data)
  })
  app.onNotification(BTW_ENDED, identity, ({ params }) => {
    const parsed = btwEndedSchema.safeParse(params)
    if (parsed.success) events.btwEnded?.(parsed.data)
  })
  app.onNotification(RENAMED_NOTIFICATION, identity, ({ params }) => {
    const parsed = renamedSchema.safeParse(params)
    if (parsed.success) events.sessionRenamed?.(parsed.data)
  })
  const connection = app.connect(socket.stream)
  const agent: ClientContext = connection.agent
  return {
    listTasks: async (sessionId) =>
      taskListResultSchema.parse(await agent.request("_caudra/task/list", { sessionId })),
    guideTask: async (sessionId, taskId, message, interrupt) =>
      taskGuideResultSchema.parse(await agent.request("_caudra/task/guide", { sessionId, taskId, message, interrupt })),
    backgroundTask: async (sessionId, taskId) =>
      taskBackgroundResultSchema.parse(await agent.request("_caudra/task/background", { sessionId, taskId })),
    taskOutput: async (sessionId, target) => taskOutputSchema.parse(await agent.request(TASK_OUTPUT, { sessionId, ...target })),
    stopShell: async (sessionId, call) => {
      shellStopResultSchema.parse(await agent.request(SHELL_STOP, { sessionId, ...call }))
    },
    backgroundShell: async (sessionId, call) =>
      shellBackgroundResultSchema.parse(await agent.request(SHELL_BACKGROUND, { sessionId, ...call })).taskId,
    taskTranscript: async (sessionId, taskId, cursor, held = {}) =>
      taskTranscriptResultSchema.parse(
        await agent.request("_caudra/task/transcript", {
          includeUnreadGuidance: true,
          sessionId, taskId, ...(held.invocationId === undefined ? {} : { invocationId: held.invocationId }), ...(cursor === "end" ? { from: "end" } : { cursor }),
          ...(held.snapshotId === undefined ? {} : { snapshotId: held.snapshotId }), ...(held.have?.length ? { have: held.have } : {}),
        })
      ),
    ownerQueue: async (sessionId) => ownerQueueSchema.parse(await agent.request(QUEUE_LIST, { sessionId })),
    changeOwnerQueue: async (sessionId, expectedRevision, { kind, ...change }) =>
      queueMutationSchema.parse(await agent.request(`_caudra/queue/${kind}`, { sessionId, expectedRevision, ...change })),
    queueEntry: async (sessionId, id) => queueEntrySchema.parse(await agent.request(QUEUE_GET, { sessionId, id })).prompt,
    taskQueues: async (sessionId) => taskQueueListSchema.parse(await agent.request(TASK_QUEUE_LIST, { sessionId })).tasks,
    changeTaskQueue: async (sessionId, taskId, expectedRevision, { kind, ...change }) =>
      taskQueueMutationSchema.parse(await agent.request(`_caudra/task/queue/${kind}`, { sessionId, taskId, expectedRevision, ...change })),
    control: (sessionId, method, params) => agent.request(method, { sessionId, ...params }),
    cancelRun: async (sessionId, runId) =>
      cancelOutcome(await agent.request(SESSION_CANCEL, { sessionId, ...(runId === null ? {} : { _meta: { caudra: { runId } } }) })),
    btwAsk: async (sessionId, question, newThread, taskId, clarify, purpose) =>
      btwAskedSchema.parse(
        await agent.request(BTW_ASK, {
          sessionId,
          question,
          ...(newThread ? { newThread } : {}),
          ...(taskId === undefined ? {} : { taskId }),
          ...(clarify === undefined ? {} : { clarify: { context: clarify, ...(purpose && "suggest" in purpose && { questions: purpose.suggest }) } }),
          ...(purpose && ("suggest" in purpose ? { suggest: true } : purpose)),
        }),
      ),
    btwCancel: async (sessionId, runId) =>
      btwCancelledSchema.parse(await agent.request(BTW_CANCEL, { sessionId, ...(runId === undefined ? {} : { runId }) })).cancelled,
    composeChangeRequest: async (request, signal) => z.object({ title: z.string(), body: z.string() }).parse(await agent.request("_caudra/changeRequest/compose", request, { cancellationSignal: signal })),
    sessionChanges: async (sessionId, request) =>
      changesPageSchema.parse(await agent.request(SESSION_CHANGES, { sessionId, ...request })),
    changeDiff: async (sessionId, messageId, path) =>
      changeDiffSchema.parse(await agent.request(SESSION_CHANGES_DIFF, { sessionId, messageId, path })),
    editDiff: async (request) => changeViewSchema.parse(await agent.request(DIFF, request)),
    mcpResources: async (sessionId) => mcpResourcesSchema.parse(await agent.request(MCP_RESOURCES, { sessionId })),
    mcpRead: async (sessionId, server, uri) =>
      mcpReadSchema.parse(await agent.request(MCP_RESOURCE_READ, { sessionId, server, uri })),
    estimateTokens: async (sessionId, items) => tokenEstimateSchema.parse(await agent.request(TOKENS_ESTIMATE, { sessionId, items })),
    favoriteModel: async (modelId, favorite) =>
      readCatalog(await agent.request("_caudra/models/favorite", { modelId, favorite })),
    rewind: async (sessionId, messageId) =>
      rewindSchema.parse(await agent.request("_caudra/session/rewind", { sessionId, messageId })).prompt,
    retry: (sessionId) => agent.request("_caudra/session/retry", { sessionId }),
    forkSession: async (params) => forkedSchema.parse(await agent.request(params.messageId || params.at ? FORK_METHOD : "session/fork", params)),
    renameSession: async (params) => renameResultSchema.parse(await agent.request(RENAME_METHOD, params)),
    supportsSessionRename: () => features.includes(RENAME_FEATURE),
    supportsSessionArrangement: () => features.includes(ARRANGEMENT_FEATURE),
    outputPage: async (sessionId, toolCallId, handle, offset, limit) =>
      outputPageSchema.parse(await agent.request("_caudra/tool/output", { sessionId, toolCallId, handle, offset, limit })),
    stopChild: (sessionId, id, kind) => kind === "subagent"
      ? agent.request("_caudra/subagent/cancel", { sessionId, subagentId: id })
      : agent.request("_caudra/task/kill", { sessionId, taskId: id }),
    initialize: async () => {
      const initialized: InitializeResponse = await agent.request("initialize", {
        protocolVersion: PROTOCOL_VERSION,
        clientCapabilities: {
          ...CLIENT_CAPABILITIES,
          _meta: { ...CLIENT_CAPABILITIES._meta, ...(events.openApp && { [CLIENT_APPS_OPEN]: true }), ...(events.openComputerTerminal && { [CLIENT_COMPUTERS_OPEN]: true }), ...(events.openComputerDesktop && { [CLIENT_COMPUTER_DESKTOPS_OPEN]: true }) },
        },
        clientInfo: { name: CLIENT_NAME, title: CLIENT_TITLE, version: CLIENT_VERSION },
      })
      const catalog = readCatalog(initialized._meta?.caudra)
      features = sessionFeatures(initialized.agentCapabilities?._meta)
      if (catalog) events.models(catalog)
      events.features?.(serverFeatures(initialized))
      return initialized
    },
    listModels: async () => readCatalog(await agent.request(MODELS_LIST, {})),
    newSession: (cwd, model, mode, space) => {
      const caudra = { ...(model === undefined ? {} : { model }), ...(mode === undefined ? {} : { mode }), ...(space === undefined ? {} : { space }) }
      return agent.request("session/new", { cwd, mcpServers: [], ...(Object.keys(caudra).length === 0 ? {} : { _meta: { caudra } }) })
    },
    sessionDefaults: async (cwd) => sessionDefaultsSchema.parse(await agent.request(SESSION_DEFAULTS, { cwd })),
    loadSession: (sessionId, cwd, recoverHost) =>
      agent.request("session/load", { sessionId, cwd, mcpServers: [], _meta: { caudra: { transcript: { tail: true }, ...(recoverHost && { recoverHost }) } } }),
    sessionTranscript: async (sessionId, cursor, snapshotId) =>
      sessionTranscriptResultSchema.parse(await agent.request(SESSION_TRANSCRIPT, { sessionId, cursor, snapshotId })),
    listSessions: (cursor, cwd, archived, space) => {
      const caudra = { ...(archived ? { archived } : {}), ...(space === undefined ? {} : { space }) }
      return agent.request("session/list", { ...(cursor === undefined ? {} : { cursor }), ...(cwd === undefined ? {} : { cwd }), ...(Object.keys(caudra).length === 0 ? {} : { _meta: { caudra } }) })
    },
    prompt: (sessionId, promptId, content, steer, messageId, queued, planChoice) =>
      agent.request("session/prompt", {
        sessionId,
        prompt: content,
        _meta: {
          promptId,
          caudra: {
            ...(messageId ? { messageId } : {}),
            ...(queued ? { delivery: queued } : steer ? { delivery: STEER_DELIVERY } : {}),
            ...(planChoice ? { planChoice } : {})
          }
        }
      }),
    cancel: (sessionId) => agent.notify("session/cancel", { sessionId }),
    closeSession: (sessionId) => agent.request(SESSION_CLOSE, { sessionId }),
    deleteSession: async (sessionId) => {
      const pending = { hostEnded: false }
      deleting.set(sessionId, pending)
      try {
        return await agent.request(SESSION_DELETE, { sessionId })
      } catch (error) {
        if (pending.hostEnded) events.hostEnded(sessionId)
        throw error
      } finally {
        deleting.delete(sessionId)
      }
    },
    setConfigOption: (sessionId, configId, value) =>
      agent.request("session/set_config_option", { sessionId, configId, value }),
    closed: socket.closed,
    close: () => {
      connection.close()
      socket.close()
    },
  }
}
