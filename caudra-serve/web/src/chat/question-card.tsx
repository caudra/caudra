import { CircleCheckIcon, CircleDashedIcon } from "lucide-react"
import { useId, useRef, useState, type FormEvent, type KeyboardEvent } from "react"

import {
  QUESTION_ACCEPTED_REPLY,
  QUESTION_DECLINED_REPLY,
  hubSecretReply,
  questionReply,
  secretReply,
  type AskedQuestion,
} from "@/acp/controls"
import { AskFooter, NoteBox, type FooterNote } from "#web/chat/ask-actions"
import {
  ANSWERED_MARK,
  answeredCountText,
  BACK,
  DECLINE,
  DONE,
  HUB_GONE,
  HUB_LABEL,
  KEEP_EVERYWHERE,
  keepInSpace,
  KEEP_ON_HUB,
  KEEP_ON_HUB_DETAIL,
  LABEL_SEPARATOR,
  NO_ANSWER,
  OPEN,
  OTHER,
  otherHolders,
  replaceOnHub,
  SAVE,
  SAVING,
  SUBMIT,
  switchesFrom,
  nextUnansweredText,
  REVIEW_LABEL,
  SEND,
  SEND_ANYWAY,
  TIP_NEXT_UNANSWERED,
  TIP_SEND_ANYWAY,
  UNANSWERED_MARK,
} from "@/chat/ask-words"
import {
  isTyped,
  nextUnanswered,
  openableUrl,
  pick,
  questionAnswers,
  questionTitle,
  REQUIRED_TEXT,
  secretQuestion,
  takesNote,
  type QuestionAsk,
  type QuestionDraft,
} from "@/chat/question"
import { BoundedText } from "#web/chat/show-more"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Card, CardAction, CardContent, CardHeader, CardTitle } from "#web/components/ui/card"
import { Input } from "#web/components/ui/input"
import { dismissAction, laterAction, type Answer, type AskSeat } from "@/headless/asks"
import { useHubKeep, type HubKeepChoice } from "@/headless/use-hub-keep"
import { useQuestionDraft } from "@/headless/question-form"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { cn } from "#web/lib/utils"
import { sharingSpace } from "@/spaces/place"
import { useApp } from "@/store"

