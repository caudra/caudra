import { z } from "zod"

import type { ChatSession } from "@/chat/types"
import { sessionTail } from "@/chat/history"
import { byteLength } from "@/composer/draft"
import type { ListedSession } from "@/sessions/api"

/** What one server's saved copy may weigh, the list and its transcripts together. */
export const SNAPSHOT_BYTES = 8 * 1024 * 1024
/** How many transcripts one server's saved copy keeps. */
export const SNAPSHOT_TRANSCRIPTS = 5
const SNAPSHOT_VERSION = 1

/** The session list and latest transcripts the app saved of a server, which
 * show while the server cannot be reached, until it answers. */
export interface Snapshot {
  savedAt: number
  listed: ListedSession[]
  transcripts: ChatSession[]
}

export interface SnapshotSource {
  listed: ListedSession[] | null
  sessions: Record<string, ChatSession>
  activeSessionId: string | null
}

const snapshotSchema = z.object({
  version: z.literal(SNAPSHOT_VERSION),
  savedAt: z.number(),
  listed: z.array(z.looseObject({ id: z.string(), cwd: z.string(), title: z.string().nullable(), name: z.string() })),
  transcripts: z.array(
    z.looseObject({
      id: z.string(),
      node: z.string(),
      entities: z.record(z.string(), z.unknown()),
      turns: z.looseObject({ order: z.array(z.string()) }),
    })
  ),
})

/** The saved copy a file holds, or null when it holds none this build reads. */
export function readSnapshot(text: string | null): Snapshot | null {
  if (text === null) return null
  try {
    const { savedAt, listed, transcripts } = snapshotSchema.parse(JSON.parse(text))
    return { savedAt, listed: listed as ListedSession[], transcripts: transcripts as unknown as ChatSession[] }
  } catch {
    return null
  }
}

/** A transcript as the saved copy keeps it: loading, with nothing running or asked. */
function saved(session: ChatSession): ChatSession {
  return { ...sessionTail(session), readiness: "loading", turn: null, asks: [], catchingUp: false, failure: null, blockedBy: null }
}

/** The transcripts worth keeping, newest first: the one shown, then as the
 * list orders them, then the rest. A session that shows its current state
 * gives it; any other keeps the copy saved before. */
function candidates(source: SnapshotSource, previous: Snapshot | null): ChatSession[] {
  const kept = new Map((previous?.transcripts ?? []).map((session) => [session.id, session]))
  const ids = new Set([
    ...(source.activeSessionId === null ? [] : [source.activeSessionId]),
    ...(source.listed ?? []).map((row) => row.id),
    ...Object.keys(source.sessions),
    ...kept.keys(),
  ])
  return [...ids].flatMap((id) => {
    const live = source.sessions[id]
    const copy = live?.readiness === "ready" ? saved(live) : kept.get(id)
    return copy === undefined ? [] : [copy]
  })
}

/** What the app saves of a server now, and its text: the list and up to
 * `SNAPSHOT_TRANSCRIPTS` transcripts, each whole or left out, within `budget` bytes. */
export function takeSnapshot(source: SnapshotSource, previous: Snapshot | null, savedAt: number, budget: number = SNAPSHOT_BYTES): { snapshot: Snapshot; text: string } {
  const head = `{"version":${SNAPSHOT_VERSION},"savedAt":${savedAt},"listed":`
  let listed = source.listed ?? previous?.listed ?? []
  let listedText = JSON.stringify(listed)
  let size = byteLength(head) + byteLength(',"transcripts":[]}')
  if (size + byteLength(listedText) > budget) {
    listed = []
    listedText = "[]"
  }
  size += byteLength(listedText)
  const transcripts: ChatSession[] = []
  const texts: string[] = []
  for (const session of candidates(source, previous)) {
    if (transcripts.length === SNAPSHOT_TRANSCRIPTS) break
    const text = JSON.stringify(session)
    const cost = byteLength(text) + (texts.length > 0 ? 1 : 0)
    if (size + cost > budget) continue
    size += cost
    transcripts.push(session)
    texts.push(text)
  }
  return { snapshot: { savedAt, listed, transcripts }, text: `${head}${listedText},"transcripts":[${texts.join(",")}]}` }
}
