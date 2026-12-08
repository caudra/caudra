import { z } from "zod"
import type { StateCreator } from "zustand/vanilla"

import { nodeIdSchema } from "@/lib/node"
import { sourceKey, type Source } from "@/sessions/source"
import type { AppState, TokenStorage } from "@/store"

export const SEND_TARGETS_KEY = "caudra-send-targets"
export const MAX_SEND_TARGETS = 200

const projectChoiceSchema = z.strictObject({ node: nodeIdSchema, instance: z.string().optional(), root: z.string() })
const targetRefSchema = z.strictObject({ id: z.string(), title: z.string(), node: nodeIdSchema, instance: z.string().optional(), cwd: z.string() })
const storedSchema = z.object({
  targets: z.record(z.string(), z.string()),
  sessions: z.record(z.string(), targetRefSchema).default({}),
  project: projectChoiceSchema.nullable(),
})

/** Where a session starts for a source with no project of its own. */
export type ProjectChoice = z.infer<typeof projectChoiceSchema>
/** A session a source added to, as the page knew it then, so it stays the choice when no list
 * shows it, such as one a search found. */
export type TargetRef = z.infer<typeof targetRefSchema>
type Stored = z.infer<typeof storedSchema>

const NOTHING_STORED: Stored = { targets: {}, sessions: {}, project: null }

/** `entries` with `key` naming `value`, as the newest, and no more than {@link MAX_SEND_TARGETS}. */
export function withNewest<T>(entries: Record<string, T>, key: string, value: T): Record<string, T> {
  const { [key]: _previous, ...rest } = entries
  return Object.fromEntries([...Object.entries(rest), [key, value]].slice(-MAX_SEND_TARGETS))
}

export function parseSendTargets(stored: string | null): Stored {
  try {
    const parsed = storedSchema.safeParse(JSON.parse(stored ?? "null"))
    return parsed.success ? parsed.data : NOTHING_STORED
  } catch {
    return NOTHING_STORED
  }
}

function refOf({ id, title, node, instance, cwd }: TargetRef): TargetRef {
  return { id, title, node, ...(instance === undefined ? {} : { instance }), cwd }
}

export interface SendTargetsState {
  /** The session each source added to last, by {@link sourceKey}, oldest first. A browser tab
   * keeps its own on the tab instead, which moves with the tab once its page opens. */
  sendTargets: Record<string, string>
  /** The sessions chosen as targets, by id, the latest chosen last. */
  targetSessions: Record<string, TargetRef>
  /** Where the last session for a source with no project of its own started. */
  lastProject: ProjectChoice | null
  rememberTarget: (source: Source, session: TargetRef) => void
  rememberProject: (project: ProjectChoice) => void
}

export function createSendTargetsSlice(storage: TokenStorage): StateCreator<AppState, [], [], SendTargetsState> {
  let stored: string | null = null
  try {
    stored = storage.getItem(SEND_TARGETS_KEY)
  } catch {}
  const initial = parseSendTargets(stored)
  return (set, get) => {
    const keep = (kept: Pick<SendTargetsState, "sendTargets" | "targetSessions" | "lastProject">) => {
      set(kept)
      try {
        storage.setItem(SEND_TARGETS_KEY, JSON.stringify({ targets: kept.sendTargets, sessions: kept.targetSessions, project: kept.lastProject } satisfies Stored))
      } catch {}
    }
    return {
      sendTargets: initial.targets,
      targetSessions: initial.sessions,
      lastProject: initial.project,
      rememberTarget: (source, session) => {
        const { sendTargets, targetSessions, lastProject } = get()
        const sessions = withNewest(targetSessions, session.id, refOf(session))
        if (source.kind === "browser") {
          get().setBrowserTarget(source.tab, session.id)
          return keep({ sendTargets, targetSessions: sessions, lastProject })
        }
        keep({ sendTargets: withNewest(sendTargets, sourceKey(source), session.id), targetSessions: sessions, lastProject })
      },
      rememberProject: (project) => keep({ sendTargets: get().sendTargets, targetSessions: get().targetSessions, lastProject: project }),
    }
  }
}
