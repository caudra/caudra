import { useContext, useMemo } from "react"
import { Text, View } from "react-native"

import { answerSheet } from "@/chat/answered"
import { NO_ANSWER } from "@/chat/ask-words"
import { Streaming } from "@/chat/streaming"
import { AUTOPILOT, commandLine, hitCollection, memorySearch, NOT_PICKED, NOTE, noteTitle, PICKED } from "@/chat/tools/bodies"
import type { OutputOf } from "@/chat/tools/output"
import { TodoRow } from "~/chat/todo-sheet"
import { BoundedText, Details, Entries, FileLink, MUTED, TextBlock, WORD_SEPARATOR, type BodyProps } from "~/chat/tools/kit"
import { Markdown } from "~/markdown/markdown"
import { MONO } from "~/markdown/fonts"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

const HEADING = "text-sm font-medium text-foreground"
const QUESTION = "text-sm text-muted-foreground"
const PICK_SEPARATOR = ": "
const DESCRIPTION_SEPARATOR = ", "

export function PlainBody({ value }: BodyProps<OutputOf<"Plain" | "ReadDir">>) {
  return <TextBlock text={value.text} />
}

/** A `typst`, `pdf` or `docs` call: the files it wrote, each opening in the editor, then its note. */
export function WrittenBody({ value }: BodyProps<OutputOf<"Typst" | "Pdf" | "Docs">>) {
  const written = typeof value.written === "string" ? [value.written] : (value.written ?? [])
  return (
    <>
      {written.map((path) => <FileLink key={path} path={path} />)}
      <TextBlock text={value.text} />
    </>
  )
}

export function MarkdownBody({ value }: BodyProps<OutputOf<"Markdown">>) {
  return <Markdown text={value.text} streaming={useContext(Streaming)} />
}

export function SkillBody({ value }: BodyProps<OutputOf<"Skill">>) {
  return (
    <>
      <Text selectable style={MONO} className="text-xs text-muted-foreground">{value.location}</Text>
      <Markdown text={value.body} />
    </>
  )
}

export function TodoBody({ value }: BodyProps<OutputOf<"TodoList">>) {
  return (
    <View testID="todo-body" className="gap-1">
      <Entries entries={value}>{(todo, index) => <TodoRow key={index} todo={todo} />}</Entries>
    </View>
  )
}

export function InstructionsBody({ value }: BodyProps<OutputOf<"Instructions">>) {
  return (
    <Entries entries={value.blocks}>
      {(block) => (
        <Details key={block.path} id={block.path} title={block.path}>
          <Markdown text={block.content} />
        </Details>
      )}
    </Entries>
  )
}

/** What a screen reader says of an option: whether it was picked, its label, and what it means where it says. */
function optionLabel(label: string, description: string, picked: boolean): string {
  const named = (picked ? PICKED : NOT_PICKED) + PICK_SEPARATOR + label
  return description === "" ? named : named + DESCRIPTION_SEPARATOR + description
}

function AnswerOption({ label, description, picked }: { label: string; description: string; picked: boolean }) {
  return (
    <View testID="answer-option" accessible accessibilityLabel={optionLabel(label, description, picked)} className="flex-row items-start gap-1.5">
      <Icon icon={picked ? icons.answer.picked : icons.answer.notPicked} size="sm" className={picked ? "text-emerald-700 dark:text-emerald-300" : "text-muted-foreground"} />
      <View className="min-w-0 flex-1">
        <Text selectable className={`text-sm ${picked ? "text-foreground" : "text-muted-foreground"}`}>{label}</Text>
        {description !== "" && <Text selectable className={MUTED}>{description}</Text>}
      </View>
    </View>
  )
}

/** Each question as it was answered, as the TUI draws it: what it asked, the
 * options it offered with the picked ones marked, what was typed instead,
 * and the note under all of them. */
