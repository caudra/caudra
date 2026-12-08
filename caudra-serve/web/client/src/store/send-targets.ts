import { z } from "zod"
import type { StateCreator } from "zustand/vanilla"

import { nodeIdSchema } from "@/lib/node"
import { sourceKey, type Source } from "@/sessions/source"
import type { AppState, TokenStorage } from "@/store"

export const SEND_TARGETS_KEY = "caudra-send-targets"
export const MAX_SEND_TARGETS = 200

const projectChoiceSchema = z.strictObject({ node: nodeIdSchema, instance: z.string().optional(), root: z.string() })
const storedSchema = z.object({
  targets: z.record(z.string(), z.string()),
  project: projectChoiceSchema.nullable(),
})

/** Where a session starts for a source with no project of its own. */
export type ProjectChoice = z.infer<typeof projectChoiceSchema>
type Stored = z.infer<typeof storedSchema>

const NOTHING_STORED: Stored = { targets: {}, project: null }

/** `targets` with `key` naming `sessionId`, as the newest, and no more than {@link MAX_SEND_TARGETS}. */
export function withSendTarget(targets: Record<string, string>, key: string, sessionId: string): Record<string, string> {
  const { [key]: _previous, ...rest } = targets
  return Object.fromEntries([...Object.entries(rest), [key, sessionId]].slice(-MAX_SEND_TARGETS))
}

export function parseSendTargets(stored: string | null): Stored {
  try {
    const parsed = storedSchema.safeParse(JSON.parse(stored ?? "null"))
    return parsed.success ? parsed.data : NOTHING_STORED
  } catch {
    return NOTHING_STORED
  }
}

export interface SendTargetsState {
  /** The session each source added to last, by {@link sourceKey}, oldest first. A browser tab
   * keeps its own on the tab instead, which moves with the tab once its page opens. */
  sendTargets: Record<string, string>
  /** Where the last session for a source with no project of its own started. */
  lastProject: ProjectChoice | null
  rememberTarget: (source: Source, sessionId: string) => void
  rememberProject: (project: ProjectChoice) => void
}

export function createSendTargetsSlice(storage: TokenStorage): StateCreator<AppState, [], [], SendTargetsState> {
  let stored: string | null = null
  try {
    stored = storage.getItem(SEND_TARGETS_KEY)
  } catch {}
  const initial = parseSendTargets(stored)
  return (set, get) => {
    const keep = (sendTargets: Record<string, string>, lastProject: ProjectChoice | null) => {
      set({ sendTargets, lastProject })
      try {
        storage.setItem(SEND_TARGETS_KEY, JSON.stringify({ targets: sendTargets, project: lastProject } satisfies Stored))
      } catch {}
    }
    return {
      sendTargets: initial.targets,
      lastProject: initial.project,
      rememberTarget: (source, sessionId) => {
        if (source.kind === "browser") return get().setBrowserTarget(source.tab, sessionId)
        keep(withSendTarget(get().sendTargets, sourceKey(source), sessionId), get().lastProject)
      },
      rememberProject: (project) => keep(get().sendTargets, project),
    }
  }
}
