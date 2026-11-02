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
} from "@/acp/meta"
import type { AcpSocket } from "@/acp/socket"
import {
  queueSchema,
  queueChangedSchema,
  rewoundSchema,
  rewindSchema,
  serverFeatures,
  type QueueItem,
  type QueueChange
} from "@/acp/composer"
import {
  CHILD_WORK_METHODS,
  CLIENT_CAPABILITIES,
  INTERRUPTION_ENDED,
  MODELS_LIST,
  MODELS_CHANGED,
  REQUEST_RESOLVED,
  REQUEST_REFUSED,
  SESSION_CLOSE,
  SESSION_CLOSED,
  SESSION_READ,
  SESSION_UNFOLLOW,
  SESSION_UNSHOWN,
  STEER_DELIVERY,
  TURN_ENDED,
  TURN_STARTED,
} from "@/acp/wire"
import type { Ask, RequestId } from "@/chat/types"
import { readCatalog, type ModelCatalog } from "@/composer/catalog"
import { outputPageSchema, structuredEventNotificationSchema, type OutputPage, type StructuredNotification } from "@/acp/structured"
import { TASK_METHODS, taskReportSchema, type TaskReport } from "@/acp/tasks"
import { FORK_METHOD, RENAME_METHOD, RENAME_FEATURE, ARRANGEMENT_FEATURE, RENAMED_NOTIFICATION, sessionFeatures, type ForkParams, type RenameParams } from "@/sessions/rename"
import { taskGuideResultSchema, taskListResultSchema, taskTranscriptResultSchema } from "@/sessions/meta"
import { BTW_ASK, BTW_CANCEL, BTW_ENDED, BTW_UPDATE, btwAskedSchema, btwCancelledSchema, btwEndedSchema, btwUpdateSchema, type BtwEnded, type BtwUpdate } from "@/acp/btw"
import { SESSION_CHANGES, SESSION_CHANGES_DIFF, changeDiffSchema, changesPageSchema, type ChangeDiff, type ChangesPage, type ChangesRequest } from "@/acp/changes"
import { MCP_RESOURCES, MCP_RESOURCE_READ, mcpReadSchema, mcpResourcesSchema, type McpRead, type McpResources } from "@/acp/mcp"
import type { Guidance, TaskList, TranscriptPage, TranscriptPosition } from "@/orchestration/model"

const CLIENT_NAME = "caudra-web"
const CLIENT_TITLE = "Caudra web"
const renamedSchema = z.object({ sessionId: z.string(), title: z.string() })
const renameResultSchema = z.object({ title: z.string() })
const forkedSchema = z.object({ sessionId: z.string() })
const refusedRequestSchema = z.object({ sessionId: z.string(), requestId: z.union([z.string(), z.number(), z.null()]), kind: z.literal("paused"), message: z.string() })
const CLIENT_VERSION = "0"

/** What the agent tells the page, each call one frame in arrival order. */
export interface AcpEvents {
  queueChanged?: (sessionId: string, items: QueueItem[]) => void
  rewound?: (sessionId: string, messageId: string) => void
  features?: (features: string[]) => void
  sessionRenamed?: (params: RenameParams) => void
  structured?: (notification: StructuredNotification) => void
  backgroundTask?: (notification: TaskReport) => void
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
  /** Part of the session's turn could not be routed to the browser. */
  unshown: (sessionId: string) => void
  /** A run started, so what a restart cut off no longer describes the
   * session. */
  interruptionEnded: (sessionId: string) => void
}

export type AskAnswer = RequestPermissionResponse | CreateElicitationResponse

