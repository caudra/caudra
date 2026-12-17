import type { LucideIcon } from "lucide-react-native"
import type { ReactNode } from "react"
import { ActivityIndicator, Pressable, Text, View } from "react-native"

import { formatElapsed } from "@/chat/clock"
import { BLANK_CLOCK, BOXED_CLOCK, rowName, type HeaderClock, type HeaderParts } from "@/chat/tools/model"
import type { Execution } from "@/chat/types"
import { Clock } from "~/chat/clock"
import { useFoldHeader } from "~/chat/pinned-fold"
import { HeaderNotes } from "~/chat/row-details"
import { MONO } from "~/markdown/fonts"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

const STATE_ICONS: Record<Exclude<Execution, "running" | "cancelling">, LucideIcon> = {
  drafting: icons.toolState.drafting,
  queued: icons.toolState.queued,
  awaitingApproval: icons.permission,
  succeeded: icons.check,
  failed: icons.close,
  cancelled: icons.stop,
  unknown: icons.toolState.unknown,
}
const TONE_CLASSES: Record<NonNullable<HeaderParts["tone"]>, string> = {
  failed: "text-destructive",
  warning: "text-muted-foreground",
  attention: "text-primary",
}

/** A line that opens to more on a tap, and offers its row's actions on a long press where it has any. A chat
 * row's line says by its state and icon that it opens, so only a fold inside a body, `marked`, draws a chevron.
 * `action` stands beside the line, apart from what a tap on the line does. A `headless` fold draws only what it
 * holds, in the same place, so what it holds stays as it is when the line comes. */
export function Fold({
  line,
  open,
  toggle,
  onLongPress,
  marked = false,
  headless = false,
  action,
  children,
}: {
  line: ReactNode
  open: boolean
  toggle: (() => void) | null
  onLongPress?: () => void
  marked?: boolean
  headless?: boolean
  action?: ReactNode
  children?: ReactNode
}) {
  const pin = useFoldHeader(line, open && !headless ? toggle : null)
  const actionable = toggle !== null || onLongPress !== undefined
  const header = (
    <Pressable
      ref={pin.header}
      onLayout={pin.onLayout}
      testID="fold"
      disabled={!actionable}
      accessibilityRole={actionable ? "button" : undefined}
      accessibilityState={toggle === null ? undefined : { expanded: open }}
      onPress={toggle ?? undefined}
      onLongPress={onLongPress}
      className={`${actionable ? "min-h-11" : "min-h-8"} ${action ? "min-w-0 flex-1" : ""} flex-row items-center gap-2`}
    >
      {marked && <FoldMark open={toggle === null ? undefined : open} />}
      {line}
    </Pressable>
  )
  return (
    <View ref={pin.frame} onLayout={pin.onLayout} className="gap-1">
      {headless ? null : action ? <View className="flex-row items-center">{header}{action}</View> : header}
      {open && children}
    </View>
  )
}

/** A chevron that turns down while its fold is open, or the room for one where nothing opens. */
export function FoldMark({ open }: { open: boolean | undefined }) {
  if (open === undefined) return <View className="w-4" />
  return <Icon icon={open ? icons.down : icons.forward} size="sm" className="text-muted-foreground" />
}

/** A call's state as one icon, named for screen readers. A finished call that went wrong shows a warning, never a
 * check, and one the response left behind a dash, never a cross. */
function StateMark({ parts }: { parts: HeaderParts }) {
  if (parts.execution === "running" || parts.execution === "cancelling") return <ActivityIndicator size="small" accessibilityLabel={parts.state} />
  const icon = parts.abandoned ? icons.toolState.abandoned : parts.problem !== null ? icons.notice.warning : STATE_ICONS[parts.execution]
  return <View accessible accessibilityRole="image" accessibilityLabel={parts.state}>
    <Icon icon={icon} size="sm" className={parts.tone === null ? "text-muted-foreground" : TONE_CLASSES[parts.tone]} />
  </View>
}

const CLOCK_CLASSES = "text-xs text-muted-foreground"

/** How long a call has run while it runs, or took once it ended, where its tool is timed. */
function LineClock({ clock }: { clock: HeaderClock }) {
  if (clock === null || clock === BLANK_CLOCK || clock === BOXED_CLOCK) return null
  if ("since" in clock) return <Clock since={clock.since} testID="tool-clock-running" className={CLOCK_CLASSES} />
  return <Text testID="tool-clock" className={CLOCK_CLASSES}>{formatElapsed(clock.ms)}</Text>
}

/** A call's header: how it stands, its verb and target, which take the width, what qualifies its state, and its time. */
export function ToolLine({ parts, icon, stateless = false }: { parts: HeaderParts; icon: LucideIcon; stateless?: boolean }) {
  return (
    <View accessibilityLabel={stateless ? rowName(parts) : `${rowName(parts)}, ${parts.state}`} className="min-w-0 flex-1 flex-row items-center gap-2">
      {!stateless && <StateMark parts={parts} />}
      <Icon icon={icon} size="sm" className="text-muted-foreground" />
      <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-foreground">
        <Text className="font-medium">{parts.verb}</Text>
        {parts.target !== "" && (
          <Text style={parts.literal ? MONO : undefined} className="text-muted-foreground">
            {` ${parts.target}`}
          </Text>
        )}
      </Text>
      {parts.qualifier !== null && parts.qualifier !== parts.state && (
        <Text numberOfLines={1} className={`max-w-24 text-xs ${parts.tone === null ? "text-muted-foreground" : TONE_CLASSES[parts.tone]}`}>
          {parts.qualifier}
        </Text>
      )}
      <HeaderNotes parts={parts} />
      <LineClock clock={parts.clock} />
    </View>
  )
}
