import { useEffect, useMemo, useState } from "react"
import { Pressable, Text, TextInput, View } from "react-native"

import { CLOSE_FIND, CONVERSATION_TURNS, FIND, matchCount, matchingRows, NEXT_MATCH, PREVIOUS_MATCH, turnLabel, turnStops } from "@/chat/navigation"
import type { TimelineRow } from "@/chat/timeline"
import { usePicked, type TranscriptSource } from "@/chat/transcript"
import type { Transcript } from "@/chat/types"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

type NavigationProps = { rows: readonly TimelineRow[]; transcript: TranscriptSource; go: (index: number) => void }

const entitiesOf = (transcript: Transcript) => transcript.entities

/** The find bar, open only while the reader finds, reads the transcript's
 * text as it streams, so a match growing inside a row counts without the list
 * drawing again. */
export function FindBar({ rows, transcript, go, selected, select, close }: NavigationProps & { selected: string | null; select: (key: string | null) => void; close: () => void }) {
  const [query, setQuery] = useState("")
  const entities = usePicked(transcript, entitiesOf)
  const matches = useMemo(() => matchingRows(rows, entities, query), [rows, entities, query])
  const current = Math.max(0, matches.findIndex((index) => rows[index].key === selected))
  const index = matches[current]
  const key = rows[index]?.key ?? null
  useEffect(() => {
    if (selected === key) return
    select(key)
    if (key !== null) go(index)
  }, [index, key, go, selected, select])
  const step = (by: number) => {
    if (matches.length) {
      const next = (current + by + matches.length) % matches.length
      const index = matches[next]
      select(rows[index].key)
      go(index)
    }
  }
  return <View className="flex-row items-center border-t border-border bg-background px-2">
    <TextInput autoFocus accessibilityLabel={FIND} placeholder={FIND} value={query} onChangeText={(value) => { setQuery(value); select(null) }}
      returnKeyType="search" submitBehavior="submit" onSubmitEditing={() => step(1)} className="min-w-0 flex-1 text-foreground" />
    <Text accessibilityLiveRegion="polite" className="text-xs text-muted-foreground">{matchCount(current, matches.length)}</Text>
    <IconButton icon={icons.up} label={PREVIOUS_MATCH} disabled={!matches.length} onPress={() => step(-1)} />
    <IconButton icon={icons.down} label={NEXT_MATCH} disabled={!matches.length} onPress={() => step(1)} />
    <IconButton icon={icons.close} label={CLOSE_FIND} onPress={close} />
  </View>
}

export function TurnPicker({ rows, transcript, go }: NavigationProps) {
  const [open, setOpen] = useState(false)
  const turns = useMemo(() => turnStops(rows), [rows])
  if (turns.length < 2) return null
  return <View className="rounded-md bg-background">
    <IconButton icon={icons.queue} label={CONVERSATION_TURNS} onPress={() => setOpen(true)} />
    {open && <BottomSheet visible testID="turn-picker" onClose={() => setOpen(false)} header={<SheetTitle>{CONVERSATION_TURNS}</SheetTitle>}>
      {turns.map(({ index, id }, i) => {
        const item = transcript.get().entities[id]
        const prompt = item?.type === "message" ? item.text : ""
        return <Pressable key={id} accessibilityRole="button" accessibilityLabel={turnLabel(i)} accessibilityHint={prompt} onPress={() => { setOpen(false); go(index) }} className="min-h-11 justify-center">
          <Text numberOfLines={2} className="text-foreground">{`${i + 1}. ${prompt}`}</Text>
        </Pressable>
      })}
    </BottomSheet>}
  </View>
}
