import { LegendList, type LegendListRef } from "@legendapp/list/react-native"
import { memo, useCallback, useRef, useState } from "react"
import { ActivityIndicator, Pressable, Text, View } from "react-native"

import { LOADING_EARLIER } from "@/chat/children/words"
import { JUMP_TO_LATEST, LIST_TOP_PX, unseenLabel } from "@/chat/follow"
import { ConversationRunning } from "@/chat/streaming"
import type { TimelineRow } from "@/chat/timeline"
import { TranscriptContext, useRows, useSessionTranscript, type TranscriptSource } from "@/chat/transcript"
import { TimelineItem, ToolRow } from "~/chat/rows"
import { useListFollow } from "~/chat/list-follow"
import { TurnFooter } from "~/chat/turn-footer"
import { FindBar, TurnPicker } from "~/chat/navigation"
import { FoldViewport, PinnedBar, usePinnedFold } from "~/chat/pinned-fold"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

const ESTIMATED_ROW_PX = 64
const LIST_STYLE = { flex: 1 }
const CONTENT_STYLE = { paddingVertical: 12 }

const rowKey = (row: TimelineRow) => row.key
const rowSize = (row: TimelineRow) => row.size
const callKey = (key: string) => key

function renderCall({ item }: { item: string }) {
  return (
    <View className="px-4 py-1.5">
      <ToolRow id={item} />
    </View>
  )
}

/** The conversation of `sessionId`, or `source` where given, which stays at
 * its end while it grows unless the reader scrolled away from it. With
 * `footers`, each turn ends with what it took and cost. Scrolling to its top
 * calls `onStartReached`, which reads earlier pages, and the rows they add
 * keep the reader's place. */
export const MessageList = memo(function MessageList({ sessionId, running, source, closeFind, footers = false, onStartReached, loadingEarlier = false }: {
  sessionId: string
  running: boolean
  source?: TranscriptSource
  closeFind?: () => void
  footers?: boolean
  onStartReached?: () => void
  loadingEarlier?: boolean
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
  const renderRow = useCallback(({ item }: { item: TimelineRow }) => (
    <View testID={`timeline-${item.key}`} accessibilityState={{ selected: item.key === active }} className={`px-4 py-1.5 ${item.key === active ? "bg-accent border-l-2 border-primary" : ""}`}>
      <TimelineItem row={item} />
      {footers && item.footer !== null && <TurnFooter messageId={item.footer} />}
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
              onScrollBeginDrag={({ nativeEvent }) => { follow.offset.current = nativeEvent.contentOffset.y; follow.dragging.current = true }}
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
            {follow.state.mode === "released" && (
              <Pressable testID="jump-to-latest" accessibilityRole="button" onPress={follow.resume} className="absolute bottom-3 min-h-11 flex-row items-center gap-1.5 self-center rounded-full border border-border bg-secondary px-4">
                <Icon icon={icons.latest} size="sm" className="text-secondary-foreground" />
                <Text className="text-secondary-foreground">{JUMP_TO_LATEST}{unseen && ` · ${unseen}`}</Text>
              </Pressable>
            )}
          </View>
        </FoldViewport>
        {closeFind && <FindBar rows={rows} transcript={transcript} go={follow.go} selected={selected} select={select} close={closeFind} />}
      </ConversationRunning>
    </TranscriptContext>
  )
})

/** The calls `keys` of the transcript of `sessionId`, as a list of their
 * own, which stays at its end while it grows. */
export function CallList({ sessionId, keys }: { sessionId: string; keys: readonly string[] }) {
  return (
    <TranscriptContext value={useSessionTranscript(sessionId)}>
      <LegendList
        testID="call-list"
        data={keys}
        keyExtractor={callKey}
        renderItem={renderCall}
        recycleItems={false}
        estimatedItemSize={ESTIMATED_ROW_PX}
        initialScrollAtEnd
        alignItemsAtEnd
        maintainScrollAtEnd
        keyboardShouldPersistTaps="handled"
        style={LIST_STYLE}
        contentContainerStyle={CONTENT_STYLE}
      />
    </TranscriptContext>
  )
}