export function AnswersBody({ value, input }: BodyProps<OutputOf<"Answers">>) {
  const sheet = useMemo(() => answerSheet(value, input), [value, input])
  return (
    <View className="gap-2">
      <Entries entries={sheet.questions}>
        {(question, index) => (
          <View key={index} testID="answered-question" className="gap-0.5">
            <Text selectable className={HEADING}>
              {question.header}
              {question.autopilot && <Text className="font-normal text-muted-foreground">{`${WORD_SEPARATOR}${AUTOPILOT}`}</Text>}
            </Text>
            {question.question !== "" && <BoundedText text={question.question} className={QUESTION} />}
            {question.options.map((option) => (
              <AnswerOption key={option.label} {...option} />
            ))}
            {question.typed.map((label, typed) => (
              <AnswerOption key={`typed:${typed}`} label={label} description="" picked />
            ))}
            {question.typed.length === 0 && question.options.every((option) => !option.picked) && <Text className="text-sm text-muted-foreground">{NO_ANSWER}</Text>}
          </View>
        )}
      </Entries>
      {sheet.note !== "" && (
        <View className="gap-0.5">
          <Text className={HEADING}>{NOTE}</Text>
          <Text selectable className="text-sm text-foreground">{sheet.note}</Text>
        </View>
      )}
    </View>
  )
}

export function EnvironmentBody({ value }: BodyProps<OutputOf<"Environment">>) {
  return (
    <View className="gap-1">
      <Text selectable className={HEADING}>{value.headline}</Text>
      <Text selectable className="text-sm text-foreground">{value.summary}</Text>
      {value.facts.map((fact) => (
        <View key={fact.label} className="flex-row gap-3">
          <Text className="w-28 text-sm text-muted-foreground">{fact.label}</Text>
          <Text selectable className="min-w-0 flex-1 text-sm text-foreground">{fact.value}</Text>
        </View>
      ))}
      <Entries entries={value.commands}>
        {(command) => (
          <Text key={command.id} selectable style={MONO} className="text-xs text-foreground">
            {commandLine(command)}
          </Text>
        )}
      </Entries>
    </View>
  )
}

/** What the memory tool read or found: notes by line, whole, by search hit, or grouped by tag. */
export function MemoryBody({ value }: BodyProps<OutputOf<"Memory">>) {
  return (
    <View className="gap-1">
      {value.notices?.map((notice) => (
        <Text key={notice} className="text-sm text-muted-foreground">{notice}</Text>
      ))}
      {value.kind === "lines" ? (
        <>
          <Text selectable className={HEADING}>{value.heading}</Text>
          <Entries entries={value.lines}>
            {(line) => (
              <View key={line.id} className="flex-row items-baseline gap-2">
                <Text style={MONO} className={MUTED}>{line.id}</Text>
                <Text selectable className="min-w-0 flex-1 text-sm text-foreground">{line.text}</Text>
              </View>
            )}
          </Entries>
        </>
      ) : value.kind === "notes" ? (
        <Entries entries={value.notes}>
          {(note) => (
            <Details key={note.name} id={note.name} title={noteTitle(note)}>
              <Markdown text={note.body} />
            </Details>
          )}
        </Entries>
      ) : value.kind === "hits" ? (
        <>
          <Text selectable className={HEADING}>{memorySearch(value.query)}</Text>
          <Entries entries={value.hits}>
            {(hit) => (
              <View key={hit.seq} testID="memory-hit">
                <Text className="text-sm text-foreground">
                  {hit.path ? <FileLink path={hit.path}>{hit.name}</FileLink> : hit.name}
                  {`${WORD_SEPARATOR}${hit.heading}${hitCollection(hit.collection)}`}
                </Text>
                {hit.line ? <Text selectable className={MUTED}>{hit.line}</Text> : null}
              </View>
            )}
          </Entries>
        </>
      ) : (
        <Entries entries={value.groups}>
          {(group) => (
            <Details key={group.tag} id={group.tag} title={group.tag}>
              <Entries entries={group.notes}>
                {(note) => (
                  <Text key={note.name} selectable className="text-sm text-foreground">
                    {noteTitle(note)}
                  </Text>
                )}
              </Entries>
            </Details>
          )}
        </Entries>
      )}
    </View>
  )
}
