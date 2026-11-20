import type { CodeCall } from "@/acp/structured"

/** A winner less likely than this reads as uncertain. */
const UNSURE = 0.6
/** A kept candidate this likely to be relevant has its bar drawn bright. */
export const RELEVANT_AT = 0.5
const LOW_CLAMP = 0.001
const HIGH_CLAMP = 0.999
const SEPARATOR = " · "
const PREDICATE_OPTIONS = ["no", "yes"] as const
/** The fields a candidate object is named by, in the order they are looked for. */
const LABEL_FIELDS = ["name", "title", "label", "id", "path", "uri"]
/** The fields that say more about a candidate, beside its label. */
const DETAIL_FIELDS = ["description", "summary", "text"]

export type VerdictKind = "predicate" | "choice" | "score"

export interface VerdictOption {
  label: string
  description: string | null
  probability: number
  won: boolean
}

/** One answered question of a snippet's `decide()`. */
export interface Verdict {
  name: string
  kind: VerdictKind
  instructions: string | null
  options: VerdictOption[]
  winner: VerdictOption | null
  /** The runner-up, set only when the winner falls short of sure. */
  runnerUp: VerdictOption | null
  /** The expected level of a score question, on 0 to `options.length - 1`. */
  score: number | null
  confidence: number | null
}

export interface Ranked {
  label: string
  detail: string | null
  score: number
}

/** What a snippet's `decide()` or `rerank()` call was answered, read from its input and output. */
export type DecisionAnswer =
  | { helper: "decide"; judged: string | null; verdicts: Verdict[]; model: string | null }
  | { helper: "rerank"; query: string | null; total: number; kept: Ranked[]; threshold: number | null; topK: number | null }

type Fields = Record<string, unknown>

function fieldsOf(value: unknown): Fields | null {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Fields) : null
}

function probabilityOf(value: unknown): number | null {
  return typeof value === "number" && value >= 0 && value <= 1 ? value : null
}

/** A string as written, other content as compact JSON, and nothing for `null`. */
function textOf(value: unknown): string | null {
  if (value === null || value === undefined) return null
  return typeof value === "string" ? value : JSON.stringify(value)
}

/** Instructions as their question where they come as `{ question, focus }`. */
function instructionsOf(value: unknown): string | null {
  const question = fieldsOf(value)?.question
  return typeof question === "string" ? question : textOf(value)
}

/** A probability one decimal wide, never a rounded 0 or 100 for what is only nearly so. */
export function percent(probability: number): string {
  if (probability > 0 && probability < LOW_CLAMP) return "<0.1%"
  if (probability > HIGH_CLAMP && probability < 1) return ">99.9%"
  return `${(probability * 100).toFixed(1)}%`
}

function answerOf(output: CodeCall["output"]): unknown {
  const [block, ...rest] = output?.blocks ?? []
  if (block?.kind !== "text" || rest.length > 0) return undefined
  try {
    return JSON.parse(block.text) as unknown
  } catch {
    return undefined
  }
}

function settle(name: string, kind: VerdictKind, instructions: string | null, options: Omit<VerdictOption, "won">[], score: number | null, confidence: number | null): Verdict {
  const order = options.map((_, index) => index).sort((a, b) => options[b].probability - options[a].probability || a - b)
  const drawn = options.map((option, index) => ({ ...option, won: index === order[0] }))
  const winner = order.length > 0 ? drawn[order[0]] : null
  const runnerUp = winner && winner.probability < UNSURE && order.length > 1 ? drawn[order[1]] : null
  return { name, kind, instructions, options: drawn, winner, runnerUp, score, confidence }
}

function verdictOf(answer: unknown, questions: readonly unknown[]): Verdict | null {
  const fields = fieldsOf(answer)
  const name = fields?.name
  if (!fields || typeof name !== "string") return null
  const question = fieldsOf(questions.find((entry) => fieldsOf(entry)?.name === name))
  const instructions = instructionsOf(question?.instructions)
  const confidence = typeof fields.confidence === "number" ? fields.confidence : null
  const described = (field: string, index: number) => {
    const declared = question?.[field]
    return Array.isArray(declared) ? textOf(fieldsOf(declared[index])?.description) : null
  }
  const options = (field: string) => {
    if (!Array.isArray(fields.probabilities)) return null
    const read = fields.probabilities.map((entry, index) => {
      const option = fieldsOf(entry)
      const label = textOf(option?.label ?? option?.value)
      const probability = probabilityOf(option?.probability)
      return label === null || probability === null ? null : { label, description: described(field, index), probability }
    })
    return read.every((option) => option !== null) ? read : null
  }
  switch (fields.type) {
    case "predicate": {
      const probability = probabilityOf(fields.probability)
      if (probability === null) return null
      const [no, yes] = PREDICATE_OPTIONS
      return settle(name, "predicate", instructions, [{ label: no, description: null, probability: 1 - probability }, { label: yes, description: null, probability }], null, null)
    }
    case "choice": {
      const choices = options("choices")
      return choices && settle(name, "choice", instructions, choices, null, confidence)
    }
    case "score": {
      const levels = options("levels")
      return levels && typeof fields.score === "number" ? settle(name, "score", instructions, levels, fields.score, confidence) : null
    }
    default:
      return null
  }
}

/** A candidate's label and what else it says: a string as written, an object by
 * its naming field and its describing one, anything else as compact JSON. */
