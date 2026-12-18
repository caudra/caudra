import { useRef, useState } from "react"
import { Linking, Pressable, ScrollView, Text, TextInput, View } from "react-native"

import { QUESTION_ACCEPTED_REPLY, QUESTION_DECLINED_REPLY, questionReply, secretReply, type AskedQuestion } from "@/acp/controls"
import {
  ADD_NOTE,
  answeredCountText,
  ASK_ABOUT,
  BACK,
  DECLINE,
  DONE,
  EDIT_NOTE,
  HIDE_NOTE,
  KEEP_EVERYWHERE,
  LABEL_SEPARATOR,
  NO_ANSWER,
  NOTE_LABEL,
  NOTE_PLACEHOLDER,
  nextUnansweredText,
  OPEN,
  OTHER,
  REVIEW_LABEL,
  SAVE,
  SEND,
  SEND_ANYWAY,
  STOP_AGENT,
  SUBMIT,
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
  type AskDraft,
  type QuestionAsk,
  type QuestionDraft,
} from "@/chat/question"
import { dismissAction, laterAction, useAskAbout, useStopFromAsk, type Answer, type AskSeat } from "@/headless/asks"
import { useQuestionDraft } from "@/headless/question-form"
import { SheetContent, Buttons, ErrorText, OptionRow, SheetButton, type SheetScroll } from "~/asks/controls"
import { icons } from "~/ui/icons"
import { Switch } from "~/ui/switch"

const INPUT_CLASS = "min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground"
const NUMBER_KEYBOARD = "decimal-pad"

function Title({ text }: { text: string }) {
  return <Text className="text-base font-semibold text-foreground">{text}</Text>
}

function QuestionField({
  question,
  draft,
  marked,
  error,
  onPosition,
  onChange,
}: {
  question: AskedQuestion
  draft: QuestionDraft
  marked: boolean
  error: boolean
  onPosition: (y: number) => void
  onChange: (draft: QuestionDraft) => void
}) {
  const typed = isTyped(question)
  return (
    <View testID="question-field" onLayout={event => onPosition(event.nativeEvent.layout.y)} className={`gap-1 rounded-md p-2 ${marked ? "border border-primary" : ""}`}>
      <Text className="text-sm font-medium text-foreground">{question.header}</Text>
      <Text selectable className="text-sm text-foreground">
        {question.question}
      </Text>
      {question.options.map((option) => {
        const picked = draft.picked.includes(option.label)
        return (
          <OptionRow
            key={option.label}
            label={option.label}
            description={option.description}
            picked={picked}
            many={question.multiple}
            onPress={() => onChange(pick(question, draft, option.label, !picked))}
          />
        )
      })}
      {question.answer?.kind !== "boolean" && (
        <TextInput
          placeholderTextColorClassName="accent-muted-foreground"
          accessibilityLabel={typed ? question.header : OTHER}
          placeholder={typed ? undefined : OTHER}
          keyboardType={question.answer?.kind === "number" ? NUMBER_KEYBOARD : undefined}
          value={draft.typed}
          onChangeText={(text) => onChange({ ...draft, typed: text })}
          className={INPUT_CLASS}
        />
      )}
      <ErrorText text={error ? REQUIRED_TEXT : null} />
    </View>
  )
}

function noteLabel(draft: AskDraft): string {
  if (draft.noting) return HIDE_NOTE
  return draft.note.trim() === "" ? ADD_NOTE : EDIT_NOTE
}

/** What the form would send, question by question, before it goes with some unanswered. */
function Review({ questions, labels }: { questions: AskedQuestion[]; labels: string[][] }) {
  return (
    <View accessibilityLabel={REVIEW_LABEL} className="gap-0.5">
      {questions.map((question, index) => (
        <Text key={index} className="text-xs text-foreground">
          <Text className="font-medium">{`${question.header} `}</Text>
          <Text className="text-muted-foreground">{labels[index].length === 0 ? NO_ANSWER : labels[index].join(LABEL_SEPARATOR)}</Text>
        </Text>
      ))}
    </View>
  )
}

/** The agent's questions, or a server's, as one form. Where it asks several,
 * it counts the answered ones, its main button marks the next unanswered one
 * until none is left, and Send anyway shows what would go before it sends. */
