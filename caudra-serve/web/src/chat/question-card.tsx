import { useState, type FormEvent } from "react"

import type { AskAnswer } from "@/acp/connection"
import {
  QUESTION_ACCEPTED_REPLY,
  QUESTION_DECLINED_REPLY,
  questionReply,
  secretReply,
  type AskedQuestion,
} from "@/acp/controls"
import { brief } from "@/chat/budget"
import {
  initialDraft,
  isTyped,
  openableUrl,
  pick,
  questionAnswers,
  REQUIRED_TEXT,
  secretQuestion,
  type QuestionDraft,
} from "@/chat/question"
import { BoundedText } from "@/chat/tool-card"
import type { Ask, RequestId } from "@/chat/types"
import { Button } from "@/components/ui/button"
import { Card, CardContent, CardFooter, CardHeader, CardTitle } from "@/components/ui/card"
import { Input } from "@/components/ui/input"

type QuestionAsk = Extract<Ask, { kind: "question" }>
type Answer = (requestId: RequestId, answer: AskAnswer) => void

const SUBMIT = "Answer"
const DISMISS = "Dismiss"
const DECLINE = "Decline"
const SAVE = "Save"
const DONE = "Done"
const OPEN = "Open"
const OTHER = "Other"
const KEEP_EVERYWHERE = "Keep it for all sessions"
const AGENT_ASKS = "The agent asks"
const SUBAGENT_ASKS = "A subagent asks"

function title(ask: QuestionAsk): string {
  if (ask.source !== null) return ask.source.message
  return ask.subagentId === null ? AGENT_ASKS : SUBAGENT_ASKS
}

function QuestionField({
  question,
  draft,
  error,
  onChange,
}: {
  question: AskedQuestion
  draft: QuestionDraft
  error: boolean
  onChange: (draft: QuestionDraft) => void
}) {
  const typed = isTyped(question)
  const number = question.answer?.kind === "number"
  return (
    <fieldset className="flex flex-col gap-1 text-sm" data-question={question.header}>
      <legend className="mb-1 font-medium">{brief(question.header)}</legend>
      <BoundedText text={question.question} className="font-sans whitespace-pre-wrap" />
      {question.options.map((option) => (
        <label key={option.label} className="flex items-start gap-2">
          <input
            type={question.multiple ? "checkbox" : "radio"}
            name={question.header}
            checked={draft.picked.includes(option.label)}
            onChange={(event) => onChange(pick(question, draft, option.label, event.target.checked))}
            className="mt-1"
          />
          <span>
            {brief(option.label)}
            {option.description && <span className="block text-xs text-muted-foreground">{brief(option.description)}</span>}
          </span>
        </label>
      ))}
      {question.answer?.kind !== "boolean" && (
        <Input
          aria-label={typed ? question.header : OTHER}
          placeholder={typed ? undefined : OTHER}
          type={number ? "number" : "text"}
          inputMode={number ? "decimal" : undefined}
          value={draft.typed}
          onChange={(event) => onChange({ ...draft, typed: event.target.value })}
        />
      )}
      {error && (
        <span role="alert" className="text-xs text-destructive">
          {REQUIRED_TEXT}
        </span>
      )}
    </fieldset>
  )
}