/** The requests the chat sends over one socket. */
export interface AcpChannel {
  listTasks: (sessionId: string) => Promise<TaskList>
  guideTask: (sessionId: string, taskId: string, message: string, interrupt: boolean) => Promise<Guidance>
  taskTranscript: (sessionId: string, taskId: string, cursor: TranscriptPosition) => Promise<TranscriptPage>
  listQueue: (sessionId: string) => Promise<QueueItem[]>
  btwAsk: (sessionId: string, question: string, newThread: boolean) => Promise<string>
  btwCancel: (sessionId: string) => Promise<boolean>
  sessionChanges: (sessionId: string, request: ChangesRequest) => Promise<ChangesPage>
  changeDiff: (sessionId: string, messageId: string, path: string) => Promise<ChangeDiff>
  mcpResources: (sessionId: string) => Promise<McpResources>
  mcpRead: (sessionId: string, server: string, uri: string) => Promise<McpRead>
  changeQueue: (sessionId: string, change: QueueChange) => Promise<unknown>
  favoriteModel: (modelId: string, favorite: boolean) => Promise<ModelCatalog | null>
  rewind: (sessionId: string, messageId: string) => Promise<ContentBlock[]>
  retry: (sessionId: string) => Promise<unknown>
  forkSession: (params: ForkParams) => Promise<{ sessionId: string }>
  renameSession: (params: RenameParams) => Promise<{ title: string }>
  supportsSessionRename: () => boolean
  supportsSessionArrangement: () => boolean
  outputPage: (sessionId: string, toolCallId: string, handle: string, offset: number, limit: number) => Promise<OutputPage>
  stopChild: (sessionId: string, id: string, kind: "subagent" | "task") => Promise<unknown>
  listModels: () => Promise<ModelCatalog | null>
  initialize: () => Promise<InitializeResponse>
  /** Opens a session in `cwd`, on `model` when given, else the server's default. */
  newSession: (cwd: string, model?: string) => Promise<NewSessionResponse>
  loadSession: (sessionId: string, cwd: string) => Promise<LoadSessionResponse>
  /** The server's sessions, newest first, a page at a time; only those in
   * `cwd` when it is given. */
  listSessions: (cursor?: string, cwd?: string, archived?: boolean) => Promise<ListSessionsResponse>
  /** Replays a stored session without opening it, so one another process
   * holds still shows, then follows what that process does with it; `cwd`
   * places a session that recorded no directory. */
  readSession: (sessionId: string, cwd: string) => Promise<unknown>
  /** Stops following a session read here. */
  unfollow: (sessionId: string) => Promise<unknown>
  prompt: (
    sessionId: string,
    promptId: string,
    content: ContentBlock[],
    steer: boolean,
    messageId?: string,
    queue?: boolean
  ) => Promise<PromptResponse>
  cancel: (sessionId: string) => Promise<void>
  /** Closes a session for every client, which lets go of its lease. */
  closeSession: (sessionId: string) => Promise<unknown>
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
  const app = client({ name: CLIENT_NAME })
    .onNotification("_caudra/event", identity, ({ params }) => {
      const parsed = structuredEventNotificationSchema.safeParse(params)
      if (parsed.success) events.structured?.(parsed.data)
    })
    .onNotification(MODELS_CHANGED, identity, ({ params }) => {
      const catalog = readCatalog(params)
      if (catalog) events.models(catalog)
    })
    .onNotification("session/update", ({ params }) => events.update(params))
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
    .onNotification(SESSION_UNSHOWN, identity, ({ params }) => {
      const sessionId = noticedSession(params)
      if (sessionId !== null) events.unshown(sessionId)
    })
    .onNotification(INTERRUPTION_ENDED, identity, ({ params }) => {
      const sessionId = noticedSession(params)
      if (sessionId !== null) events.interruptionEnded(sessionId)
    })
    .onNotification("_caudra/queue/changed", identity, ({ params }) => {
      const parsed = queueChangedSchema.safeParse(params)
      if (parsed.success) events.queueChanged?.(parsed.data.sessionId, parsed.data.items)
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
    taskTranscript: async (sessionId, taskId, cursor) =>
      taskTranscriptResultSchema.parse(await agent.request("_caudra/task/transcript", { sessionId, taskId, ...(cursor === "end" ? { from: "end" } : { cursor }) })),
    listQueue: async (sessionId) =>
      queueSchema.parse(await agent.request("_caudra/queue/list", { sessionId })).items,
    btwAsk: async (sessionId, question, newThread) =>
      btwAskedSchema.parse(await agent.request(BTW_ASK, { sessionId, question, ...(newThread ? { newThread } : {}) })).asideId,
    btwCancel: async (sessionId) => btwCancelledSchema.parse(await agent.request(BTW_CANCEL, { sessionId })).cancelled,
    sessionChanges: async (sessionId, request) =>
      changesPageSchema.parse(await agent.request(SESSION_CHANGES, { sessionId, ...request })),
    changeDiff: async (sessionId, messageId, path) =>
      changeDiffSchema.parse(await agent.request(SESSION_CHANGES_DIFF, { sessionId, messageId, path })),
    mcpResources: async (sessionId) => mcpResourcesSchema.parse(await agent.request(MCP_RESOURCES, { sessionId })),
    mcpRead: async (sessionId, server, uri) =>
      mcpReadSchema.parse(await agent.request(MCP_RESOURCE_READ, { sessionId, server, uri })),
    changeQueue: (sessionId, { kind, ...change }) =>
      agent.request(`_caudra/queue/${kind}`, { sessionId, ...change }),
    favoriteModel: async (modelId, favorite) =>
      readCatalog(await agent.request("_caudra/models/favorite", { modelId, favorite })),
    rewind: async (sessionId, messageId) =>
      rewindSchema.parse(await agent.request("_caudra/session/rewind", { sessionId, messageId })).prompt,
    retry: (sessionId) => agent.request("_caudra/session/retry", { sessionId }),
    forkSession: async (params) => forkedSchema.parse(await agent.request(params.messageId ? FORK_METHOD : "session/fork", params)),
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
        clientCapabilities: CLIENT_CAPABILITIES,
        clientInfo: { name: CLIENT_NAME, title: CLIENT_TITLE, version: CLIENT_VERSION },
      })
      const catalog = readCatalog(initialized._meta?.caudra)
      features = sessionFeatures(initialized.agentCapabilities?._meta)
      if (catalog) events.models(catalog)
      events.features?.(serverFeatures(initialized))
      return initialized
    },
    listModels: async () => readCatalog(await agent.request(MODELS_LIST, {})),
    newSession: (cwd, model) =>
      agent.request("session/new", { cwd, mcpServers: [], ...(model === undefined ? {} : { _meta: { caudra: { model } } }) }),
    loadSession: (sessionId, cwd) =>
      agent.request("session/load", { sessionId, cwd, mcpServers: [] }),
    listSessions: (cursor, cwd, archived) => agent.request("session/list", { ...(cursor === undefined ? {} : { cursor }), ...(cwd === undefined ? {} : { cwd }), ...(archived ? { _meta: { caudra: { archived: true } } } : {}) }),
    readSession: (sessionId, cwd) => agent.request(SESSION_READ, { sessionId, cwd, follow: true }),
    unfollow: (sessionId) => agent.request(SESSION_UNFOLLOW, { sessionId }),
    prompt: (sessionId, promptId, content, steer, messageId, queue = false) =>
      agent.request("session/prompt", {
        sessionId,
        prompt: content,
        _meta: {
          promptId,
          caudra: {
            ...(messageId ? { messageId } : {}),
            ...(queue ? { delivery: "queue" } : steer ? { delivery: STEER_DELIVERY } : {})
          }
        }
      }),
    cancel: (sessionId) => agent.notify("session/cancel", { sessionId }),
    closeSession: (sessionId) => agent.request(SESSION_CLOSE, { sessionId }),
    setConfigOption: (sessionId, configId, value) =>
      agent.request("session/set_config_option", { sessionId, configId, value }),
    closed: socket.closed,
    close: () => {
      connection.close()
      socket.close()
    },
  }
}
