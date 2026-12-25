import { z } from "zod"

import { ADMISSIONS, DELIVERIES, QUEUE_LANES, QUEUE_REFUSALS, QUEUED_MODES, revertAnchorSchema } from "../acp/controls"
import { taskCardSchema } from "../acp/structured"
import { documentSchema } from "../media/schema"

/** `_meta.caudra.delivery` of a prompt sent while a turn runs: a steer joins
 * the turn, a queued prompt waits for a turn of its own. */
export const DELIVERY_STEER = "steer"
export const DELIVERY_QUEUE = "queue"
export const DELIVERY_INTERRUPT = "interrupt"

export const MODELS_FAVORITE = "_caudra/models/favorite"
export const QUEUE_LIST = "_caudra/queue/list"
export const QUEUE_EDIT = "_caudra/queue/edit"
export const QUEUE_REMOVE = "_caudra/queue/remove"
export const QUEUE_MOVE = "_caudra/queue/move"
export const QUEUE_CHANGED = "_caudra/queue/changed"
export const SESSION_REWIND = "_caudra/session/rewind"
export const SESSION_REWOUND = "_caudra/session/rewound"
export const SESSION_FORK_BEFORE = "_caudra/session/fork"
export const TASK_GUIDE = "_caudra/task/guide"
export const TASK_LIST = "_caudra/task/list"
export const TASK_TRANSCRIPT = "_caudra/task/transcript"
export const SESSION_TRANSCRIPT = "_caudra/session/transcript"
export const SESSION_TRANSCRIPT_FEATURE = "session/transcript"
export const MAX_HAVE_IDS = 256
export const MAX_HAVE_ID_BYTES = 256

/** Extensions the browser understands, negotiated at initialize or per session. */
export const FEATURES = [
  "queue", "queue/messageId", "queue/place", "queue/send", "queue/replace", "queue/details", "queue/content",
  "session/fork", "session/rewind", "session/retry", "session/rename", "session/revertAt",
  "session/list/arrangement", "models/favorite", "task/guide", "task/list", "task/transcript", "prompt/pdf",
  "task/transcript/tail", "btw", "btw/shared", "session/changes", "mcp/resources", "session/new/model", "session/new/mode",
  "diff", "changeRequestCompose", "prompt/planChoice", "task/background", "goal/state",
  "session/observe", "tokens/estimate", "task/output", "shell/control", SESSION_TRANSCRIPT_FEATURE,
] as const
export type Feature = (typeof FEATURES)[number]

const count = z.number().int().nonnegative()
const extras = { annotations: z.json().optional(), _meta: z.record(z.string(), z.json()).optional() }

export const contentBlockSchema = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("text"), text: z.string(), ...extras }),
  z.strictObject({ type: z.literal("image"), data: z.string(), mimeType: z.string(), uri: z.string().nullish(), ...extras }),
  z.strictObject({
    type: z.literal("resource_link"), uri: z.string(), name: z.string(), title: z.string().nullish(),
    description: z.string().nullish(), mimeType: z.string().nullish(), size: count.nullish(), ...extras,
  }),
  z.strictObject({
    type: z.literal("resource"),
    resource: z.union([
      z.strictObject({ uri: z.string(), text: z.string(), mimeType: z.string().nullish(), _meta: extras._meta }),
      z.strictObject({ uri: z.string(), blob: z.string(), mimeType: z.string().nullish(), _meta: extras._meta }),
    ]),
    ...extras,
  }),
])
const prompt = z.array(contentBlockSchema)

/** Where the user placed a session: pinned sessions list first, lowest
 * `pinOrder` first, and archived ones only when asked for. */
export const sessionArrangementSchema = z.strictObject({
  pinned: z.boolean(),
  pinOrder: z.number().int().nullable(),
  /** Unix seconds. */
  archivedAt: count.nullable(),
})
const arrangement = sessionArrangementSchema.shape
export type SessionArrangement = z.infer<typeof sessionArrangementSchema>

/** The body of `PATCH /api/n/<node>/sessions/{id}`; a field left out stays. */
export const sessionChangeSchema = z.strictObject({
  pinned: z.boolean().optional(),
  pinOrder: z.number().int().optional(),
  archived: z.boolean().optional(),
  title: z.string().optional(),
})
export type SessionChange = z.infer<typeof sessionChangeSchema>

