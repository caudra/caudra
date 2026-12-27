import { useEffect, useState } from "react"

import { EFFORT_OPTION, MODE_BUILD, MODE_PLAN, MODEL_OPTION, type StartMode } from "@/acp/wire"
import type { ChatPlacement } from "@/center/model"
import type { ModelCatalog } from "@/composer/catalog"
import { hasPrompt, joinedDrafts, type Attachment } from "@/composer/draft"
import { optionChoices, pickerOptions } from "@/controls/model"
import { Refused } from "@/lib/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { sessionTarget } from "@/nodes/routing"
import { checkoutAt, type FreshWorktree } from "@/projects/api"
import type { SessionPlace } from "@/sessions/place"
import type { SpaceId } from "@/spaces/api"
import { chatConnectionOf, featuresOf, modelsOf, newSessionRefusal, noticeOf, projectsOf, remoteMachines, sessionWritable, useApp, type AppState, type AppStore } from "@/store"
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
  effort?: string
  /** The mode it opens in, else the node's default. */
  mode?: StartMode
  /** The space it asks for, as `newSession` of the store takes it. */
  space?: SpaceId | null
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

function openingRemote(state: AppState, session: string) {
  const target = sessionTarget(state, session)
  if (target.node === SELF_NODE || state.connection !== "online") return false
  const connection = chatConnectionOf(state, target)
  return connection === "connecting" || (connection === "open" && state.sessions[session]?.readiness === "loading")
}

function currentEffort(state: AppState, session: string, model: string | undefined, effort: string) {
  const chat = state.sessions[session]
  if (state.connection !== "online" || chat?.readiness !== "ready" || !sessionWritable(state, session)) return
  const options = pickerOptions(chat.configOptions)
  if (!model || options.find(option => option.id === MODEL_OPTION)?.currentValue !== model) return
  if (!optionChoices(options, EFFORT_OPTION).some(choice => choice.value === effort)) return
  return options.find(option => option.id === EFFORT_OPTION)?.currentValue
}

async function requestEffort(store: AppStore, session: string, model: string | undefined, effort: string, proceed: StartOptions["proceed"]) {
  if (openingRemote(store.getState(), session)) {
    await new Promise<void>(resolve => {
      const unsubscribe = store.subscribe(state => {
        if (openingRemote(state, session)) return
        unsubscribe()
        resolve()
      })
    })
  }
  if (proceed?.(session) === false) return false
  const state = store.getState()
  const current = currentEffort(state, session, model, effort)
  if (current === undefined) return false
  if (current === effort) return true
  return state.setOption(session, EFFORT_OPTION, effort).then(result => result.status === "ok", () => false)
}

/** Starts a session at `place` and shows it as `placement` says. Resolves to
 * the session's id, or null when the person gave it up, and rejects with why
 * it did not start. */
export async function startSession(store: AppStore, place: SessionPlace, { model, effort, mode, space, placement, text = "", attachments = [], sends = true, proceed }: StartOptions = {}): Promise<string | null> {
  const before = store.getState()
  const refusal = placeRefusal(before, place.node)
  if (refusal !== null) throw new Error(refusal)
  const session = await before.newSession(place.cwd, model, place.node, placement, mode, space)
  if (session === undefined) return null
  if (session === null) throw new Error(store.getState().chatError ?? START_FAILED)
  const draft = { text: text.trim(), attachments }
  if (effort !== undefined) {
    const expectedModel = model ?? startModels(before, place.node)?.defaultModel
    const accepted = await requestEffort(store, session, expectedModel, effort, proceed)
    const state = store.getState()
    if (!accepted || currentEffort(state, session, expectedModel, effort) !== effort) {
      state.patchControls(session, { queueNotice: noticeOf(`Could not confirm ${effort} effort. Check the model and effort before sending.`) })
      sends = false
    }
  }
  if (!hasPrompt(draft)) return session
  const state = store.getState()
  if (state.drafts[session]) state.updateOutsideDraft(session, existing => joinedDrafts(existing, draft))
  else if (!(sends && proceed?.(session) !== false && state.submitDraft(session, draft, "queue"))) state.setDraft(session, draft)
  return session
}
