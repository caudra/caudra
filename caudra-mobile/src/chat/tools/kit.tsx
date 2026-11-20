import type { ReactNode } from "react"
import { Pressable, ScrollView, Text, View } from "react-native"

import { useClippedText } from "@/headless/clipped"
import type { Runner } from "@/chat/tools/nested"
import { useLiveTail } from "@/chat/transcript"
import { MONO } from "~/markdown/fonts"

const NO_OUTPUT = "No output"
const TAIL_LINES = 8
const TAIL_CHARS = 2000
const LINE_END = /\n$/

/** What every body is drawn with: its output's value, how deep it sits under
 * other calls, the call whose output it is as the runner of calls of its own,
 * and the input of that call, where one is known. */
export interface BodyProps<V> {
  value: V
  depth: number
  runner?: Runner
  input?: unknown
}

/** Text as it was printed, a page at a time, scrolling sideways. */
export function TextBlock({ text }: { text: string }) {
  const { shown, more, showMore } = useClippedText(text)
  return (
    <View className="gap-1">
      <ScrollView horizontal className="rounded-md bg-muted" contentContainerClassName="p-2">
        <Text selectable style={MONO} className="text-xs text-foreground">
          {shown === "" ? NO_OUTPUT : shown}
        </Text>
      </ScrollView>
      {more !== null && (
        <Pressable testID="tool-show-more" onPress={showMore} className="min-h-8 justify-center">
          <Text className="text-xs text-primary">{more}</Text>
        </Pressable>
      )}
    </View>
  )
}

export function Caption({ children }: { children: ReactNode }) {
  return <Text className="text-xs font-medium text-muted-foreground">{children}</Text>
}

/** The last lines the call `child`, run by the call whose row is `id`, printed while it runs. */
export function LiveTail({ id, child }: { id: string; child: string }) {
  const tail = useLiveTail(id, child)
  if (tail === "") return null
  const shown = tail.replace(LINE_END, "").split("\n").slice(-TAIL_LINES).join("\n").slice(-TAIL_CHARS)
  return (
    <Text testID="live-tail" style={MONO} className="rounded-md bg-muted p-2 text-xs text-muted-foreground">
      {shown}
    </Text>
  )
}
