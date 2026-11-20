import { LegendList } from "@legendapp/list/react-native"
import { View } from "react-native"

import { ConversationRunning } from "@/chat/streaming"
import type { TimelineRow } from "@/chat/timeline"
import { TranscriptContext, useRows, useSessionTranscript, type TranscriptSource } from "@/chat/transcript"
import { TimelineItem, ToolRow } from "~/chat/rows"

const ESTIMATED_ROW_PX = 64
const LIST_STYLE = { flex: 1 }
const CONTENT_STYLE = { paddingVertical: 12 }

const rowKey = (row: TimelineRow) => row.key
const rowSize = (row: TimelineRow) => row.size
const callKey = (key: string) => key

function renderRow({ item }: { item: TimelineRow }) {
  return (
    <View className="px-4 py-1.5">
      <TimelineItem row={item} />
    </View>
  )
}

function renderCall({ item }: { item: string }) {
  return (
    <View className="px-4 py-1.5">
      <ToolRow id={item} />
    </View>
  )
}

/** The conversation of `sessionId`, or `source` where given, which stays at
 * its end while it grows unless the reader scrolled away from it. */
export function MessageList({ sessionId, running, source }: { sessionId: string; running: boolean; source?: TranscriptSource }) {
  const own = useSessionTranscript(sessionId)
  const transcript = source ?? own
  const rows = useRows(transcript)
  return (
    <TranscriptContext value={transcript}>
      <ConversationRunning value={running}>
        <LegendList
          testID="message-list"
          data={rows}
          keyExtractor={rowKey}
          getItemType={rowSize}
          renderItem={renderRow}
          recycleItems={false}
          estimatedItemSize={ESTIMATED_ROW_PX}
          initialScrollAtEnd
          alignItemsAtEnd
          maintainScrollAtEnd
          maintainVisibleContentPosition
          keyboardShouldPersistTaps="handled"
          style={LIST_STYLE}
          contentContainerStyle={CONTENT_STYLE}
        />
      </ConversationRunning>
    </TranscriptContext>
  )
}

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
