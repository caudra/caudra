import type { LucideIcon } from "lucide-react-native"
import type { ReactNode } from "react"
import { ActivityIndicator, Pressable, Text, View } from "react-native"

import { formatElapsed } from "@/chat/clock"
import { BLANK_CLOCK, rowName, type HeaderClock, type HeaderParts } from "@/chat/tools/model"
import type { Execution } from "@/chat/types"
import { Clock } from "~/chat/clock"
import { useFoldHeader } from "~/chat/pinned-fold"
import { HeaderNotes } from "~/chat/row-details"
import { MONO } from "~/markdown/fonts"
import { Icon } from "~/ui/icon"

const STATE_GLYPHS: Record<Exclude<Execution, "running" | "cancelling">, string> = {
  drafting: "◌",
  queued: "○",
  awaitingApproval: "✋",
  succeeded: "✓",
  failed: "✕",
  cancelled: "■",
  unknown: "?",
}
const PROBLEM_GLYPH = "⚠"
const ABANDONED_GLYPH = "–"
export const OPEN_MARK = "▾"
export const CLOSED_MARK = "▸"
export const TONE_CLASSES: Record<NonNullable<HeaderParts["tone"]>, string> = {
  failed: "text-destructive",
  warning: "text-muted-foreground",
  attention: "text-primary",
}

/** A line that opens to more on a tap, and offers its row's actions on a long press where it has any. */
export function Fold({ line, open, toggle, onLongPress, children }: { line: ReactNode; open: boolean; toggle: (() => void) | null; onLongPress?: () => void; children?: ReactNode }) {
  const pin = useFoldHeader(line, open ? toggle : null)
  const actionable = toggle !== null || onLongPress !== undefined
  return (
    <View ref={pin.frame} onLayout={pin.onLayout} className="gap-1">
      <Pressable
        ref={pin.header}
        onLayout={pin.onLayout}
        testID="fold"
        disabled={!actionable}
        accessibilityRole={actionable ? "button" : undefined}
        accessibilityState={toggle === null ? undefined : { expanded: open }}
        onPress={toggle ?? undefined}
        onLongPress={onLongPress}
        className={`${actionable ? "min-h-11" : "min-h-8"} flex-row items-center gap-2`}
      >
        <Text className="w-3 text-xs text-muted-foreground">{toggle === null ? "" : open ? OPEN_MARK : CLOSED_MARK}</Text>
        {line}
      </Pressable>
      {open && children}
    </View>
  )
}

function StateMark({ parts }: { parts: HeaderParts }) {
  if (parts.execution === "running" || parts.execution === "cancelling") return <ActivityIndicator size="small" />
  const glyph = parts.abandoned ? ABANDONED_GLYPH : parts.problem !== null ? PROBLEM_GLYPH : STATE_GLYPHS[parts.execution]
  return <Text className={`w-4 text-center text-sm ${parts.tone === null ? "text-muted-foreground" : TONE_CLASSES[parts.tone]}`}>{glyph}</Text>
}

const CLOCK_CLASSES = "text-xs text-muted-foreground"

/** How long a call has run while it runs, or took once it ended, where its tool is timed. */
function LineClock({ clock }: { clock: HeaderClock }) {
  if (clock === null || clock === BLANK_CLOCK) return null
  if ("since" in clock) return <Clock since={clock.since} testID="tool-clock-running" className={CLOCK_CLASSES} />
  return <Text testID="tool-clock" className={CLOCK_CLASSES}>{formatElapsed(clock.ms)}</Text>
}

/** A call's header: how it stands, its verb and target, what qualifies its state, and its time. */
export function ToolLine({ parts, icon }: { parts: HeaderParts; icon: LucideIcon }) {
  return (
    <View accessibilityLabel={`${rowName(parts)}, ${parts.state}`} className="min-w-0 flex-1 flex-row items-center gap-2">
      <StateMark parts={parts} />
      <Icon icon={icon} size="sm" className="text-muted-foreground" />
      <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-foreground">
        <Text className="font-medium">{parts.verb}</Text>
        {parts.target !== "" && (
          <Text style={parts.literal ? MONO : undefined} className="text-muted-foreground">
            {` ${parts.target}`}
          </Text>
        )}
      </Text>
      {parts.qualifier !== null && (
        <Text numberOfLines={1} className={`max-w-32 text-xs ${parts.tone === null ? "text-muted-foreground" : TONE_CLASSES[parts.tone]}`}>
          {parts.qualifier}
        </Text>
      )}
      <HeaderNotes parts={parts} />
      <LineClock clock={parts.clock} />
    </View>
  )
}
