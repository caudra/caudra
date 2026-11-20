import type { LucideIcon } from "lucide-react-native"
import type { ReactNode } from "react"
import { ActivityIndicator, Pressable, Text, View } from "react-native"

import { rowName, type HeaderParts } from "@/chat/tools/model"
import type { Execution } from "@/chat/types"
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
const OPEN_MARK = "▾"
const CLOSED_MARK = "▸"
export const TONE_CLASSES: Record<NonNullable<HeaderParts["tone"]>, string> = {
  failed: "text-destructive",
  warning: "text-muted-foreground",
  attention: "text-primary",
}

/** A line that opens to more on a tap. */
export function Fold({ line, open, toggle, children }: { line: ReactNode; open: boolean; toggle: (() => void) | null; children?: ReactNode }) {
  const pin = useFoldHeader(line, open ? toggle : null)
  return (
    <View ref={pin.frame} onLayout={pin.onLayout} className="gap-1">
      <Pressable
        ref={pin.header}
        onLayout={pin.onLayout}
        testID="fold"
        disabled={toggle === null}
        accessibilityState={toggle === null ? undefined : { expanded: open }}
        onPress={toggle ?? undefined}
        className="min-h-8 flex-row items-center gap-2"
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

/** A call's header: how it stands, its verb and target, and what qualifies its state. */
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
    </View>
  )
}
