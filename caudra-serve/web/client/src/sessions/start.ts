import { useEffect, useState } from "react"

import { MODE_BUILD, MODE_PLAN, type StartMode } from "@/acp/wire"
import type { ChatPlacement } from "@/center/model"
import type { ModelCatalog } from "@/composer/catalog"
import { hasPrompt, type Attachment } from "@/composer/draft"
import { Refused } from "@/lib/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { checkoutAt, type FreshWorktree } from "@/projects/api"
import type { SessionPlace } from "@/sessions/place"
import { featuresOf, modelsOf, newSessionRefusal, projectsOf, remoteMachines, useApp, type AppState, type AppStore } from "@/store"
import { SignedOut } from "@/store/shell"

export type { FreshWorktree } from "@/projects/api"

export const START_FAILED = "Could not start the session"
const START_MODEL_FEATURE = "session/new/model"
export const START_MODE_FEATURE = "session/new/mode"
export const DEFAULT_MODE_NOTE = "Default"
/** The modes a session may start in, as the starter offers them. */
export const START_MODES: readonly { value: StartMode; name: string; description: string }[] = [
  { value: MODE_PLAN, name: "Plan", description: "Writes a plan and edits nothing else until you switch to Build" },
  { value: MODE_BUILD, name: "Build", description: "Edits files and runs commands" },
]

/** The models a session on `node` may start on, or null while the node lists none or takes no model at start. */
export function startModels(state: AppState, node: NodeId): ModelCatalog | null {
  return featuresOf(state, { node }).includes(START_MODEL_FEATURE) ? modelsOf(state, { node }) : null
}

/** Whether a session on `node` may be started in a mode it names. */
export function startModes(state: AppState, node: NodeId): boolean {
  return featuresOf(state, { node }).includes(START_MODE_FEATURE)
}

/** The mode a session started at `cwd` on `node` without naming one opens in, or null while
 * unknown or where the node takes no mode at start. */
export function useStartMode(node: NodeId, cwd: string | undefined): StartMode | null {
  const supported = useApp(state => startModes(state, node))
  const sessionDefaults = useApp(state => state.sessionDefaults)
  const connection = useApp(state => state.connection)
  const asked = supported && cwd !== undefined ? `${node}\n${cwd}` : null
  const [answer, setAnswer] = useState<{ asked: string; mode: StartMode | null } | null>(null)
  useEffect(() => {
    if (asked === null || cwd === undefined || connection !== "online") return
    let current = true
    void sessionDefaults(cwd, { node }).then(defaults => {
      if (current) setAnswer({ asked, mode: defaults?.mode ?? null })
    })
    return () => { current = false }
  }, [asked, cwd, node, sessionDefaults, connection])
  return answer !== null && answer.asked === asked ? answer.mode : null
}

export interface StartOptions {
  model?: string
  /** The mode it opens in, else the node's default. */
  mode?: StartMode
  placement?: ChatPlacement
  /** The first prompt, sent unless `sends` is false, when it then waits in the chat's composer. */
  text?: string
  /** Files the first prompt carries, as `text` does. */
  attachments?: Attachment[]
  sends?: boolean
  proceed?: (session: string) => boolean
}

export class UncertainCreation extends Error {}

export async function preparePlace(store: AppStore, place: SessionPlace, fresh: FreshWorktree): Promise<SessionPlace> {
  const state = store.getState()
  const { node, cwd } = place
  const refusal = placeRefusal(state, node)
  if (refusal) throw new Error(refusal)
  if (state.connection !== "online") throw new Error("Reconnect before creating a worktree.")
  if (node === SELF_NODE && state.modelSetup?.ready === false) throw new Error("Connect a model provider first.")
  const at = checkoutAt(cwd, projectsOf(state, node) ?? [])
  if (at?.project.id !== fresh.project || at.worktree?.id !== fresh.source || at.worktree.branch !== fresh.expected_branch) {
    throw new Error("The checkout changed. Choose where to start again.")
  }
  try {
    const tree = await state.freshWorktree(node, fresh)
    return { node, cwd: tree.root }
  } catch (error) {
    if (error instanceof SignedOut) throw error
    if (error instanceof Refused && error.status < 500) {
      if (error.status === 404) throw new Error("Check that the checkout still exists and this machine runs a version of Caudra that supports fresh worktrees.")
      throw error
    }
    throw new UncertainCreation("The worktree may have been created. Check the list and choose a checkout before trying again.")
  }
}

/** Why the machine at `place` starts no session now, or null when it does. The server's own always does. */
export function placeRefusal(state: AppState, node: NodeId): string | null {
  if (node === SELF_NODE) return null
  const machine = remoteMachines(state).find((remote) => remote.id === node)
  return machine === undefined ? "This machine is unavailable. Choose another machine." : newSessionRefusal(machine)
}

/** Starts a session at `place` and shows it as `placement` says. Resolves to
 * the session's id, and rejects with why it did not start. */
export async function startSession(store: AppStore, place: SessionPlace, { model, mode, placement, text = "", attachments = [], sends = true, proceed }: StartOptions = {}): Promise<string> {
  const refusal = placeRefusal(store.getState(), place.node)
  if (refusal !== null) throw new Error(refusal)
  const session = await store.getState().newSession(place.cwd, model, place.node, placement, mode)
  const state = store.getState()
  if (session === null) throw new Error(state.chatError ?? START_FAILED)
  const draft = { text: text.trim(), attachments }
  if (hasPrompt(draft) && !(sends && proceed?.(session) !== false && state.submitDraft(session, draft, "queue"))) state.setDraft(session, draft)
  return session
}
