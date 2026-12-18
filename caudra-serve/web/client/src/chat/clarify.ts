import type { SuggestQuestion } from "@/acp/btw"
import type { AskedQuestion } from "@/acp/controls"
import { fieldsOf, type Field } from "@/chat/form"
import { isTyped, secretQuestion } from "@/chat/question"
import type { Ask } from "@/chat/types"

const SINGLE_ANSWER = "single answer"
const MULTIPLE_ANSWERS = "multiple answers"
const TEXT_NOUN = "text"
const NUMBER_NOUN = "a number"
const WHOLE_NUMBER_NOUN = "a whole number"
const BOOLEAN_NOUN = "yes or no"
const YES_LABEL = "Yes"
const NO_LABEL = "No"
const FORMAT_NOUNS: Record<string, string> = {
  email: "an email address",
  uri: "a full address (URI)",
  date: "a date (YYYY-MM-DD)",
  "date-time": "a date and time (RFC 3339)",
}
const OPTIONAL_NOTE = ", optional"
const QUESTION_BREAK = "\n\n"

/** One question as a side question reads it. */
interface Asked {
  header: string
  question: string
  kind: string
  optional: boolean
  options: { label: string; description: string }[]
}

type Limit = number | null | undefined

const characters = (count: number) => `${count} ${count === 1 ? "character" : "characters"}`

function lengthLimit(min: Limit, max: Limit): string | null {
  if (min != null && max != null) return min === max ? characters(min) : `${min} to ${characters(max)}`
  if (min != null) return `at least ${characters(min)}`
  if (max != null) return `at most ${characters(max)}`
  return null
}

/** What a typed answer takes, with its limits, worded as the terminal words it. */
function textKind(format: unknown, min: Limit, max: Limit): string {
  const noun = (typeof format === "string" && FORMAT_NOUNS[format]) || TEXT_NOUN
  const length = lengthLimit(min, max)
  return length === null ? noun : `${noun}, ${length}`
}

function numberKind(integer: boolean, min: Limit, max: Limit): string {
  const noun = integer ? WHOLE_NUMBER_NOUN : NUMBER_NOUN
  if (min != null && max != null) return `${noun} from ${min} to ${max}`
  if (min != null) return `${noun} of at least ${min}`
  if (max != null) return `${noun} of at most ${max}`
  return noun
}

/** How many choices a pick takes, after the question, as the server's form words it. */
function pickLimits(min: Limit, max: Limit): string | null {
  const floor = min != null && min > 0 ? min : null
  if (floor !== null && max != null) return floor === max ? `Pick ${floor}.` : `Pick ${floor} to ${max}.`
  if (floor !== null) return `Pick at least ${floor}.`
  if (max != null) return `Pick at most ${max}.`
  return null
}

function nativeKind(question: AskedQuestion): string {
  const answer = question.answer
  switch (answer?.kind) {
    case "text":
      return textKind(answer.format, answer.min_length, answer.max_length)
    case "number":
      return numberKind(answer.integer, answer.minimum, answer.maximum)
    case "boolean":
      return BOOLEAN_NOUN
    default:
      return question.multiple ? MULTIPLE_ANSWERS : SINGLE_ANSWER
  }
}

function fromNative(question: AskedQuestion, index: number): Asked {
  return {
    header: question.header === "" ? `Q${index + 1}` : question.header,
    question: question.question,
    kind: nativeKind(question),
    optional: question.optional,
    options: question.options.map(({ label, description }) => ({ label, description })),
  }
}

const labelled = (label: string) => ({ label, description: "" })

function fromField(field: Field): Asked {
  const { control } = field
  const asked = { header: field.title, question: field.description ?? field.title, optional: !field.required, options: [] }
  switch (control.kind) {
    case "text":
      return { ...asked, kind: textKind(control.format, control.minLength, control.maxLength) }
    case "number":
      return { ...asked, kind: numberKind(control.integer, control.minimum, control.maximum) }
    case "boolean":
      return { ...asked, kind: BOOLEAN_NOUN, options: [YES_LABEL, NO_LABEL].map(labelled) }
    case "choice":
      return { ...asked, kind: SINGLE_ANSWER, options: control.options.map((option) => labelled(option.title)) }
    case "choices": {
      const limits = pickLimits(control.minItems, control.maxItems)
      return {
        ...asked,
        question: limits === null ? asked.question : `${asked.question}\n${limits}`,
        kind: MULTIPLE_ANSWERS,
        options: control.options.map((option) => labelled(option.title)),
      }
    }
  }
}

function asked(ask: Ask): Asked[] {
  if (ask.replaced) return []
  switch (ask.kind) {
    case "permission":
      return []
    case "form":
      return fieldsOf(ask.schema).map(fromField)
    case "question":
      return secretQuestion(ask.questions) === null ? ask.questions.map(fromNative) : []
  }
}

/** The form `ask` puts, as a side question about it reads it, the way the
 * terminal words it; null where it has nothing to ask about, or is a secret. */
export function clarification(ask: Ask): string | null {
  const questions = asked(ask)
  if (questions.length === 0) return null
  return questions
    .map(({ header, question, kind, optional, options }, index) =>
      [
        `About: ${index + 1}/${questions.length} · ${header}`,
        question,
        `(${kind}${optional ? OPTIONAL_NOTE : ""})`,
        ...options.map(({ label, description }) => (description === "" ? `- ${label}` : `- ${label}\n  ${description}`)),
      ].join("\n"),
    )
    .join(QUESTION_BREAK)
}

/** What a suggested answer to `ask` may fill, question by question, numbered as
 * `clarification` numbers them; null for a form it cannot fill: an MCP server's
 * form, or a secret. */
export function suggestable(ask: Ask): SuggestQuestion[] | null {
  if (ask.kind !== "question" || ask.replaced || ask.source !== null || ask.questions.length === 0 || secretQuestion(ask.questions) !== null) return null
  return ask.questions.map((question) => ({
    labels: question.options.map((option) => option.label),
    multiple: question.multiple,
    typed: isTyped(question),
  }))
}

/** The task whose conversation a side question about `ask` reads, as the
 * terminal picks it: the subagent that asked, unless the question was put
 * off, which leaves it to the main conversation. */
export function clarifiedTask(ask: Ask): string | undefined {
  if (ask.kind !== "question" || ask.delivery?.kind === "deferred") return undefined
  return ask.subagentId ?? undefined
}
