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

import type { ChatItem } from "@/chat/types"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { projectsOf, sessionNode, StoreContext } from "@/store"
import { selectedWorktree } from "@/workbench/model"
import { sessionMedia, type MediaItem } from "./model"
import "./media.css"

const Lightbox = lazy(() => import("./lightbox"))
const NO_SUBSCRIPTION = () => () => {}
const MediaContext = createContext<{ sessionId: string; open: (item: MediaItem) => void } | null>(
  null
)

export function MediaProvider({
  items,
  sessionId,
  children
}: {
  items: ChatItem[]
  sessionId: string
  children: ReactNode
}) {
  const [selected, setSelected] = useState<MediaItem | null>(null)
  const media = useMemo(() => sessionMedia(items), [items])
  const value = useMemo(() => ({ sessionId, open: setSelected }), [sessionId])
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
            items={media}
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

export function useMediaCwd(): string | null {
  const store = useContext(StoreContext)
  const id = useMedia()?.sessionId
  return (id && store?.getState().sessions[id]?.cwd) || null
}

/** The node the session showing the media is on, which serves its files:
 * the session of the transcript around it, else `sessionId`. */
export function useMediaNode(sessionId: string | null = null): NodeId {
  const store = useContext(StoreContext)
  const id = useMedia()?.sessionId ?? sessionId
  return store ? sessionNode(store.getState(), id) : SELF_NODE
}

export function useMediaWorktree() {
  const store = useContext(StoreContext)
  const context = useMedia()
  return useCallback(() => {
    const state = store?.getState()
    const id = context?.sessionId ?? null
    const session = id ? state?.sessions[id] : undefined
    return state
      ? selectedWorktree(projectsOf(state, nodeOf(session)), id, session?.cwd ?? null)
      : null
  }, [store, context])
}

/** Changes when the session's worktree does, so a file read that ran before
 * the projects loaded runs again. */
export function useMediaWorktreeKey(): string {
  const store = useContext(StoreContext)
  const worktree = useMediaWorktree()
  return useSyncExternalStore(
    store?.subscribe ?? NO_SUBSCRIPTION,
    () => {
      const tree = worktree()
      return tree ? `${tree.id}\n${tree.root}` : ""
    },
    () => ""
  )
}
