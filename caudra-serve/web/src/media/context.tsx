import {
  createContext,
  lazy,
  Suspense,
  useCallback,
  useContext,
  useMemo,
  useState,
  type ReactNode
} from "react"

import type { ChatItem } from "@/chat/types"
import { StoreContext } from "@/store"
import { selectedWorktree } from "@/workbench/model"
import { sessionMedia, type MediaItem } from "./model"
import "./media.css"

const Lightbox = lazy(() => import("./lightbox"))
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

export function useMediaWorktree() {
  const store = useContext(StoreContext)
  const context = useMedia()
  return useCallback(() => {
    const state = store?.getState()
    const id = context?.sessionId ?? null
    return state
      ? selectedWorktree(state.projectTree, id, id ? (state.sessions[id]?.cwd ?? null) : null)
      : null
  }, [store, context])
}