/** What a change answers: the title it set, if any, and where the session now sits. */
export const sessionPlacementSchema = z.strictObject({ id: z.string(), title: z.string().optional(), ...arrangement })
export type SessionPlacement = z.infer<typeof sessionPlacementSchema>

export const groupedSessionSchema = z.strictObject({
  id: z.string(), cwd: z.string(), title: z.string(), name: z.string(), updatedAt: z.string().optional(),
  model: z.string().optional(), firstPrompt: z.string().nullable(), lastPrompt: z.string().nullable(),
  lastReply: z.string().optional(), space: z.string().nullish(), ...arrangement,
})
export const sessionPageSchema = z.strictObject({
  sessions: z.array(groupedSessionSchema), nextCursor: z.string().nullable(),
})

/** `params` of `session/list`: `_meta.caudra.archived: true` lists the
 * archived sessions alone; without it they stay hidden. `space` lists only
 * the sessions of that space and of the spaces inside it. */
export const sessionListRequestSchema = z.strictObject({
  cwd: z.string().optional(),
  cursor: z.string().optional(),
  _meta: z.strictObject({
    caudra: z.strictObject({ archived: z.boolean().optional(), space: z.string().optional() }),
  }).optional(),
})

/** One `session/list` entry: pinned sessions first by `pinOrder`, then the
 * rest newest first. `archivedAt` is RFC 3339 here, unlike the REST rows.
 * `space` is as in a session's status. */
export const listedSessionSchema = z.strictObject({
  sessionId: z.string(), cwd: z.string(), title: z.string().nullish(), updatedAt: z.string().nullish(),
  _meta: z.strictObject({
    caudra: z.strictObject({
      model: z.string(), firstPrompt: z.string().nullable(), lastPrompt: z.string().nullable(),
      lastReply: z.string().nullish(), pinned: z.boolean(), pinOrder: z.number().int().nullable(), archivedAt: z.string().nullable(),
      space: z.string().nullish(),
    }),
  }),
})
export const sessionListSchema = z.strictObject({
  sessions: z.array(listedSessionSchema), nextCursor: z.string().nullish(),
})

const sessionMatchSchema = z.strictObject({
  id: z.string(), title: z.string(), cwd: z.string(),
  snippet: z.array(z.strictObject({ text: z.string(), matched: z.boolean() })),
  time: z.string(), space: z.string().nullish(), ...arrangement,
})
export const sessionSearchSchema = z.strictObject({
  matches: z.array(sessionMatchSchema), indexing: z.boolean(),
})

/** `agentCapabilities._meta.caudra` of the `initialize` answer. `features`
 * keeps names this build does not know, for a newer server. */
export const agentExtensionsSchema = z.strictObject({
  steering: z.boolean(), childWork: z.boolean(), childSessions: z.boolean().optional(), features: z.array(z.string()).optional(),
})

/** `_caudra/models/list` and `_caudra/models/changed`, where a model the user
 * starred carries `favorite: true` and the rest leave it out. */
export const favoriteCatalogSchema = z.strictObject({
  defaultModel: z.string(),
  models: z.array(z.strictObject({
    id: z.string(), name: z.string(), provider: z.string(), providerName: z.string().optional(), contextWindow: count,
    efforts: z.array(z.string()), defaultEffort: z.string().optional(), fast: z.boolean(), favorite: z.literal(true).optional(),
  })),
})
export const favoriteParamsSchema = z.strictObject({ modelId: z.string(), favorite: z.boolean() })

/** `_meta` of a `session/prompt`: the id its turn's updates carry, how it is
 * delivered while a turn runs, and the id its message is stored under. */
export const promptMetaSchema = z.strictObject({
  promptId: z.string().optional(),
  caudra: z.strictObject({
    delivery: z.enum([DELIVERY_STEER, DELIVERY_QUEUE, DELIVERY_INTERRUPT]).optional(),
    messageId: z.string().optional(),
  }).optional(),
})
export const queuedPromptSchema = z.strictObject({ sessionId: z.string(), prompt, _meta: promptMetaSchema })

/** A queue entry; `messageId` is what its message is stored under once it
 * runs, the one its client named or one the server picked, and the id the
 * `user_message_chunk` echoing it to every connection carries. */
