import { createContext, useContext, useState } from "react"
import { ActivityIndicator, Pressable, Text, View } from "react-native"

import { formatElapsed } from "@/chat/clock"
import {
  DECISION_DETAILS,
  decisionChips,
  decisionHeadline,
  DECISIONS_TITLE,
  decisionsLabel,
  decisionTone,
  screeningTag,
  SHADOW_TAG,
  warningChips,
  type DecisionChip,
  type DecisionTone,
} from "@/chat/decisions"
import { scoreLine } from "@/chat/tools/decision-answers"
import { ServicesContext } from "@/chat/transcript"
import type { Decision } from "@/chat/types"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { Clock } from "~/chat/clock"

const DECISION_GLYPH = "◆"
const LOUD_TEXT = "text-amber-700 dark:text-amber-400"
const CHIP_CLASSES: Record<DecisionTone, string> = {
  quiet: "text-muted-foreground opacity-70",
  shadow: "text-muted-foreground opacity-70",
  pending: "bg-primary/10 text-primary",
  acted: "bg-primary/10 text-primary",
  loud: `bg-amber-500/15 ${LOUD_TEXT}`,
}
const TONE_TEXT: Record<DecisionTone, string> = {
  quiet: "text-muted-foreground",
  shadow: "text-muted-foreground",
  pending: "text-primary",
  acted: "text-primary",
  loud: LOUD_TEXT,
}
const TIME_CLASSES = "text-xs text-muted-foreground"

/** The decisions the outermost call holds for itself and every call inside
 * it, by full id, which each batch or snippet below shows on the call each is about. */
export const CallDecisions = createContext<readonly Decision[] | undefined>(undefined)

/** A probability as a thin bar, bright for what won or was kept. */
export function Meter({ value, bright }: { value: number; bright: boolean }) {
  return (
    <View className="h-1.5 w-12 overflow-hidden rounded-full bg-muted">
      <View className={`h-full rounded-full ${bright ? "bg-primary" : "bg-muted-foreground/40"}`} style={{ width: `${Math.round(value * 100)}%` }} />
    </View>
  )
}

function Tag({ text, loud = false }: { text: string; loud?: boolean }) {
  return <Text className={`rounded px-1 text-xs ${loud ? `bg-amber-500/15 ${LOUD_TEXT}` : "bg-muted text-muted-foreground"}`}>{text}</Text>
}

function DetailLine({ text }: { text: string }) {
  const scored = scoreLine(text)
  if (scored === null) return <Text selectable className="text-xs text-muted-foreground">{text}</Text>
  return (
    <View testID="decision-score" className="flex-row items-center gap-2">
      <Meter value={scored.score} bright={!scored.missed} />
      <Text className="w-9 text-xs text-muted-foreground">{scored.score.toFixed(2)}</Text>
      <Text numberOfLines={1} className={`min-w-0 flex-1 text-xs ${scored.missed ? "text-muted-foreground" : "text-foreground"}`}>{scored.label}</Text>
      {scored.verdict !== null && <Tag text={scored.verdict} />}
    </View>
  )
}

function DecisionDetail({ decision }: { decision: Decision }) {
  const tone = decisionTone(decision)
  const details = decision.state === "pending" ? [] : decision.details
  return (
    <View testID="decision-detail" className="gap-1 border-l-2 border-border pl-3">
      <View className="flex-row flex-wrap items-center gap-1.5">
        {decision.state === "pending" ? <ActivityIndicator size="small" /> : <Text className={`text-xs ${TONE_TEXT[tone]}`}>{DECISION_GLYPH}</Text>}
        <Text numberOfLines={1} className="min-w-0 shrink text-xs text-muted-foreground">{decision.label}</Text>
        {decision.state === "settled" && decision.outcome === "shadow" && <Tag text={SHADOW_TAG} />}
        {decision.state === "settled" && decision.screening && <Tag text={screeningTag(decision.screening)} loud />}
        <View className="flex-1" />
        {decision.state === "pending"
          ? decision.since !== null && <Clock since={decision.since} className={TIME_CLASSES} />
          : decision.took !== undefined && <Text className={TIME_CLASSES}>{formatElapsed(decision.took)}</Text>}
      </View>
      <Text selectable className={`text-sm ${tone === "quiet" || tone === "shadow" ? "text-muted-foreground" : "font-medium text-foreground"}`}>{decisionHeadline(decision)}</Text>
      {details.map((line, index) => <DetailLine key={index} text={line} />)}
    </View>
  )
}

function Chip({ chip }: { chip: DecisionChip }) {
  return (
    <View testID="decision-chip" className={`flex-row items-center gap-1 rounded px-1.5 py-0.5 ${CHIP_CLASSES[chip.tone]}`}>
      {chip.tone === "pending" ? <ActivityIndicator size="small" /> : <Text className={`text-xs ${TONE_TEXT[chip.tone]}`}>{DECISION_GLYPH}</Text>}
      <Text className={`text-xs ${TONE_TEXT[chip.tone]}`}>{chip.words}</Text>
      {chip.since != null ? <Clock since={chip.since} className={TIME_CLASSES} /> : chip.took !== undefined && <Text className={TIME_CLASSES}>{formatElapsed(chip.took)}</Text>}
    </View>
  )
}

/** What was decided about a row, counted into one chip as a phone shows it,
 * or the loud ones of a folded run as `warnings`, which open to each
 * decision's details. Nothing where the session hides decisions. */
export function DecisionChips({ decisions, warnings = false }: { decisions?: readonly Decision[]; warnings?: boolean }) {
  const { showDecisions = true } = useContext(ServicesContext)
  const [open, setOpen] = useState(false)
  if (!showDecisions || !decisions?.length) return null
  const chips = warnings ? warningChips(decisions.length) : decisionChips(decisions, true)
  return (
    <>
      <Pressable
        testID="decision-chips"
        accessibilityRole="button"
        accessibilityLabel={decisionsLabel(decisions)}
        onPress={() => setOpen(true)}
        className="min-h-11 flex-row flex-wrap items-center gap-1 self-start"
      >
        {chips.map((chip, index) => <Chip key={index} chip={chip} />)}
      </Pressable>
      {open && (
        <BottomSheet visible testID="decision-sheet" onClose={() => setOpen(false)} header={<SheetTitle>{DECISIONS_TITLE}</SheetTitle>}>
          <View accessibilityLabel={DECISION_DETAILS} className="gap-3">
            {decisions.map((decision, index) => <DecisionDetail key={index} decision={decision} />)}
          </View>
        </BottomSheet>
      )}
    </>
  )
}