function candidateText(candidate: unknown): { label: string; detail: string | null } {
  const fields = fieldsOf(candidate)
  if (!fields) return { label: textOf(candidate) ?? "", detail: null }
  const first = (names: readonly string[]) => textOf(names.map((name) => fields[name]).find((value) => value !== null && value !== undefined))
  const label = first(LABEL_FIELDS)
  return label === null ? { label: JSON.stringify(candidate), detail: null } : { label, detail: first(DETAIL_FIELDS) }
}

function decideAnswer(input: Fields | null, answer: unknown): DecisionAnswer | null {
  const fields = fieldsOf(answer)
  if (!fields || !Array.isArray(fields.answers)) return null
  const questions = Array.isArray(input?.questions) ? input.questions : []
  const verdicts = fields.answers.map((entry) => verdictOf(entry, questions))
  if (verdicts.length === 0 || verdicts.some((verdict) => verdict === null)) return null
  return { helper: "decide", judged: textOf(input?.input), verdicts: verdicts as Verdict[], model: typeof fields.model === "string" ? fields.model : null }
}

function rerankAnswer(input: Fields | null, answer: unknown): DecisionAnswer | null {
  const candidates = input?.candidates
  if (!input || !Array.isArray(answer) || !Array.isArray(candidates)) return null
  const kept: Ranked[] = []
  for (const entry of answer) {
    const fields = fieldsOf(entry)
    const index = fields?.index
    const score = probabilityOf(fields?.score)
    if (typeof index !== "number" || !Number.isInteger(index) || index < 0 || index >= candidates.length || score === null) return null
    kept.push({ ...candidateText(candidates[index]), score })
  }
  const number = (value: unknown) => (typeof value === "number" ? value : null)
  return { helper: "rerank", query: textOf(input.query), total: candidates.length, kept, threshold: number(input.threshold), topK: number(input.top_k) }
}

export const KIND_TAGS: Record<VerdictKind, string> = { predicate: "Predicate", choice: "Choice", score: "Score" }
export const ANSWER_LEADS = { judged: "Judged", query: "Query" } as const

/** An option as its verdict names it: a score level with its number in front. */
export function optionLabel(verdict: Pick<Verdict, "kind" | "options">, option: VerdictOption): string {
  return verdict.kind === "score" ? `${verdict.options.indexOf(option)} ${option.label}` : option.label
}

export function runnerUpWords(verdict: Verdict): string | null {
  const { runnerUp } = verdict
  return runnerUp && `uncertain, runner-up ${optionLabel(verdict, runnerUp)} ${percent(runnerUp.probability)}`
}

/** Where a score question's expected level falls on its scale, in words and as a fill from 0 to 1. */
export function scaleOf(verdict: Verdict): { words: string; fill: number } | null {
  if (verdict.score === null) return null
  const last = Math.max(1, verdict.options.length - 1)
  return { words: `score ${verdict.score.toFixed(2)} on 0–${last}`, fill: Math.min(1, Math.max(0, verdict.score / last)) }
}

export const confidenceWords = (confidence: number) => `confidence ${confidence.toFixed(4)}`
export const modelWords = (model: string) => `model ${model}`
export const keptWords = (kept: number, total: number) => `Kept ${kept} of ${total}`
export const thresholdWords = (threshold: number) => `threshold ${threshold.toFixed(2)}`
export const topWords = (topK: number) => `top ${topK}`
export const notKeptWords = (dropped: number) => `${dropped} not kept`

/** The answer a snippet's `decide()` or `rerank()` received, or null for any other
 * call or any answer whose shape this does not know, which the generic body draws. */
export function decisionAnswer(call: Pick<CodeCall, "helper" | "input" | "output">): DecisionAnswer | null {
  if (call.helper !== "decide" && call.helper !== "rerank") return null
  const answer = answerOf(call.output)
  if (answer === undefined) return null
  const input = fieldsOf(call.input)
  return call.helper === "decide" ? decideAnswer(input, answer) : rerankAnswer(input, answer)
}

/** What a settled call's row says in place of its arguments: each verdict, or
 * how many the rerank kept and the best of them. */
export function answerSummary(answer: DecisionAnswer): string {
  if (answer.helper === "decide") {
    return answer.verdicts.map(({ name, winner }) => (winner ? `${name} ${winner.label} ${percent(winner.probability)}` : name)).join(SEPARATOR)
  }
  const kept = keptWords(answer.kept.length, answer.total)
  const [best] = answer.kept
  return best ? `${kept}${SEPARATOR}${best.label} ${percent(best.score)}` : kept
}

/** A decision note's detail line read as `score  label  verdict`, the shape its
 * producers write scored candidates in, or null for any other line. */
export interface ScoreLine {
  score: number
  label: string
  verdict: string | null
  /** The candidate fell short: under the threshold, past the limit, or left out. */
  missed: boolean
}

const COLUMNS = "  "
const SCORE = /^\d(?:\.\d+)?$/
const MISSED_VERDICTS = ["below", "past the limit", "left out"]

export function scoreLine(text: string): ScoreLine | null {
  const [score, label, verdict = null, ...rest] = text.split(COLUMNS)
  if (label === undefined || rest.length > 0 || !SCORE.test(score)) return null
  const probability = probabilityOf(Number(score))
  if (probability === null) return null
  return { score: probability, label, verdict, missed: verdict !== null && MISSED_VERDICTS.some((missed) => verdict.startsWith(missed)) }
}
