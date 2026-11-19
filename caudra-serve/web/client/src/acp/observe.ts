import { client, PROTOCOL_VERSION, type InitializeResponse, type SessionNotification } from "@agentclientprotocol/sdk"
import { z } from "zod"

import { turnNotice, type TurnNotice } from "@/acp/meta"
import type { AcpSocket } from "@/acp/socket"
import { structuredEventNotificationSchema, type StructuredNotification } from "@/acp/structured"
import { TURN_ENDED, TURN_STARTED } from "@/acp/wire"
import { sessionFeatures } from "@/sessions/rename"

export const SESSION_OBSERVE = "_caudra/session/observe"
export const OBSERVE_FEATURE = "session/observe"
export const COMMISSION_SPAN = "_caudra/commission/span"
/** The `error.data.kind` of an observe a private session refuses. */
export const PRIVATE_KIND = "private"
const CLIENT_NAME = "caudra-web-observer"
const CLIENT_TITLE = "Caudra web live view"
const CLIENT_VERSION = "0"
const identity = (params: unknown) => params

/** Where a commission's work starts and stops in the session that does it. */
export const spanSchema = z.object({
  sessionId: z.string(),
  commission: z.string(),
  attempt: z.number().int().positive(),
  kind: z.enum(["claim", "resume", "release", "revoke", "finish"]),
  atMs: z.number().int().nonnegative(),
})

export const observedSchema = z.object({
  sessionId: z.string(),
  live: z.boolean(),
  commission: z.string().nullish(),
  spans: z.array(spanSchema).default([]),
})

export type Span = z.infer<typeof spanSchema>
export type Observed = z.infer<typeof observedSchema>

/** What an observed session tells the page. */
export interface ObserverEvents {
  update: (notification: SessionNotification) => void
  structured: (notification: StructuredNotification) => void
  span: (span: Span) => void
  turnStarted: (notice: TurnNotice) => void
  turnEnded: (notice: TurnNotice) => void
}

/** A connection that only ever watches: it can initialize and observe, and
 * nothing it holds can prompt, load, cancel or answer a session. */
export interface ObserverChannel {
  /** The extensions the host serves, read from its answer. */
  initialize: () => Promise<string[]>
  /** Replays the session, or the commission's part of it, then follows it while it runs. */
  observe: (sessionId: string, commission?: string) => Promise<Observed>
  closed: Promise<number>
  close: () => void
}

export function connectObserver(socket: AcpSocket, events: ObserverEvents): ObserverChannel {
  const app = client({ name: CLIENT_NAME })
    .onNotification("_caudra/event", identity, ({ params }) => {
      const parsed = structuredEventNotificationSchema.safeParse(params)
      if (parsed.success) events.structured(parsed.data)
    })
    .onNotification("session/update", ({ params }) => events.update(params))
    .onNotification(COMMISSION_SPAN, identity, ({ params }) => {
      const parsed = spanSchema.safeParse(params)
      if (parsed.success) events.span(parsed.data)
    })
    .onNotification(TURN_STARTED, identity, ({ params }) => {
      const notice = turnNotice(params)
      if (notice) events.turnStarted(notice)
    })
    .onNotification(TURN_ENDED, identity, ({ params }) => {
      const notice = turnNotice(params)
      if (notice) events.turnEnded(notice)
    })
  const connection = app.connect(socket.stream)
  const agent = connection.agent
  return {
    initialize: async () => {
      const initialized: InitializeResponse = await agent.request("initialize", {
        protocolVersion: PROTOCOL_VERSION,
        clientCapabilities: { _meta: { "caudra/structuredOutput": 1 } },
        clientInfo: { name: CLIENT_NAME, title: CLIENT_TITLE, version: CLIENT_VERSION },
      })
      return sessionFeatures(initialized.agentCapabilities?._meta)
    },
    observe: async (sessionId, commission) =>
      observedSchema.parse(await agent.request(SESSION_OBSERVE, { sessionId, ...(commission === undefined ? {} : { commission }) })),
    closed: socket.closed,
    close: () => {
      connection.close()
      socket.close()
    },
  }
}