function SecretCard({ ask, question, answer }: { ask: QuestionAsk; question: AskedQuestion; answer: Answer }) {
  const [value, setValue] = useState("")
  const [everywhere, setEverywhere] = useState(false)
  const save = (event: FormEvent) => {
    event.preventDefault()
    if (!ask.replaced && value !== "") answer(ask.requestId, secretReply(value, everywhere))
  }
  return (
    <Card size="sm" className="border-sky-500/50" data-testid="secret-card">
      <form onSubmit={save} className="contents">
        <CardHeader>
          <CardTitle>{brief(question.header)}</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-2 text-sm">
          <BoundedText text={question.question} className="font-sans whitespace-pre-wrap" />
          <Input type="password" autoComplete="off" aria-label={question.header} value={value} onChange={(event) => setValue(event.target.value)} />
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={everywhere} onChange={(event) => setEverywhere(event.target.checked)} />
            {KEEP_EVERYWHERE}
          </label>
        </CardContent>
        <CardFooter className="flex gap-2">
          {!ask.replaced && (
            <Button type="submit" size="sm" disabled={value === ""}>
              {SAVE}
            </Button>
          )}
          <Button type="button" size="sm" variant="outline" onClick={() => answer(ask.requestId, secretReply(null, false))}>
            {DECLINE}
          </Button>
        </CardFooter>
      </form>
    </Card>
  )
}

/** A page an MCP server asks the user to open, answered once they are done there. */
function LinkCard({ ask, url, answer }: { ask: QuestionAsk; url: string; answer: Answer }) {
  return (
    <Card size="sm" className="border-sky-500/50" data-testid="question-card">
      <CardHeader>
        <CardTitle>
          <BoundedText text={title(ask)} className="font-sans whitespace-pre-wrap" />
        </CardTitle>
      </CardHeader>
      <CardContent className="text-sm break-all">
        <a href={url} target="_blank" rel="noreferrer" className="underline">
          {OPEN} {brief(url)}
        </a>
      </CardContent>
      <CardFooter className="flex gap-2">
        {!ask.replaced && (
          <Button size="sm" onClick={() => answer(ask.requestId, { reply: QUESTION_ACCEPTED_REPLY })}>
            {DONE}
          </Button>
        )}
        <Button size="sm" variant="outline" onClick={() => answer(ask.requestId, { reply: QUESTION_DECLINED_REPLY })}>
          {DECLINE}
        </Button>
      </CardFooter>
    </Card>
  )
}

function FormCard({ ask, answer }: { ask: QuestionAsk; answer: Answer }) {
  const [drafts, setDrafts] = useState(() => ask.questions.map(initialDraft))
  const [missing, setMissing] = useState<number[]>([])
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (ask.replaced) return
    const checked = questionAnswers(ask.questions, drafts)
    if ("missing" in checked) setMissing(checked.missing)
    else answer(ask.requestId, questionReply(checked.answers))
  }
  return (
    <Card size="sm" className="border-sky-500/50" data-testid="question-card">
      <form onSubmit={submit} noValidate className="contents">
        <CardHeader>
          <CardTitle>
            <BoundedText text={title(ask)} className="font-sans whitespace-pre-wrap" />
          </CardTitle>
        </CardHeader>
        <CardContent className="flex max-h-[60vh] flex-col gap-3 overflow-auto">
          {ask.questions.map((question, index) => (
            <QuestionField
              key={index}
              question={question}
              draft={drafts[index]}
              error={missing.includes(index)}
              onChange={(draft) => setDrafts((current) => current.map((each, at) => (at === index ? draft : each)))}
            />
          ))}
        </CardContent>
        <CardFooter className="flex gap-2">
          {!ask.replaced && (
            <Button type="submit" size="sm">
              {SUBMIT}
            </Button>
          )}
          <Button type="button" size="sm" variant="outline" onClick={() => answer(ask.requestId, questionReply(null))}>
            {DISMISS}
          </Button>
        </CardFooter>
      </form>
    </Card>
  )
}

/** A shared native session's question: a form of label lists, the masked
 * field `request_secret` asks for, or a page to open. */
export function QuestionCard({ ask, answer }: { ask: QuestionAsk; answer: Answer }) {
  const secret = secretQuestion(ask.questions)
  if (secret !== null) return <SecretCard ask={ask} question={secret} answer={answer} />
  const url = openableUrl(ask.source?.url)
  if (url !== null && ask.questions.length === 0) return <LinkCard ask={ask} url={url} answer={answer} />
  return <FormCard ask={ask} answer={answer} />
}
