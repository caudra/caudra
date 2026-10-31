import { z } from "zod"

/** `_meta.caudra.delivery` of a prompt sent while a turn runs: a steer joins
 * the turn, a queued prompt waits for a turn of its own. */
export const DELIVERY_STEER = "steer"
export const DELIVERY_QUEUE = "queue"

export const MODELS_FAVORITE = "_caudra/models/favorite"
export const QUEUE_LIST = "_caudra/queue/list"
export const QUEUE_EDIT = "_caudra/queue/edit"
export const QUEUE_REMOVE = "_caudra/queue/remove"
export const QUEUE_MOVE = "_caudra/queue/move"
export const QUEUE_CHANGED = "_caudra/queue/changed"
export const SESSION_REWIND = "_caudra/session/rewind"
export const SESSION_REWOUND = "_caudra/session/rewound"
export const SESSION_FORK_BEFORE = "_caudra/session/fork"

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

/** The body of `PATCH /api/sessions/{id}`; a field left out stays. */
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
  id: z.string(), cwd: z.string(), title: z.string(), name: z.string(), ...arrangement,
})
export const sessionPageSchema = z.strictObject({
  sessions: z.array(groupedSessionSchema), nextCursor: z.string().nullable(),
})

export const sessionMatchSchema = z.strictObject({
  id: z.string(), title: z.string(), cwd: z.string(),
  snippet: z.array(z.strictObject({ text: z.string(), matched: z.boolean() })),
  time: z.string(), ...arrangement,
})

/** `_caudra/models/list` and `_caudra/models/changed`, where a model the user
 * starred carries `favorite: true` and the rest leave it out. */
export const favoriteCatalogSchema = z.strictObject({
  defaultModel: z.string(),
  models: z.array(z.strictObject({
    id: z.string(), name: z.string(), provider: z.string(), contextWindow: count,
    efforts: z.array(z.string()), fast: z.boolean(), favorite: z.literal(true).optional(),
  })),
})
export const favoriteParamsSchema = z.strictObject({ modelId: z.string(), favorite: z.boolean() })

/** `_meta` of a `session/prompt`: the id its turn's updates carry, how it is
 * delivered while a turn runs, and the id its message is stored under. */
export const promptMetaSchema = z.strictObject({
  promptId: z.string().optional(),
  caudra: z.strictObject({
    delivery: z.enum([DELIVERY_STEER, DELIVERY_QUEUE]).optional(),
    messageId: z.string().optional(),
  }).optional(),
})
export const queuedPromptSchema = z.strictObject({ sessionId: z.string(), prompt, _meta: promptMetaSchema })

export const queueEntrySchema = z.strictObject({ promptId: z.string(), prompt })
export type QueueEntry = z.infer<typeof queueEntrySchema>
export const queueListSchema = z.strictObject({ items: z.array(queueEntrySchema) })
export const queueChangedSchema = z.strictObject({ sessionId: z.string(), items: z.array(queueEntrySchema) })
export const queueEditSchema = z.strictObject({ sessionId: z.string(), promptId: z.string(), prompt })
export const queueMoveSchema = z.strictObject({ sessionId: z.string(), promptId: z.string(), index: count })
export const queueRemoveSchema = z.strictObject({ sessionId: z.string(), promptId: z.string() })

/** A rewind as sent, and as `_caudra/session/rewound` tells every connection. */
export const rewindSchema = z.strictObject({ sessionId: z.string(), messageId: z.string() })
/** The prompt a rewind took back, for the composer to edit. */
export const rewindResultSchema = z.strictObject({ prompt })
export const forkBeforeSchema = z.strictObject({
  sessionId: z.string(), cwd: z.string(), mcpServers: z.array(z.json()),
  additionalDirectories: z.array(z.string()).optional(), messageId: z.string(),
})