export const QUESTION_HEADING = "-mx-(--card-spacing) px-(--card-spacing) [--sticky-surface:color-mix(in_oklab,var(--tool-attention)_4%,var(--card))]"
// Longer titles need to scroll with the answers in the short attention card.
export const MAX_STICKY_TITLE = 32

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
  const title = <>{answered !== null && <AnsweredMark answered={answered} />}{question.header}</>
  const stick = question.options.length > 1 && question.header.length <= MAX_STICKY_TITLE
  return (
    <fieldset className={cn("relative flex flex-col gap-1 text-sm", stick && "-scroll-mt-5.25")} data-question={question.header} data-answered={answered ?? undefined}>
      <legend className={stick ? "sr-only" : "mb-1 flex items-center gap-1.5 font-medium"}>{title}</legend>
      {stick && <Sticky aria-hidden className={`${QUESTION_HEADING} flex items-center gap-1.5 font-medium`}>{title}</Sticky>}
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
            {option.label}
            {option.description && <span className="block text-xs text-muted-foreground">{option.description}</span>}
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

/** The card's third choice: the hub keeps the value and lends it to the session's node. */
function HubKeepFields({ hub, label, onLabel }: { hub: HubKeepChoice; label: string; onLabel: (label: string) => void }) {
  if (hub.keep.kind === "replace") {
    return hub.keep.others > 0 ? (
      <p className="text-xs text-muted-foreground" data-testid="secret-hub-others">
        {otherHolders(hub.keep.others)}
      </p>
    ) : null
  }
  return (
    <>
      {hub.keep.kind === "switch" && (
        <p className="text-xs text-muted-foreground" data-testid="secret-hub-switch">
          {switchesFrom(hub.keep.entry.label)}
        </p>
      )}
      <label className="flex flex-col gap-1">
        {HUB_LABEL}
        <Input value={label} onChange={(event) => onLabel(event.target.value)} data-testid="secret-hub-label" />
      </label>
    </>
  )
}

function SecretCard({ ask, question, answer, seat }: { ask: QuestionAsk; question: AskedQuestion; answer: Answer; seat: AskSeat }) {
  const hub = useHubKeep(seat.sessionId, question.answer?.kind === "secret" ? question.answer.name : question.header)
  const space = useApp((state) => sharingSpace(state, seat.sessionId))
  const [value, setValue] = useState("")
  const [everywhere, setEverywhere] = useState(false)
  const [wantsHub, setWantsHub] = useState(false)
  const [typedLabel, setTypedLabel] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  const onHub = wantsHub ? hub : null
  const hubGone = wantsHub && hub === null
  const label = typedLabel ?? hub?.node.label ?? ""
  const ready = value !== "" && !saving && !hubGone && (onHub === null || onHub.keep.kind === "replace" || label.trim() !== "")
  const save = async (event: FormEvent) => {
    event.preventDefault()
    if (ask.replaced || !ready) return
    if (onHub === null) return answer(ask.requestId, secretReply(value, everywhere))
    setSaving(true)
    setProblem(null)
    const kept = await onHub.save(value, label.trim())
    setSaving(false)
    if ("problem" in kept) return setProblem(kept.problem)
    setValue("")
    answer(ask.requestId, hubSecretReply(kept.entry, kept.digest))
  }
  return (
    <Card size="sm" className="attention-card" data-testid="secret-card">
      <form onSubmit={save} className="contents">
        <CardHeader>
          <CardTitle>{question.header}</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-2 text-sm">
          <BoundedText text={question.question} className="font-sans whitespace-pre-wrap" />
          <Input type="password" autoComplete="off" aria-label={question.header} value={value} onChange={(event) => setValue(event.target.value)} />
          {!wantsHub && (
            <label className="flex items-center gap-2">
              <input type="checkbox" checked={everywhere} onChange={(event) => setEverywhere(event.target.checked)} />
              {space === null ? KEEP_EVERYWHERE : keepInSpace(space)}
            </label>
          )}
          {(hub !== null || wantsHub) && (
            <label className="flex items-start gap-2">
              <input type="checkbox" className="mt-1" checked={wantsHub} onChange={(event) => setWantsHub(event.target.checked)} data-testid="secret-hub" />
              <span>
                {hub?.keep.kind === "replace" ? replaceOnHub(hub.keep.entry.label) : KEEP_ON_HUB}
                <span className="block text-xs text-muted-foreground">{KEEP_ON_HUB_DETAIL}</span>
              </span>
            </label>
          )}
          {onHub !== null && <HubKeepFields hub={onHub} label={label} onLabel={setTypedLabel} />}
          {hubGone && (
            <span role="alert" className="text-xs text-destructive" data-testid="secret-hub-gone">
              {HUB_GONE}
            </span>
          )}
          {problem !== null && (
            <span role="alert" className="text-xs text-destructive" data-testid="secret-hub-problem">
              {problem}
            </span>
          )}
        </CardContent>
        <AskFooter ask={ask} seat={seat} later={null} dismiss={null} note={null}>
          {!ask.replaced && (
            <Button type="submit" size="sm" disabled={!ready}>
              {saving ? SAVING : SAVE}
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
          <BoundedText text={questionTitle(ask)} className="font-sans whitespace-pre-wrap" />
        </CardTitle>
      </CardHeader>
      <CardContent className="text-sm break-all">
        <a href={url} target="_blank" rel="noreferrer" className="underline">
          {OPEN} {url}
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

/** What the form would send, question by question, before it goes with some unanswered. */
function Review({ questions, labels }: { questions: AskedQuestion[]; labels: string[][] }) {
  return (
    <dl className="flex max-h-32 flex-col gap-0.5 overflow-auto text-xs" aria-label={REVIEW_LABEL} data-testid="ask-review">
      {questions.map((question, index) => (
        <div key={index} className="flex min-w-0 gap-2">
          <dt className="shrink-0 font-medium">{question.header}</dt>
          {labels[index].length === 0 ? (
            <dd className="text-(--tool-warning)">{NO_ANSWER}</dd>
          ) : (
            <dd className="min-w-0 break-words">{labels[index].join(LABEL_SEPARATOR)}</dd>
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
  const { draft, edit, several, labels, answered, left, reviewing } = useQuestionDraft(seat.sessionId, ask)
  const [missing, setMissing] = useState<number[]>([])
  const noteId = useId()
  const note: FooterNote | null = takesNote(ask) ? { id: noteId, draft, edit } : null
  const noteText = note === null ? "" : draft.note
  const form = useRef<HTMLFormElement>(null)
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
            <BoundedText text={questionTitle(ask)} className="font-sans whitespace-pre-wrap" />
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