export const queueEntrySchema = z.strictObject({
  id: count, messageId: z.string().nullable(), lane: z.enum(QUEUE_LANES),
  controller: z.strictObject({ id: z.string(), label: z.string() }).nullable(), summary: z.string(), editing: z.boolean(),
  mode: z.enum(QUEUED_MODES).nullable().optional(),
  attachments: z.strictObject({ images: count, documents: count, commits: count, mentions: count }).optional(),
})
export const queueListSchema = z.strictObject({
  revision: count, delivery: z.enum(DELIVERIES), items: z.array(queueEntrySchema),
})
export const queueChangedSchema = queueListSchema.extend({ sessionId: z.string() })
/** What every change names: the session, and the revision it was listed at. */
const listed = { sessionId: z.string(), expectedRevision: count }
export const queueEditSchema = z.strictObject({ ...listed, id: count, prompt, replaceAttachments: z.boolean().optional() })
export const queueMoveSchema = z.strictObject({ ...listed, id: count, up: z.boolean() })
/** `before` is another entry of the same lane, or null for the end of the entry's own lane. */
export const queuePlaceSchema = z.strictObject({ ...listed, id: count, before: count.nullable() })
export const queueSendSchema = z.strictObject({ ...listed, id: count })
export const queueRemoveSchema = z.strictObject({ ...listed, id: count })
export const queueAdmissionSchema = z.strictObject({ ...listed, id: count, admission: z.enum(ADMISSIONS) })
export const queueDeliverySchema = z.strictObject({ ...listed, delivery: z.enum(DELIVERIES) })
/** `_caudra/queue/get` reads an entry without changing it, so it names no revision. */
export const queueGetSchema = z.strictObject({ sessionId: z.string(), id: count })
export const queueGetResultSchema = z.strictObject({ prompt: prompt.nullable() })
export const queueMutationSchema = z.strictObject({
  outcome: z.discriminatedUnion("status", [
    z.strictObject({ status: z.literal("applied") }),
    z.strictObject({ status: z.literal("notApplied"), reason: z.enum(QUEUE_REFUSALS).optional(), id: count.optional() }),
    z.strictObject({ status: z.literal("stale"), expectedRevision: count, actualRevision: count }),
  ]),
  queue: queueListSchema,
})

/** `_caudra/session/rename` of an open session as sent, and as
 * `_caudra/session/renamed` tells every connection, its title as stored:
 * whitespace runs folded to one space, refused when blank. */
export const renameSchema = z.strictObject({ sessionId: z.string(), title: z.string() })
export const renameResultSchema = z.strictObject({ title: z.string() })

/** A prompt as a `session/load` replay shows it: its text and images, then its
 * PDFs in one empty text chunk, sent to structured clients alone, whose
 * `_meta.caudra.documents` lists them; the bytes stay in the media store. A
 * live turn sends the same chunk once the PDFs are stored, after the echo. */
export const promptEchoSchema = z.array(z.strictObject({
  sessionUpdate: z.literal("user_message_chunk"), content: contentBlockSchema, messageId: z.string(),
  _meta: z.strictObject({
    caudra: z.strictObject({ documents: z.array(documentSchema), structuredOnly: z.literal(true) }),
  }).optional(),
}))

/** A rewind as sent, and as `_caudra/session/rewound` tells every connection. */
export const rewindSchema = z.strictObject({ sessionId: z.string(), messageId: z.string() })
/** The prompt a rewind took back, for the composer to edit. A line that only
 * links a file in the session's directory comes back as a `resource_link`,
 * and each PDF as the `application/pdf` blob `resource` it was sent as. */
export const rewindResultSchema = z.strictObject({ prompt })
/** `_caudra/session/retry`: the last prompt again, or `prompt` in its place.
 * Answered as `session/prompt` is, once the rerun turn ends. */
export const retrySchema = z.strictObject({
  sessionId: z.string(), prompt: prompt.optional(), _meta: promptMetaSchema.optional(),
})
export const forkBeforeSchema = z.strictObject({
  sessionId: z.string(), cwd: z.string(), mcpServers: z.array(z.json()),
  additionalDirectories: z.array(z.string()).optional(), messageId: z.string().optional(), at: revertAnchorSchema.optional(),
}).refine(({ messageId, at }) => (messageId === undefined) !== (at === undefined))

/** `_caudra/task/guide`: a message a running agent task reads at its next
 * step, or with `interrupt` the turn that replaces its current one. Every
 * structured connection hears it as a `task_guidance_queued` event. */
