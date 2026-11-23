import {
  createContext,
  lazy,
  Suspense,
  useCallback,
  useContext,
  useMemo,
  useState,
  useSyncExternalStore,
  type ReactNode
} from "react"

import { itemsOf } from "@/chat/reducer"
import type { TranscriptSource } from "@/chat/transcript"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { sessionTarget, type InstanceTarget } from "@/nodes/routing"
import { projectsOf, StoreContext } from "@/store"
import { selectedWorktree } from "@/workbench/model"
import { sessionMedia, type MediaItem } from "@/media/model"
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
  /** The session whose history holds the conversation and whose instance and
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
          <Lightbox
            item={selected}
            items={sessionMedia(transcripts.flatMap((transcript) => itemsOf(transcript.get())))}
            select={setSelected}
            close={() => setSelected(null)}
          />
        </Suspense>
      )}
    </MediaContext>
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

/** The instance the session showing the media is on, which serves its files:
 * the session of the transcript around it, else `sessionId`. */
export function useMediaTarget(sessionId: string | null = null): InstanceTarget {
  const store = useContext(StoreContext)
  const id = useMedia()?.sessionId ?? sessionId
  return store ? sessionTarget(store.getState(), id) : { node: SELF_NODE }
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
      ? selectedWorktree(projectsOf(state, nodeOf(session)), id, session?.cwd ?? null, session?.instance)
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
      return tree ? `${tree.node ?? ""}\n${tree.instance ?? ""}\n${tree.id}\n${tree.root}` : ""
    },
    () => ""
  )
}
