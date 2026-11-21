import { Text, View } from "react-native"

import {
  ANSWER_LEADS,
  confidenceWords,
  KIND_TAGS,
  keptWords,
  modelWords,
  notKeptWords,
  optionLabel,
  percent,
  RELEVANT_AT,
  runnerUpWords,
  scaleOf,
  thresholdWords,
  topWords,
  type DecisionAnswer,
  type Verdict,
} from "@/chat/tools/decision-answers"
import { Meter } from "~/chat/decisions"

const MUTED = "text-xs text-muted-foreground"
const WORD_SEPARATOR = " · "

function Lead({ label, text }: { label: string; text: string }) {
  return (
    <Text selectable className="text-sm text-foreground">
      <Text className="font-medium text-muted-foreground">{label}</Text> {text}
    </Text>
  )
}

function VerdictView({ verdict }: { verdict: Verdict }) {
  const { name, kind, instructions, options, winner, runnerUp, confidence } = verdict
  const scale = scaleOf(verdict)
  return (
    <View testID="decision-verdict" className="gap-1 rounded-md border border-border p-2">
      <View className="flex-row flex-wrap items-center gap-2">
        <Text className="text-sm font-semibold text-foreground">{name}</Text>
        <Text className="rounded bg-muted px-1 text-xs text-muted-foreground">{KIND_TAGS[kind]}</Text>
        {winner && <Text className="text-sm text-primary">{`${optionLabel(verdict, winner)} ${percent(winner.probability)}`}</Text>}
      </View>
      {instructions && <Text selectable className={MUTED}>{instructions}</Text>}
      {runnerUp && <Text className="text-xs text-amber-700 dark:text-amber-400">{runnerUpWords(verdict)}</Text>}
      {scale && (
        <View className="flex-row items-center gap-2">
          <Text className={MUTED}>{scale.words}</Text>
          <Meter value={scale.fill} bright />
        </View>
      )}
      {options.map((option, index) => (
        <View key={index} className="gap-0.5">
          <View className="flex-row items-center gap-2">
            <Text numberOfLines={1} className={`min-w-0 flex-1 text-xs ${option.won ? "font-medium text-foreground" : "text-muted-foreground"}`}>{optionLabel(verdict, option)}</Text>
            <Meter value={option.probability} bright={option.won} />
            <Text className="w-12 text-right text-xs text-muted-foreground">{percent(option.probability)}</Text>
          </View>
          {option.description && <Text className={MUTED}>{option.description}</Text>}
        </View>
      ))}
      {confidence !== null && <Text className={MUTED}>{confidenceWords(confidence)}</Text>}
    </View>
  )
}

/** A snippet's `decide()` or `rerank()` answer: each verdict with a bar per
 * option, or the candidates the rerank kept, best first. */
export function DecisionAnswerBody({ answer }: { answer: DecisionAnswer }) {
  if (answer.helper === "decide") {
    return (
      <View testID="decision-answer" className="gap-2">
        {answer.judged && <Lead label={ANSWER_LEADS.judged} text={answer.judged} />}
        {answer.verdicts.map((verdict, index) => <VerdictView key={index} verdict={verdict} />)}
        {answer.model && <Text className={MUTED}>{modelWords(answer.model)}</Text>}
      </View>
    )
  }
  const { query, total, kept, threshold, topK } = answer
  const dropped = total - kept.length
  const limits = [threshold !== null && thresholdWords(threshold), topK !== null && topWords(topK)].filter((words) => words !== false)
  return (
    <View testID="decision-answer" className="gap-2">
      {query && <Lead label={ANSWER_LEADS.query} text={query} />}
      <Text className="text-sm text-foreground">
        {keptWords(kept.length, total)}
        {limits.length > 0 && <Text className="text-muted-foreground">{`${WORD_SEPARATOR}${limits.join(WORD_SEPARATOR)}`}</Text>}
      </Text>
      {kept.map(({ label, detail, score }, index) => (
        <View key={index} className="flex-row items-center gap-2">
          <Text className="w-5 text-xs text-muted-foreground">{index + 1}</Text>
          <Meter value={score} bright={score >= RELEVANT_AT} />
          <Text className="w-12 text-right text-xs text-muted-foreground">{percent(score)}</Text>
          <Text numberOfLines={2} className="min-w-0 flex-1 text-xs text-foreground">
            <Text className="font-medium">{label}</Text>
            {detail && <Text className="text-muted-foreground">{` ${detail}`}</Text>}
          </Text>
        </View>
      ))}
      {dropped > 0 && <Text className={MUTED}>{notKeptWords(dropped)}</Text>}
    </View>
  )
}