export const taskGuideSchema = z.strictObject({
  sessionId: z.string(), taskId: z.string(), message: z.string(), interrupt: z.boolean().optional(),
})
export const taskGuideResultSchema = z.strictObject({
  taskId: z.string(), state: z.string(), guidance: z.enum(["queued", "replacing"]),
})
/** `_caudra/task/background`: moves a running agent task out of the turn
 * waiting on it. Rely on the answer: the `task` call's update travels apart. */
export const taskBackgroundSchema = z.strictObject({ sessionId: z.string(), taskId: z.string() })
export const taskBackgroundResultSchema = z.discriminatedUnion("outcome", [
  z.strictObject({ outcome: z.literal("backgrounded") }),
  z.strictObject({ outcome: z.literal("cancelling") }),
  z.strictObject({ outcome: z.literal("not_running"), status: z.string() }),
])
export const sessionTranscriptSchema = z.strictObject({ sessionId: z.string(), cursor: count, snapshotId: z.string() })
export const sessionTranscriptMetaSchema = z.strictObject({
  total: count, start: count, end: count, prevCursor: count.nullable(), snapshotId: z.string(),
})
export const sessionTranscriptResultSchema = sessionTranscriptMetaSchema.extend({
  updates: z.array(z.looseObject({ sessionUpdate: z.string() })), snapshotChanged: z.boolean(),
})
export type SessionPage = z.infer<typeof sessionTranscriptResultSchema>
/** What a load answers of the tail it replayed, when the client asked for one. */
export const sessionLoadTailSchema = z.strictObject({
  _meta: z.strictObject({ caudra: z.strictObject({ transcript: sessionTranscriptMetaSchema }) }),
})

export const taskListSchema = z.strictObject({ sessionId: z.string() })
/** A session's tasks, running and recently settled.
 * A task a subagent started names that subagent's invocation in `owner`. */
export const taskListResultSchema = z.strictObject({
  tasks: z.array(taskCardSchema),
})
/** `cursor` is the first message the page shows; the start when both it
 * and `from` are absent. `from: "end"` reads the page holding the newest
 * message instead, and never comes with a cursor. `invocationId` reads that
 * run of the task, the newest when absent. A child session's request
 * also names the snapshot its held pages belong to, and the ids it holds
 * live and found on no page. */
export const taskTranscriptSchema = z.strictObject({
  sessionId: z.string(), taskId: z.string(), invocationId: z.string().optional(), cursor: count.optional(), from: z.literal("end").optional(),
  snapshotId: z.string().optional(), have: z.array(z.string()).max(MAX_HAVE_IDS).optional(), includeUnreadGuidance: z.boolean().optional(),
}).refine((request) => request.cursor === undefined || request.from === undefined, "name a cursor or read from the end, not both")
/** A page of a task's transcript as `session/update`s, as a load replays a
 * conversation, of the `total` messages saved. `nextCursor` is null on the
 * last page and `prevCursor` on the first. A session whose children have
 * sessions of their own also says which snapshot the page belongs to, the
 * span of message indexes it covers, which of `have` the snapshot holds and
 * which calls in it settled, and whether the task ended or its transcript
 * was thrown away. */
export const taskTranscriptResultSchema = z.strictObject({
  taskId: z.string(), invocationId: z.string(),
  updates: z.array(z.looseObject({ sessionUpdate: z.string() })), nextCursor: count.nullable(),
  prevCursor: count.nullable().optional(), total: count.optional(),
  snapshotId: z.string().nullable().optional(), snapshotChanged: z.boolean().optional(), stableIds: z.boolean().optional(),
  start: count.optional(), end: count.optional(), saved: z.array(z.string()).optional(), settled: z.array(z.string()).optional(),
  finished: z.boolean().optional(), dropped: z.boolean().optional(), unreadGuidance: z.boolean().optional(),
  notices: z.array(z.strictObject({ eventId: z.string(), event: z.looseObject({ type: z.string() }), messageIndex: count })).optional(),
})
/** The `_caudra/event` every structured connection hears when a running
 * task's transcript saved, at most once a second per invocation. A child
 * session's save names its snapshot, and whether the history was rewritten. */
export const taskTranscriptSavedSchema = z.strictObject({
  sessionId: z.string(), runId: z.null(),
  event: z.strictObject({
    type: z.literal("task_transcript_saved"), taskId: z.string(), invocationId: z.string(), messages: count,
    snapshotId: z.string().nullable().optional(), rewritten: z.boolean().optional(),
  }),
})
