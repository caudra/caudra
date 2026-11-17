import { CircleCheckIcon, CircleDashedIcon } from "lucide-react"
import { useId, useRef, useState, type FormEvent, type KeyboardEvent } from "react"

import type { AskAnswer } from "@/acp/connection"
import {
  DEFERRED_ANSWER,
  QUESTION_ACCEPTED_REPLY,
  QUESTION_DECLINED_REPLY,
  questionReply,
  secretReply,
  type AskedQuestion,
} from "@/acp/controls"
import { AskFooter, NoteBox, type AskSeat, type FooterAction, type FooterNote } from "@/chat/ask-actions"
import {
  ANSWERED_MARK,
  answeredCountText,
  BACK,
  DISMISS,
  DISMISS_HINT,
  LATER,
  LATER_HINT,
  NEXT,
  NEXT_HINT,
  NO_ANSWER,
  nextUnansweredText,
  PUT_ASIDE,
  PUT_ASIDE_HINT,
  REVIEW_LABEL,
  SEND,
  SEND_ANYWAY,
  TIP_DISMISS,
  TIP_LATER,
  TIP_NEXT,
  TIP_NEXT_UNANSWERED,
  TIP_PUT_ASIDE,
  TIP_SEND_ANYWAY,
  UNANSWERED_MARK,
} from "@/chat/ask-words"
import { brief } from "@/chat/budget"
import {
  askDraftKey,
  draftLabels,
  freshAskDraft,
  isDeferred,
  isTyped,
  nextUnanswered,
  openableUrl,
  pick,
  questionAnswers,
  REQUIRED_TEXT,
  secretQuestion,
  takesNote,
  type AskDraft,
  type QuestionAsk,
  type QuestionDraft,
} from "@/chat/question"
import { BoundedText } from "@/chat/show-more"
import type { RequestId } from "@/chat/types"
import { Button } from "@/components/ui/button"
import { Card, CardAction, CardContent, CardHeader, CardTitle } from "@/components/ui/card"
import { Input } from "@/components/ui/input"
import { moveKeyboardTo } from "@/lib/soft-keyboard"
import { cn } from "@/lib/utils"
import { useApp } from "@/store"

type Answer = (requestId: RequestId, answer: AskAnswer) => void

export const SUBMIT = "Answer"
const DECLINE = "Decline"
const SAVE = "Save"
const DONE = "Done"
const OPEN = "Open"
const OTHER = "Other"
const KEEP_EVERYWHERE = "Keep it for all sessions"
const AGENT_ASKS = "The agent asks"
const SUBAGENT_ASKS = "A subagent asks"
const LABEL_SEPARATOR = ", "

function title(ask: QuestionAsk): string {
  if (ask.source !== null) return ask.source.message
  return ask.subagentId === null ? AGENT_ASKS : SUBAGENT_ASKS
}

function AnsweredMark({ answered }: { answered: boolean }) {
  const Icon = answered ? CircleCheckIcon : CircleDashedIcon
  return (
    <Icon
      role="img"
      aria-label={answered ? ANSWERED_MARK : UNANSWERED_MARK}
      className={cn("size-3.5 shrink-0", answered ? "text-(--git-added)" : "text-muted-foreground")}
    />
  )
}

