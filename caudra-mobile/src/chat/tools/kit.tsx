import { createContext, useMemo, useState, type ReactNode } from "react"
import { Pressable, ScrollView, Text, View } from "react-native"

import { useClippedText } from "@/headless/clipped"
import type { Runner } from "@/chat/tools/nested"
import { moreEntries, PAGE_ENTRIES } from "@/chat/tools/output"
import { useLiveTail } from "@/chat/transcript"
import { MONO } from "~/markdown/fonts"

const NO_OUTPUT = "No output"
const TAIL_LINES = 8
const TAIL_CHARS = 2000
const LINE_END = /\n$/

/** Set around a call's output while it is still being written, which the server is not asked to diff yet. */
export const LiveOutput = createContext(false)

/** Set around the output of a call whose change did not land: it failed, was
 * stopped or denied, or ended with only the preview of what it would write. */
export const NotApplied = createContext(false)

/** Whether the header over a body already says how its command exited, as
 * every header does but the one over an output loaded later. */
export const ExitInHeader = createContext(true)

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

/** A button under a body that does what it says, as wide as its words and as tall as a finger. */
export function BodyButton({ label, disabled = false, onPress }: { label: string; disabled?: boolean; onPress: () => void }) {
  return (
    <Pressable accessibilityRole="button" disabled={disabled} onPress={onPress} className="min-h-11 justify-center self-start">
      <Text className={`text-sm ${disabled ? "text-muted-foreground" : "text-primary"}`}>{label}</Text>
    </Pressable>
  )
}

/** The first `page` entries of `entries` and each page after them the reader asked for, and the offer of the rest while any remain. */
export function usePaged<T>(entries: readonly T[], page = PAGE_ENTRIES): { shown: readonly T[]; more: ReactNode } {
  const [limit, setLimit] = useState(page)
  const remaining = entries.length - limit
  const shown = useMemo(() => (remaining > 0 ? entries.slice(0, limit) : entries), [entries, limit, remaining])
  return {
    shown,
    more: remaining > 0 && <BodyButton label={moreEntries(remaining)} onPress={() => setLimit(limit + page)} />,
  }
}

/** `entries` a page at a time, with the offer of the rest under them. */
export function Entries<T>({ entries, children }: { entries: readonly T[]; children: (entry: T, index: number) => ReactNode }) {
  const { shown, more } = usePaged(entries)
  return (
    <>
      {shown.map(children)}
      {more}
    </>
  )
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