function FormQuestions({ ask, answer, seat }: { ask: QuestionAsk; answer: Answer; seat: AskSeat }) {
  const { draft, edit, several, labels, answered, left, reviewing } = useQuestionDraft(seat.sessionId, ask)
  const [missing, setMissing] = useState<number[]>([])
  const [marked, setMarked] = useState(-1)
  const scroll = useRef<SheetScroll>(null)
  const positions = useRef<number[]>([])
  const mark = (index: number) => {
    setMarked(index)
    const y = positions.current[index]
    if (y !== undefined) scroll.current?.scrollTo({ y, animated: true })
  }
  const stop = useStopFromAsk(seat.sessionId, ask)
  const about = useAskAbout(seat.sessionId, ask)
  const noted = takesNote(ask)
  const note = noted ? draft.note : ""
  const later = laterAction(ask, answer, seat)
  const dismiss = dismissAction(ask, answer, seat, note)
  const send = () => {
    const checked = questionAnswers(ask.questions, draft.answers)
    if (!("missing" in checked)) answer(ask.requestId, questionReply(checked.answers, note))
    else {
      setMissing(checked.missing)
      mark(checked.missing[0])
      edit({ reviewing: false })
    }
  }
  return (
    <SheetContent scrollRef={scroll} footer={<>
      {reviewing && <ScrollView className="max-h-24" keyboardShouldPersistTaps="handled"><Review questions={ask.questions} labels={labels} /></ScrollView>}
      <Buttons>
        {!ask.replaced &&
          (reviewing ? (
            <>
              <SheetButton testID="ask-send" icon={icons.send} label={SEND} tone="primary" onPress={send} />
              <SheetButton label={BACK} onPress={() => edit({ reviewing: false })} />
            </>
          ) : left > 0 ? (
            <>
              <SheetButton testID="ask-next-unanswered" label={nextUnansweredText(left)} tone="primary" onPress={() => mark(nextUnanswered(answered, marked))} />
              <SheetButton testID="ask-send-anyway" label={SEND_ANYWAY} tone="ghost" onPress={() => edit({ reviewing: true })} />
            </>
          ) : (
            <SheetButton testID="ask-answer" icon={icons.send} label={SUBMIT} tone="primary" onPress={send} />
          ))}
        {ask.source !== null && <SheetButton label={DECLINE} onPress={() => answer(ask.requestId, { reply: QUESTION_DECLINED_REPLY })} />}
        {about !== null && <SheetButton testID="ask-about" icon={icons.question} label={ASK_ABOUT} onPress={about} />}
        {later !== null && <SheetButton testID="ask-later" label={later.label} onPress={later.run} />}
        <SheetButton label={dismiss.label} onPress={dismiss.run} />
      </Buttons>
    </>}>
      <View className="flex-row items-start gap-2">
        <View className="min-w-0 flex-1">
          <Title text={questionTitle(ask)} />
        </View>
        {several && <Text className="text-xs text-muted-foreground">{answeredCountText(answered.length - left, answered.length)}</Text>}
      </View>
      {ask.questions.map((question, index) => (
        <QuestionField
          key={index}
          question={question}
          draft={draft.answers[index]}
          marked={index === marked}
          error={missing.includes(index)}
          onPosition={y => { positions.current[index] = y }}
          onChange={(changed) => edit({ answers: draft.answers.map((each, at) => (at === index ? changed : each)), reviewing: false })}
        />
      ))}
      {noted && draft.noting && (
        <TextInput
          placeholderTextColorClassName="accent-muted-foreground"
          testID="ask-note"
          accessibilityLabel={NOTE_LABEL}
          placeholder={NOTE_PLACEHOLDER}
          multiline
          value={draft.note}
          onChangeText={(text) => edit({ note: text })}
          className={INPUT_CLASS}
        />
      )}
      <Buttons>
        {noted && <SheetButton testID="ask-note-toggle" icon={icons.note} label={noteLabel(draft)} tone="ghost" onPress={() => edit({ noting: !draft.noting })} />}
        {stop !== null && <SheetButton testID="ask-stop" icon={icons.stop} label={STOP_AGENT} tone="ghost" onPress={stop} />}
      </Buttons>
    </SheetContent>
  )
}

/** The masked field `request_secret` asks for. */
function SecretQuestion({ ask, question, answer }: { ask: QuestionAsk; question: AskedQuestion; answer: Answer }) {
  const [value, setValue] = useState("")
  const [everywhere, setEverywhere] = useState(false)
  return (
    <SheetContent footer={
      <Buttons>
        {!ask.replaced && <SheetButton label={SAVE} tone="primary" disabled={value === ""} onPress={() => answer(ask.requestId, secretReply(value, everywhere))} />}
        <SheetButton label={DECLINE} onPress={() => answer(ask.requestId, secretReply(null, false))} />
      </Buttons>
    }>
      <Title text={question.header} />
      <Text selectable className="text-sm text-foreground">
        {question.question}
      </Text>
      <TextInput placeholderTextColorClassName="accent-muted-foreground" secureTextEntry autoComplete="off" accessibilityLabel={question.header} value={value} onChangeText={setValue} className={INPUT_CLASS} />
      <Pressable onPress={() => setEverywhere(!everywhere)} className="min-h-11 flex-row items-center gap-3">
        <Switch value={everywhere} onValueChange={setEverywhere} />
        <Text className="text-sm text-foreground">{KEEP_EVERYWHERE}</Text>
      </Pressable>
    </SheetContent>
  )
}

/** A page an MCP server asks the user to open, answered once they are done there. */
function LinkQuestion({ ask, url, answer }: { ask: QuestionAsk; url: string; answer: Answer }) {
  return (
    <SheetContent footer={
      <Buttons>
        {!ask.replaced && <SheetButton label={DONE} tone="primary" onPress={() => answer(ask.requestId, { reply: QUESTION_ACCEPTED_REPLY })} />}
        <SheetButton label={DECLINE} onPress={() => answer(ask.requestId, { reply: QUESTION_DECLINED_REPLY })} />
      </Buttons>
    }>
      <Title text={questionTitle(ask)} />
      <Text className="text-sm text-primary underline" onPress={() => void Linking.openURL(url)}>
        {`${OPEN} ${url}`}
      </Text>
    </SheetContent>
  )
}

/** A shared native session's question: a form of label lists, the masked
 * field `request_secret` asks for, or a page to open. */
export function QuestionCard({ ask, answer, seat }: { ask: QuestionAsk; answer: Answer; seat: AskSeat }) {
  const secret = secretQuestion(ask.questions)
  if (secret !== null) return <SecretQuestion ask={ask} question={secret} answer={answer} />
  const url = openableUrl(ask.source?.url)
  if (url !== null && ask.questions.length === 0) return <LinkQuestion ask={ask} url={url} answer={answer} />
  return <FormQuestions ask={ask} answer={answer} seat={seat} />
}
