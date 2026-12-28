import { useCallback, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react"

import type { ImageSource } from "@/media/model"
import { imageNode } from "./client"
import { useMediaRetry, useMediaSession, useMediaTarget, useMediaWorktree, useMediaWorktreeKey } from "./context"
import { imageKey, images, readImage } from "./image-store"

/** The object URL of the image `source` names, why it could not be read, and a button that reads it
 * again. One read before, by any view, has its URL in the first frame; else it is read once `near`. */
export function useImageUrl(source: ImageSource, near: boolean) {
  const worktree = useMediaWorktree()
  const { node } = useMediaTarget()
  const session = useMediaSession()
  const treeKey = useMediaWorktreeKey()
  const scope = { tree: worktree(), treeKey, node }
  const key = imageKey(source, scope)
  const url = useSyncExternalStore(
    useCallback((listener: () => void) => images.subscribe(key, listener), [key]),
    () => images.url(key),
    () => undefined
  )
  const [failure, setFailure] = useState<{ key: string; error: unknown } | null>(null)
  const error = !url && near && failure?.key === key ? failure.error : null
  const { attempt, button } = useMediaRetry(error, imageNode(source, scope), session)
  const latest = useRef(source)
  latest.current = source
  const cached = url !== undefined
  const read = useCallback(
    (signal?: AbortSignal) =>
      readImage(latest.current, { tree: worktree(), treeKey, node, session }, signal),
    [worktree, treeKey, node, session]
  )
  useLayoutEffect(() => images.hold(key), [key])
  useEffect(() => {
    if (images.peek(key)) void read()
  }, [key, read])
  useEffect(() => {
    if (cached || !near) return
    const controller = new AbortController()
    setFailure(null)
    read(controller.signal).catch((error: unknown) => {
      if (!controller.signal.aborted) setFailure({ key, error })
    })
    return () => controller.abort()
  }, [key, cached, near, read, attempt])
  return { url, error, button }
}
