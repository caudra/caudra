import type { LegendListRef } from "@legendapp/list/react-native"
import { useCallback, useEffect, useLayoutEffect, useReducer, useRef, type RefObject } from "react"
import type { NativeScrollEvent } from "react-native"

import { AT_END_PX, follow, FOLLOWING, LIST_TOP_PX } from "@/chat/follow"
import { usePicked, type TranscriptSource } from "@/chat/transcript"
import { lastPrompt } from "@/chat/turns"

/** Follows the list's end while the reader stays there. `count` rows end with
 * the row `last`: rows added before it, as earlier pages, never count as new. */
export function useListFollow(list: RefObject<LegendListRef | null>, transcript: TranscriptSource, count: number, last: string | undefined) {
  const [state, dispatch] = useReducer(follow, FOLLOWING)
  const prompt = usePicked(transcript, (shown) => lastPrompt(shown.turns))
  const seen = useRef({ count, last, prompt })
  const offset = useRef(0)
  const dragging = useRef(false)
  const resume = useCallback(() => {
    dragging.current = false
    dispatch({ type: "resumed" })
    void list.current?.scrollToEnd({ animated: false })
  }, [list])
  useLayoutEffect(() => {
    const added = last === seen.current.last ? 0 : count - seen.current.count
    const sent = added > 0 && prompt && prompt !== seen.current.prompt ? transcript.get().entities[prompt] : undefined
    seen.current = { count, last, prompt }
    if (sent?.type === "message" && sent.local) resume()
    else if (added > 0) dispatch({ type: "activity", rows: added, grew: false })
  }, [count, last, prompt, transcript, resume])
  useEffect(() => {
    if (state.mode !== "released" || state.unseen.grew) return
    let revision = transcript.get().revision
    return transcript.subscribe(() => {
      const next = transcript.get().revision
      if (next !== revision) dispatch({ type: "activity", rows: 0, grew: true })
      revision = next
    })
  }, [state.mode, state.unseen.grew, transcript])
  const release = useCallback(() => {
    dragging.current = false
    dispatch({ type: "released" })
  }, [])
  const go = useCallback((index: number) => {
    release()
    void list.current?.scrollToIndex({ index, viewPosition: 0, viewOffset: LIST_TOP_PX, animated: false })
  }, [list, release])
  function scrolled({ contentOffset, contentSize, layoutMeasurement }: NativeScrollEvent) {
    const y = Math.max(0, contentOffset.y)
    if (dragging.current && contentSize.height > layoutMeasurement.height) {
      const atEnd = contentSize.height - layoutMeasurement.height - y <= AT_END_PX
      if (state.mode === "following" && y < offset.current && !atEnd) dispatch({ type: "released" })
      if (state.mode === "released" && y > offset.current && atEnd) dispatch({ type: "resumed" })
    }
    offset.current = y
  }
  return { state, resume, go, release, offset, dragging, scrolled }
}
