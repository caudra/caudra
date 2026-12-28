import {
  createContext,
  lazy,
  Suspense,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useReducer,
  useState,
  useSyncExternalStore,
  type ReactNode
} from "react"
import { PanelRightIcon } from "lucide-react"

import { usePanel } from "#web/router"
import { itemsOf } from "@/chat/reducer"
import type { TranscriptSource } from "@/chat/transcript"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { machineReachable, projectsOf, sessionNode, StoreContext, type AppState } from "@/store"
import { selectedWorktree } from "@/workbench/model"
import { ARTIFACTS_PANEL, CLEARED_ARTIFACT_CHOICE } from "@/media/artifacts"
import { mediaKey, sessionMedia, type MediaItem } from "@/media/model"
import { InterruptedRead } from "./client"
import "./media.css"

const Lightbox = lazy(() => import("./lightbox"))
const NO_SUBSCRIPTION = () => () => {}
export const OPENING_MEDIA = "Opening media…"
const MediaContext = createContext<{
  sessionId: string
  open: (item: MediaItem) => void
} | null>(null)

export function MediaProvider({
  transcripts,
  sessionId,
  children
}: {
  /** The conversation, whose media the viewer pages through once one is opened. */
  transcripts: readonly TranscriptSource[]
  /** The session whose history holds the conversation and whose node and
   * worktree serve its files: a subagent's parent, which the store knows. */
  sessionId: string
  children: ReactNode
}) {
  const [selected, setSelected] = useState<MediaItem | null>(null)
  const value = useMemo(() => ({ sessionId, open: setSelected }), [sessionId])
  return (
    <MediaContext value={value}>
      {children}
      {selected && (
        <Suspense
          fallback={
            <p className="media-opening" role="status">
              {OPENING_MEDIA}
            </p>
          }
        >
          <OpenedMedia item={selected} transcripts={transcripts} select={setSelected} close={() => setSelected(null)} />
        </Suspense>
      )}
    </MediaContext>
  )
}

/** `item` in the lightbox, which turns an image to the conversation's other images. */
function OpenedMedia({ item, transcripts, select, close }: { item: MediaItem; transcripts: readonly TranscriptSource[]; select: (item: MediaItem) => void; close: () => void }) {
  const { setPanel } = usePanel()
  const { source } = item
  const images = sessionMedia(transcripts.flatMap((transcript) => itemsOf(transcript.get()))).filter((entry) => entry.kind === "image")
  const index = images.findIndex((entry) => mediaKey(entry) === mediaKey(item))
  const at = (place: number) => images[(place + images.length) % images.length]
  return (
    <Lightbox
      item={item}
      viewKey={mediaKey(item)}
      browse={index < 0 ? undefined : { noun: "image", index, count: images.length, go: (place) => select(at(place)), previous: at(index - 1), next: at(index + 1) }}
      actions={
        source?.type === "media" && (
          <button
            className="media-action"
            aria-label="Open in Artifacts"
            onClick={() => {
              setPanel(ARTIFACTS_PANEL, { ...CLEARED_ARTIFACT_CHOICE, media: source.sha256 })
              close()
            }}
          >
            <PanelRightIcon className="size-4" />
          </button>
        )
      }
      close={close}
    />
  )
}

export function useMedia() {
  return useContext(MediaContext)
}

/** The saved session whose history holds the media shown, if any. */
export function useMediaSession(): string | undefined {
  return useMedia()?.sessionId || undefined
}

export function useMediaCwd(): string | null {
  const store = useContext(StoreContext)
  const id = useMedia()?.sessionId
  return (id && store?.getState().sessions[id]?.cwd) || null
}

/** The node the session showing the media is on, which serves its files:
 * the session of the transcript around it, else `sessionId`. */
export function useMediaTarget(sessionId: string | null = null): { node: NodeId } {
  const store = useContext(StoreContext)
  const id = useMedia()?.sessionId ?? sessionId
  const node = useSyncExternalStore(
    store?.subscribe ?? NO_SUBSCRIPTION,
    () => store ? sessionNode(store.getState(), id) : SELF_NODE,
    () => SELF_NODE
  )
  return { node }
}

export function useMediaRetry(error: unknown, node: NodeId, session?: string) {
  const store = useContext(StoreContext)
  const [attempt, retry] = useReducer((value: number) => value + 1, 0)
  const interrupted = error instanceof InterruptedRead
  useEffect(() => {
    if (!interrupted) return
    const online = (state: AppState) => state.connection === "online" && machineReachable(state, node, session)
    const unsubscribe = store?.subscribe((state, previous) => {
      if (online(state) && !online(previous)) retry()
    })
    window.addEventListener("online", retry)
    return () => {
      unsubscribe?.()
      window.removeEventListener("online", retry)
    }
  }, [interrupted, node, session, store])
  const button = interrupted ? (
    <button type="button" className="media-action" onPointerDown={(event) => event.stopPropagation()} onClick={retry}>Retry</button>
  ) : null
  return { attempt, button }
}

/** The worktree of the session showing the media: the session of the
 * transcript around it, else `sessionId`. */
export function useMediaWorktree(sessionId: string | null = null) {
  const store = useContext(StoreContext)
  const id = useMedia()?.sessionId ?? sessionId
  return useCallback(() => {
    const state = store?.getState()
    const session = id ? state?.sessions[id] : undefined
    return state
      ? selectedWorktree(projectsOf(state, nodeOf(session)), id, session?.cwd ?? null)
      : null
  }, [store, id])
}

/** Changes when the session's worktree does, so a file read that ran before
 * the projects loaded runs again. */
export function useMediaWorktreeKey(sessionId: string | null = null): string {
  const store = useContext(StoreContext)
  const worktree = useMediaWorktree(sessionId)
  return useSyncExternalStore(
    store?.subscribe ?? NO_SUBSCRIPTION,
    () => {
      const tree = worktree()
      return tree ? `${tree.node ?? ""}\n${tree.id}\n${tree.root}` : ""
    },
    () => ""
  )
}
