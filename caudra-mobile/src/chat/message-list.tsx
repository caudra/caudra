import { LegendList, type LegendListRef } from "@legendapp/list/react-native"
import { createContext, memo, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react"
import { AccessibilityInfo, ActivityIndicator, Animated, Pressable, Text, View } from "react-native"
import { useReducedMotion } from "react-native-reanimated"

import { DISMISS } from "@/chat/ask-words"
import { LOADING_EARLIER } from "@/chat/children/words"
import { JUMP_TO_LATEST, LIST_TOP_PX, unseenLabel } from "@/chat/follow"
import { CALL_UNAVAILABLE, FINDING_CALL, lastRowOf, SHOWING_CALL, type CallSite } from "@/chat/reveal"
import { ConversationRunning } from "@/chat/streaming"
import type { TimelineRow } from "@/chat/timeline"
import { openRow } from "@/chat/tools/pins"
import { TranscriptContext, useRows, useSessionTranscript, type TranscriptSource } from "@/chat/transcript"
import { TimelineItem, ToolRow } from "~/chat/rows"
import { FoldScope } from "~/chat/services"
import { useListFollow } from "~/chat/list-follow"
import { TurnFooter } from "~/chat/turn-footer"
import { FindBar, TurnPicker } from "~/chat/navigation"
import { FoldViewport, PinnedBar, usePinnedFold } from "~/chat/pinned-fold"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"

const ESTIMATED_ROW_PX = 64
const LIST_STYLE = { flex: 1 }
const CONTENT_STYLE = { paddingVertical: 12 }
/** Where in the list's height the row a reveal scrolls to sits. */
const REVEAL_AT = 0.25
/** How many earlier pages a reveal reads for its rows before it gives up. */
const REVEAL_PAGES = 10
const REVEAL_FADE_MS = 1600

const rowKey = (row: TimelineRow) => row.key
const rowSize = (row: TimelineRow) => row.size
const callKey = (key: string) => key
const lastCallOf = (keys: readonly string[], wanted: readonly string[]) => keys.findLastIndex((key) => wanted.includes(key))

/** The row a reveal landed on, until its highlight fades or the reader scrolls, and how to let it go. */
const RevealedRow = createContext<{ key: string | null; settle: () => void }>({ key: null, settle: () => undefined })

/** The mark over the row `rowKey` while a reveal landed on it: a tint that fades, or an outline that stays until the
 * reader scrolls where the system asks for reduced motion. */
function RevealMark({ rowKey }: { rowKey: string }) {
  const { key, settle } = useContext(RevealedRow)
  const still = useReducedMotion()
  const fade = useRef(new Animated.Value(1)).current
  const revealed = key === rowKey
  useEffect(() => {
    if (!revealed || still) return
    fade.setValue(1)
    const fading = Animated.timing(fade, { toValue: 0, duration: REVEAL_FADE_MS, useNativeDriver: true })
    fading.start(({ finished }) => finished && settle())
    return () => fading.stop()
  }, [revealed, still, fade, settle])
  if (!revealed) return null
  return (
    <Animated.View
      testID="revealed-row"
      pointerEvents="none"
      style={still ? undefined : { opacity: fade }}
      className={`absolute inset-0 rounded-md border-2 border-primary ${still ? "" : "bg-primary/10"}`}
    />
  )
}

/** Scrolls a list to the last of its `items` that shows one of `site`'s keys, reading earlier pages for it while
 * there are any, and then calls `done`. `land` opens and scrolls to the item it found and answers the key it marks.
 * Where the call never shows, it says so and calls `done` too, and never lands on a neighbour. */
function useRowReveal<T>(
  items: readonly T[],
  site: CallSite | undefined,
  done: (() => void) | undefined,
  find: (items: readonly T[], keys: readonly string[]) => number,
  land: (item: T, index: number) => string,
  read?: () => void,
  reading = false
) {
  const [landed, setLanded] = useState<string | null>(null)
  const [seeking, setSeeking] = useState(false)
  const [lost, setLost] = useState(false)
  const paging = useRef<{ site: CallSite | undefined; pages: number }>({ site: undefined, pages: 0 })
  useEffect(() => {
    if (site === undefined) {
      setSeeking(false)
      return
    }
    if (paging.current.site !== site) {
      paging.current = { site, pages: 0 }
      setLost(false)
    }
    const index = find(items, site.keys)
    if (index < 0) {
      const reads = read !== undefined && paging.current.pages < REVEAL_PAGES
      setSeeking(reads || reading)
      if (reading) return
      if (reads) {
        paging.current.pages += 1
        read()
        return
      }
      setLost(true)
      done?.()
      return
    }
    setSeeking(false)
    setLanded(land(items[index]!, index))
    AccessibilityInfo.announceForAccessibility(SHOWING_CALL)
    done?.()
  }, [items, site, done, find, land, read, reading])
  const settle = useCallback(() => setLanded(null), [])
  const revealed = useMemo(() => ({ key: landed, settle }), [landed, settle])
  return { revealed, seeking, lost, dismiss: () => setLost(false) }
}

/** Where a reveal stands while it reads earlier pages for its call, or that the call never showed. */
function RevealStatus({ seeking, lost, dismiss }: { seeking: boolean; lost: boolean; dismiss: () => void }) {
  if (!seeking && !lost) return null
  return (
    <View testID="reveal-status" pointerEvents="box-none" className="absolute inset-x-0 top-14 items-center px-4">
      {lost ? (
        <Notice text={CALL_UNAVAILABLE} action={<IconButton icon={icons.close} size="sm" label={DISMISS} onPress={dismiss} />} />
      ) : (
        <Text accessibilityLiveRegion="polite" className="rounded-md bg-muted px-2 py-1 text-xs text-muted-foreground">{FINDING_CALL}</Text>
      )}
    </View>
  )
}

function renderCall({ item }: { item: string }) {
  return (
    <View className="px-4 py-1.5">
      <ToolRow id={item} />
      <RevealMark rowKey={item} />
    </View>
  )
}

/** The conversation of `sessionId`, or `source` where given, which stays at
 * its end while it grows unless the reader scrolled away from it. With
 * `footers`, each turn ends with what it took and cost. Scrolling to its top
 * calls `onStartReached`, which reads earlier pages, and the rows they add
 * keep the reader's place. It scrolls to `reveal`'s call, opening its row and
 * marking it, and then calls `onRevealed`. */
export const MessageList = memo(function MessageList({ sessionId, running, source, closeFind, footers = false, onStartReached, loadingEarlier = false, reveal, onRevealed }: {
  sessionId: string
  running: boolean
  source?: TranscriptSource
  closeFind?: () => void
  footers?: boolean
  onStartReached?: () => void
  loadingEarlier?: boolean
  reveal?: CallSite
  onRevealed?: () => void
}) {
  const own = useSessionTranscript(sessionId)
  const transcript = source ?? own
  const rows = useRows(transcript)
  const list = useRef<LegendListRef>(null)
  const follow = useListFollow(list, transcript, rows.length, rows.at(-1)?.key)
  const contentTop = useCallback(() => list.current?.getNativeScrollRef()?.getInnerViewRef()?.getBoundingClientRect().top, [])
  const { registry, pinned } = usePinnedFold(contentTop, follow.offset)
  const [selected, select] = useState<string | null>(null)
  const active = closeFind ? selected : null
  const foldScope = useContext(FoldScope)
  const { release } = follow
  const land = useCallback(
    (row: TimelineRow, index: number) => {
      const opened = row.kind === "work-group" ? [row.key, ...row.ids.filter((id) => reveal?.expand && reveal.keys.includes(id))] : reveal?.expand ? [row.id] : []
      for (const key of opened) openRow(`${foldScope}:${key}`)
      release()
      void list.current?.scrollToIndex({ index, viewPosition: REVEAL_AT, animated: false })
      return row.key
    },
    [reveal, foldScope, release]
  )
  const revealing = useRowReveal(rows, reveal, onRevealed, lastRowOf, land, onStartReached, loadingEarlier)
  const renderRow = useCallback(({ item }: { item: TimelineRow }) => (
    <View testID={`timeline-${item.key}`} accessibilityState={{ selected: item.key === active }} className={`px-4 py-1.5 ${item.key === active ? "bg-accent border-l-2 border-primary" : ""}`}>
      <TimelineItem row={item} />
      {footers && item.footer !== null && <TurnFooter messageId={item.footer} />}
      <RevealMark rowKey={item.key} />
    </View>
  ), [active, footers])
  const unseen = unseenLabel(follow.state)
  function showPinnedHeader() {
    const origin = contentTop()
    if (!pinned || origin === undefined) return
    follow.release()
    const top = pinned.header.getBoundingClientRect().top - origin
    void list.current?.scrollToOffset({ offset: Math.max(0, top - LIST_TOP_PX), animated: false })
  }
  return (
    <TranscriptContext value={transcript}>
      <ConversationRunning value={running}>
        <RevealedRow value={revealing.revealed}>
          <FoldViewport value={registry}>
            <View onLayout={registry.measure} className="flex-1">
              <LegendList
                ref={list}
                testID="message-list"
                data={rows}
                extraData={active}
                keyExtractor={rowKey}
                getItemType={rowSize}
                renderItem={renderRow}
                recycleItems={false}
                estimatedItemSize={ESTIMATED_ROW_PX}
                initialScrollAtEnd
                alignItemsAtEnd
                maintainScrollAtEnd={follow.state.mode === "following"}
                onScrollBeginDrag={({ nativeEvent }) => { follow.offset.current = nativeEvent.contentOffset.y; follow.dragging.current = true; revealing.revealed.settle() }}
                onScrollEndDrag={({ nativeEvent }) => { follow.scrolled(nativeEvent); follow.dragging.current = false }}
                onMomentumScrollBegin={() => { follow.dragging.current = true }}
                onMomentumScrollEnd={({ nativeEvent }) => { follow.scrolled(nativeEvent); follow.dragging.current = false }}
                onScroll={({ nativeEvent }) => { follow.scrolled(nativeEvent); registry.measure() }}
                onItemSizeChanged={registry.measure}
                scrollEventThrottle={16}
                maintainVisibleContentPosition
                onStartReached={onStartReached}
                ListHeaderComponent={loadingEarlier ? <ActivityIndicator testID="loading-earlier" accessibilityLabel={LOADING_EARLIER} className="py-2" /> : undefined}
                keyboardShouldPersistTaps="handled"
                style={LIST_STYLE}
                contentContainerStyle={CONTENT_STYLE}
              />
              <View pointerEvents="box-none" className="absolute inset-x-0 top-0 flex-row justify-end">
                {pinned && <PinnedBar fold={pinned} go={showPinnedHeader} />}
                <TurnPicker rows={rows} transcript={transcript} go={follow.go} />
              </View>
              <RevealStatus seeking={revealing.seeking} lost={revealing.lost} dismiss={revealing.dismiss} />
              {follow.state.mode === "released" && (
                <Pressable testID="jump-to-latest" accessibilityRole="button" onPress={follow.resume} className="absolute bottom-3 min-h-11 flex-row items-center gap-1.5 self-center rounded-full border border-border bg-secondary px-4">
                  <Icon icon={icons.latest} size="sm" className="text-secondary-foreground" />
                  <Text className="text-secondary-foreground">{JUMP_TO_LATEST}{unseen && ` · ${unseen}`}</Text>
                </Pressable>
              )}
            </View>
          </FoldViewport>
        </RevealedRow>
        {closeFind && <FindBar rows={rows} transcript={transcript} go={follow.go} selected={selected} select={select} close={closeFind} />}
      </ConversationRunning>
    </TranscriptContext>
  )
})

/** The calls `keys` of the transcript of `sessionId`, as a list of their
 * own, which stays at its end while it grows, and scrolls to `reveal`'s call. */
export function CallList({ sessionId, keys, reveal, onRevealed }: { sessionId: string; keys: readonly string[]; reveal?: CallSite; onRevealed?: () => void }) {
  const list = useRef<LegendListRef>(null)
  const land = useCallback((key: string, index: number) => {
    void list.current?.scrollToIndex({ index, viewPosition: REVEAL_AT, animated: false })
    return key
  }, [])
  const revealing = useRowReveal(keys, reveal, onRevealed, lastCallOf, land)
  return (
    <TranscriptContext value={useSessionTranscript(sessionId)}>
      <View className="flex-1">
        <RevealedRow value={revealing.revealed}>
          <LegendList
            ref={list}
            testID="call-list"
            data={keys}
            keyExtractor={callKey}
            renderItem={renderCall}
            recycleItems={false}
            estimatedItemSize={ESTIMATED_ROW_PX}
            initialScrollAtEnd
            alignItemsAtEnd
            maintainScrollAtEnd={revealing.revealed.key === null}
            onScrollBeginDrag={revealing.revealed.settle}
            keyboardShouldPersistTaps="handled"
            style={LIST_STYLE}
            contentContainerStyle={CONTENT_STYLE}
          />
        </RevealedRow>
        <RevealStatus seeking={revealing.seeking} lost={revealing.lost} dismiss={revealing.dismiss} />
      </View>
    </TranscriptContext>
  )
}
