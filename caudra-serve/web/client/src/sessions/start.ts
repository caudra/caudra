import type { ChatPlacement } from "@/center/model"
import type { ModelCatalog } from "@/composer/catalog"
import { hasPrompt, type Attachment } from "@/composer/draft"
import type { NodeId } from "@/lib/node"
import type { SessionPlace } from "@/sessions/place"
import { featuresOf, modelsOf, newSessionRefusal, remoteMachines, type AppState, type AppStore } from "@/store"

export const START_FAILED = "Could not start the session"
const START_MODEL_FEATURE = "session/new/model"

/** The models a session on `node` may start on, or null while the node lists none or takes no model at start. */
export function startModels(state: AppState, node: NodeId, instance?: string): ModelCatalog | null {
  return featuresOf(state, node, instance).includes(START_MODEL_FEATURE) ? modelsOf(state, node, instance) : null
}

export interface StartOptions {
  model?: string
  placement?: ChatPlacement
  /** The first prompt, sent unless `sends` is false, when it then waits in the chat's composer. */
  text?: string
  /** Files the first prompt carries, as `text` does. */
  attachments?: Attachment[]
  sends?: boolean
}

/** Why the machine at `place` starts no session now, or null when it does. The server's own always does. */
export function placeRefusal(state: AppState, place: Pick<SessionPlace, "node" | "instance">): string | null {
  const machine = remoteMachines(state).find((remote) => remote.id === place.node)
  return machine === undefined ? null : newSessionRefusal(machine, place.instance)
}

/** Starts a session at `place` and shows it as `placement` says. Resolves to
 * the session's id, and rejects with why it did not start. */
export async function startSession(store: AppStore, place: SessionPlace, { model, placement, text = "", attachments = [], sends = true }: StartOptions = {}): Promise<string> {
  const refusal = placeRefusal(store.getState(), place)
  if (refusal !== null) throw new Error(refusal)
  const previous = store.getState().activeSessionId
  await store.getState().newSession(place.cwd, model, place.node, place.instance, placement)
  const state = store.getState()
  const session = state.activeSessionId
  if (state.chatError || session === null || session === previous) throw new Error(state.chatError ?? START_FAILED)
  const draft = { text: text.trim(), attachments }
  if (hasPrompt(draft) && !(sends && state.submitDraft(session, draft, "queue"))) state.setDraft(session, draft)
  return session
}