/** One question of the form; `answered` marks it where the form asks several. */
function QuestionField({
  question,
  draft,
  answered,
  error,
  onChange,
}: {
  question: AskedQuestion
  draft: QuestionDraft
  answered: boolean | null
  error: boolean
  onChange: (draft: QuestionDraft) => void
}) {
  const typed = isTyped(question)
  const number = question.answer?.kind === "number"
  return (
    <fieldset className="flex flex-col gap-1 text-sm" data-question={question.header} data-answered={answered ?? undefined}>
      <legend className="mb-1 flex items-center gap-1.5 font-medium">
        {answered !== null && <AnsweredMark answered={answered} />}
        {brief(question.header)}
      </legend>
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

function SecretCard({ ask, question, answer, seat }: { ask: QuestionAsk; question: AskedQuestion; answer: Answer; seat: AskSeat }) {
  const [value, setValue] = useState("")
  const [everywhere, setEverywhere] = useState(false)
  const save = (event: FormEvent) => {
    event.preventDefault()
    if (!ask.replaced && value !== "") answer(ask.requestId, secretReply(value, everywhere))
  }
  return (
    <Card size="sm" className="attention-card" data-testid="secret-card">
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
        <AskFooter ask={ask} seat={seat} later={null} dismiss={null} note={null}>
          {!ask.replaced && (
            <Button type="submit" size="sm" disabled={value === ""}>
              {SAVE}
            </Button>
          )}
          <Button type="button" size="sm" variant="outline" onClick={() => answer(ask.requestId, secretReply(null, false))}>
            {DECLINE}
          </Button>
        </AskFooter>
      </form>
    </Card>
  )
}

/** A page an MCP server asks the user to open, answered once they are done there. */
function LinkCard({ ask, url, answer, seat }: { ask: QuestionAsk; url: string; answer: Answer; seat: AskSeat }) {
  return (
    <Card size="sm" className="attention-card" data-testid="question-card">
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
      <AskFooter ask={ask} seat={seat} later={null} dismiss={null} note={null}>
        {!ask.replaced && (
          <Button size="sm" onClick={() => answer(ask.requestId, { reply: QUESTION_ACCEPTED_REPLY })}>
            {DONE}
          </Button>
        )}
        <Button size="sm" variant="outline" onClick={() => answer(ask.requestId, { reply: QUESTION_DECLINED_REPLY })}>
          {DECLINE}
        </Button>
      </AskFooter>
    </Card>
  )
}

/** Later on the agent's own question it waits on; Next on one put off, where another waits. */
function laterAction(ask: QuestionAsk, answer: Answer, seat: AskSeat): FooterAction | null {
  if (ask.replaced || ask.source !== null) return null
  if (isDeferred(ask)) return seat.next && { label: NEXT, tip: TIP_NEXT, hint: NEXT_HINT, run: seat.next }
  if (ask.delivery?.kind !== "deferrable") return null
  return { label: LATER, tip: TIP_LATER, hint: LATER_HINT, run: () => answer(ask.requestId, DEFERRED_ANSWER) }
}

/** Dismiss sends the note along; a question put off is put aside instead, as nothing waits on it. */
function dismissAction(ask: QuestionAsk, answer: Answer, seat: AskSeat, note: string): FooterAction {
  if (isDeferred(ask)) return { label: PUT_ASIDE, tip: TIP_PUT_ASIDE, hint: PUT_ASIDE_HINT, run: seat.putAside }
  return { label: DISMISS, tip: TIP_DISMISS, hint: DISMISS_HINT, run: () => answer(ask.requestId, questionReply(null, note)) }
}

/** What the form would send, question by question, before it goes with some unanswered. */
function Review({ questions, labels }: { questions: AskedQuestion[]; labels: string[][] }) {
  return (
    <dl className="flex max-h-32 flex-col gap-0.5 overflow-auto text-xs" aria-label={REVIEW_LABEL} data-testid="ask-review">
      {questions.map((question, index) => (
        <div key={index} className="flex min-w-0 gap-2">
          <dt className="shrink-0 font-medium">{brief(question.header)}</dt>
          {labels[index].length === 0 ? (
            <dd className="text-(--tool-warning)">{NO_ANSWER}</dd>
          ) : (
            <dd className="min-w-0 truncate">{brief(labels[index].join(LABEL_SEPARATOR))}</dd>
          )}
        </div>
      ))}
    </dl>
  )
}

/** The agent's questions, or a server's, as one form. Where it asks several,
 * it counts the answered ones, and its main button goes to the next
 * unanswered one until none is left; Enter in a field does the same. Send
 * anyway shows what would go before it sends. */
function FormCard({ ask, answer, seat }: { ask: QuestionAsk; answer: Answer; seat: AskSeat }) {
  const key = askDraftKey(ask)
  const editAsk = useApp((state) => state.editAsk)
  const draft = useApp((state) => state.askDrafts[seat.sessionId]?.[key]) ?? freshAskDraft(ask)
  const edit = (change: Partial<AskDraft>) => editAsk(seat.sessionId, key, change)
  const [missing, setMissing] = useState<number[]>([])
  const noteId = useId()
  const note: FooterNote | null = takesNote(ask) ? { id: noteId, draft, edit } : null
  const noteText = note === null ? "" : draft.note
  const form = useRef<HTMLFormElement>(null)
  const several = ask.questions.length > 1
  const labels = draftLabels(ask.questions, draft.answers)
  const answered = labels.map((picked) => picked.length > 0)
  const left = several ? answered.filter((each) => !each).length : 0
  const reviewing = draft.reviewing && left > 0
  const fields = () => [...(form.current?.querySelectorAll<HTMLElement>("fieldset") ?? [])]
  const reveal = (index: number) => {
    const field = fields()[index]
    if (field === undefined) return
    field.scrollIntoView({ block: "nearest" })
    moveKeyboardTo(field.querySelector<HTMLElement>("input"))
  }
  const leaveReview = (index: number) => {
    edit({ reviewing: false })
    reveal(index)
  }
  const back = () => leaveReview(nextUnanswered(answered))
  const send = () => {
    if (ask.replaced) return
    const checked = questionAnswers(ask.questions, draft.answers)
    if (!("missing" in checked)) {
      answer(ask.requestId, questionReply(checked.answers, noteText))
      return
    }
    setMissing(checked.missing)
    if (several) leaveReview(checked.missing[0])
  }
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (left > 0 && !reviewing) reveal(nextUnanswered(answered))
    else send()
  }
  const keyDown = (event: KeyboardEvent<HTMLFormElement>) => {
    const target = event.target
    if (reviewing && event.key === "Escape" && !(target instanceof HTMLTextAreaElement)) {
      event.preventDefault()
      event.stopPropagation()
      back()
      return
    }
    if (!several || event.key !== "Enter" || event.nativeEvent.isComposing || !(target instanceof HTMLInputElement)) return
    event.preventDefault()
    if (left === 0) send()
    else reveal(nextUnanswered(answered, fields().findIndex((field) => field.contains(target))))
  }
  return (
    <Card size="sm" className="attention-card" data-testid="question-card">
      <form ref={form} onSubmit={submit} onKeyDown={keyDown} noValidate className="contents">
        <CardHeader>
          <CardTitle>
            <BoundedText text={title(ask)} className="font-sans whitespace-pre-wrap" />
          </CardTitle>
          {several && (
            <CardAction className="text-xs whitespace-nowrap text-muted-foreground tabular-nums" data-testid="ask-progress">
              {answeredCountText(answered.length - left, answered.length)}
            </CardAction>
          )}
        </CardHeader>
        <CardContent className="flex flex-col gap-3">
          {ask.questions.map((question, index) => (
            <QuestionField
              key={index}
              question={question}
              draft={draft.answers[index]}
              answered={several ? answered[index] : null}
              error={missing.includes(index)}
              onChange={(changed) => edit({ answers: draft.answers.map((each, at) => (at === index ? changed : each)), reviewing: false })}
            />
          ))}
          <NoteBox note={note} />
        </CardContent>
        <AskFooter
          ask={ask}
          seat={seat}
          later={laterAction(ask, answer, seat)}
          dismiss={dismissAction(ask, answer, seat, noteText)}
          note={note}
          above={reviewing && <Review questions={ask.questions} labels={labels} />}
        >
          {!ask.replaced &&
            (reviewing ? (
              <>
                <Button type="submit" size="sm" autoFocus data-testid="ask-send">
                  {SEND}
                </Button>
                <Button type="button" size="sm" variant="outline" onClick={back}>
                  {BACK}
                </Button>
              </>
            ) : left > 0 ? (
              <>
                <Button type="submit" size="sm" title={TIP_NEXT_UNANSWERED} data-testid="ask-next-unanswered">
                  {nextUnansweredText(left)}
                </Button>
                <Button type="button" size="sm" variant="ghost" title={TIP_SEND_ANYWAY} onClick={() => edit({ reviewing: true })} data-testid="ask-send-anyway">
                  {SEND_ANYWAY}
                </Button>
              </>
            ) : (
              <Button type="submit" size="sm">
                {SUBMIT}
              </Button>
            ))}
          {ask.source !== null && (
            <Button type="button" size="sm" variant="outline" onClick={() => answer(ask.requestId, { reply: QUESTION_DECLINED_REPLY })}>
              {DECLINE}
            </Button>
          )}
        </AskFooter>
      </form>
    </Card>
  )
}

/** A shared native session's question: a form of label lists, the masked
 * field `request_secret` asks for, or a page to open. */
export function QuestionCard({ ask, answer, seat }: { ask: QuestionAsk; answer: Answer; seat: AskSeat }) {
  const secret = secretQuestion(ask.questions)
  if (secret !== null) return <SecretCard ask={ask} question={secret} answer={answer} seat={seat} />
  const url = openableUrl(ask.source?.url)
  if (url !== null && ask.questions.length === 0) return <LinkCard ask={ask} url={url} answer={answer} seat={seat} />
  return <FormCard ask={ask} answer={answer} seat={seat} />
}
