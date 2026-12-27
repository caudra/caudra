import { createContext, useContext, useMemo, useRef, useSyncExternalStore } from "react"

import type { EditRequest, ChangeView } from "@/acp/changes"
import type { OutputPage } from "@/acp/structured"
import { EMPTY_THREAD, type BtwThread } from "@/btw/reducer"
import { btwTranscript, type BtwTranscript } from "@/btw/transcript"
import { isOpen } from "@/chat/calls"
import { boxesOutput, printing } from "@/chat/output-box"
import { EMPTY_TRANSCRIPT } from "@/chat/reducer"
import { rowDeriver, type TimelineRow } from "@/chat/timeline"
import type { ChatItem, ChatSession, ToolCallState, ToolItem, Transcript } from "@/chat/types"
import type { NodeId } from "@/lib/node"
import { StoreContext, subscribeWhen, type AppState, type AppStore } from "@/store"

/** A transcript a view reads piece by piece: each reader hears every change
 * and draws again only when the piece it picked did. */
export interface TranscriptSource {
  subscribe: (heard: () => void) => () => void
  get: () => Transcript
}

/** What rows ask of the session around them. It changes only when the
 * session or what it may do changes, never as its transcript does. */
export interface ChatServices {
  showDecisions?: boolean
  sessionId?: string
  rootSessionId?: string
  /** The machine of a chat that no session holds, such as an incognito one. */
  node?: NodeId
  childConversation?: boolean
  /** The child whose conversation the rows are, by the key the root session keeps it under. */
  lane?: string
  /** The rows are a side thread's, which the session's history never holds. */
  sideThread?: boolean
  outputPage?: (id: string, handle: string, offset: number) => Promise<OutputPage>
  stopChild?: (id: string, kind: "subagent" | "task") => Promise<void>
  /** One edit's change as the server diffs it, or null where it cannot. */
  editDiff?: (request: EditRequest) => Promise<ChangeView | null>
}

const NEVER_CHANGES = () => () => undefined
const LIVE_FIELDS: ReadonlySet<keyof ToolCallState> = new Set(["tail", "printedLines", "childTails", "childLines"])
/** What a running command's updates carry, which its box leaves for its tail. */
const BOXED_FIELD: keyof ToolCallState = "content"

const NO_TRANSCRIPT: TranscriptSource = { subscribe: NEVER_CHANGES, get: () => EMPTY_TRANSCRIPT }
export const TranscriptContext = createContext<TranscriptSource>(NO_TRANSCRIPT)
export const ServicesContext = createContext<ChatServices>({})

/** A transcript that never changes. */
export function fixedTranscript(transcript: Transcript): TranscriptSource {
  return { subscribe: NEVER_CHANGES, get: () => transcript }
}

export function useEarlierHistory({ id, history, readiness }: ChatSession) {
  const store = useContext(StoreContext)!
  return useMemo(() => {
    if (readiness !== "ready" || !history?.enabled || history.prevCursor === null) return null
    return { reading: history.reading !== null, failed: history.failed, read: () => store.getState().requestEarlierHistory(id) }
  }, [store, id, history, readiness])
}

function transcriptSource(store: AppStore, pick: (state: AppState) => Transcript): TranscriptSource {
  return {
    get: () => pick(store.getState()),
    subscribe: subscribeWhen(store, (next, previous) => pick(next) !== pick(previous)),
  }
}

/** The transcript of the store's session `sessionId`. */
export function useSessionTranscript(sessionId: string): TranscriptSource {
  const store = useContext(StoreContext)!
  return useMemo(
    () => transcriptSource(store, state => state.sessions[sessionId] ?? EMPTY_TRANSCRIPT),
    [store, sessionId]
  )
}

/** The transcript of the commission the owner watches in the sheet, or of the
 * one whose work a card shows under it when `inline` names it; empty while
 * none is shown. */
export function useWatchedTranscript(inline?: string): TranscriptSource {
  const store = useContext(StoreContext)!
  return useMemo(() => transcriptSource(store, state =>
    (inline === undefined ? state.watching : state.inlineWatches[inline])?.transcript ?? EMPTY_TRANSCRIPT
  ), [store, inline])
}

/** The side thread of the session `sessionId` as one conversation, the same
 * transcript until the thread changes. */
