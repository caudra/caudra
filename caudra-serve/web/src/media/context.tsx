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

import { nodeOf, SELF_NODE } from "@/lib/node"
import { sessionTarget, type InstanceTarget } from "@/nodes/routing"
import { projectsOf, StoreContext } from "@/store"
import { selectedWorktree } from "@/workbench/model"
import type { MediaItem } from "@/media/model"
import "./media.css"

const Lightbox = lazy(() => import("./lightbox"))
const NO_SUBSCRIPTION = () => () => {}
const MediaContext = createContext<{
  sessionId: string
  rootSessionId: string
  open: (item: MediaItem) => void
} | null>(null)

export function MediaProvider({
  media,
  sessionId,
  rootSessionId = sessionId,
  children
}: {
  /** Every media item of the conversation, read only once one is opened. */
  media: () => MediaItem[]
  sessionId: string
  /** The session whose history holds the conversation: a subagent's parent. */
  rootSessionId?: string
  children: ReactNode
}) {
  const [selected, setSelected] = useState<MediaItem | null>(null)
  const value = useMemo(
    () => ({ sessionId, rootSessionId, open: setSelected }),
    [sessionId, rootSessionId]
  )
  return (
    <MediaContext value={value}>
      {children}
      {selected && (
        <Suspense
          fallback={
            <p className="media-opening" role="status">
              Opening media…
            </p>
          }
        >
          <Lightbox
            item={selected}
            items={media()}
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
  return useMedia()?.rootSessionId || undefined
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