export function useBtwTranscript(sessionId: string): TranscriptSource {
  const store = useContext(StoreContext)!
  return useMemo(() => {
    let shown: { thread: BtwThread; transcript: BtwTranscript } | null = null
    const get = () => {
      const thread = store.getState().btwThreads[sessionId] ?? EMPTY_THREAD
      if (shown?.thread !== thread) shown = { thread, transcript: btwTranscript(thread, shown?.transcript ?? null) }
      return shown.transcript
    }
    return { subscribe: subscribeWhen(store, (next, previous) => next.btwThreads[sessionId] !== previous.btwThreads[sessionId]), get }
  }, [store, sessionId])
}

/** What `pick` reads of `source`, the same value until `same` says it changed. */
export function usePicked<T>(source: TranscriptSource, pick: (transcript: Transcript) => T, same: (a: T, b: T) => boolean = Object.is): T {
  const held = useRef<{ value: T } | null>(null)
  const read = () => {
    const next = pick(source.get())
    if (held.current !== null && same(held.current.value, next)) return held.current.value
    held.current = { value: next }
    return next
  }
  return useSyncExternalStore(source.subscribe, read, read)
}

/** What `pick` reads of the transcript around the component. */
export function useTranscript<T>(pick: (transcript: Transcript) => T, same?: (a: T, b: T) => boolean): T {
  return usePicked(useContext(TranscriptContext), pick, same)
}

export function useItem(key: string): ChatItem | undefined {
  return useTranscript((transcript) => transcript.entities[key])
}

/** Whether a call's box draws its tail, so the text its updates carry while it runs shows nowhere else. */
function boxesTail(call: ToolCallState): boolean {
  return call.tail !== undefined && printing(call.execution) && boxesOutput(call)
}

/** Whether two states of a call differ in more than the tails it and its children print while they run. */
function sameBesideTail(a: ChatItem | undefined, b: ChatItem | undefined): boolean {
  if (a === b) return true
  if (a?.type !== "tool" || b?.type !== "tool" || a.early !== b.early || a.decisions !== b.decisions) return false
  const fields = [...new Set([...Object.keys(a.call), ...Object.keys(b.call)])] as (keyof ToolCallState)[]
  const boxed = boxesTail(a.call) && boxesTail(b.call)
  return fields.every((field) => LIVE_FIELDS.has(field) || (boxed && field === BOXED_FIELD) || a.call[field] === b.call[field])
}

/** The item `key` names, kept as it was while a call's live tail is all that
 * changed: the window or box that draws the tail reads it itself. */
export function useShownItem(key: string): ChatItem | undefined {
  return useTranscript((transcript) => transcript.entities[key], sameBesideTail)
}

/** What the call `key` printed so far, while it is still open, or what its
 * call `child`, run under that id, did. */
export function useLiveTail(key: string, child?: string): string {
  return useTranscript((transcript) => {
    const item = transcript.entities[key]
    if (item?.type !== "tool" || !isOpen(item.call.execution)) return ""
    return (child === undefined ? item.call.tail : item.call.childTails?.[child]) ?? ""
  })
}

/** The text of the message `key`, which only the leaf that draws it reads. */
export function useMessageText(key: string): string {
  return useTranscript((transcript) => {
    const item = transcript.entities[key]
    return item?.type === "message" ? item.text : ""
  })
}

function sameItems(a: readonly ChatItem[], b: readonly ChatItem[]): boolean {
  return a.length === b.length && a.every((item, index) => sameBesideTail(item, b[index]))
}

/** The calls `keys` name, the same array until one of them changes in more than what it prints. */
export function useTools(keys: readonly string[]): readonly ToolItem[] {
  return useTranscript(
    (transcript) =>
      keys.flatMap((key) => {
        const item = transcript.entities[key]
        return item?.type === "tool" ? [item] : []
      }),
    sameItems
  )
}

/** The rows of `source`, the same array until a row is added, removed, or reshaped. */
export function useRows(source: TranscriptSource): readonly TimelineRow[] {
  const { showDecisions = true } = useContext(ServicesContext)
  const derive = useMemo(() => rowDeriver(showDecisions), [source, showDecisions])
  return usePicked(source, derive)
}
