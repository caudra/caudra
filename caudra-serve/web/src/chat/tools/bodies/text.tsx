import { CheckIcon, CircleIcon } from "lucide-react"
import { useContext, useMemo } from "react"

import { answerSheet } from "@/chat/answered"
import { NO_ANSWER } from "@/chat/ask-words"
import { AUTOPILOT, commandLine, hitCollection, memorySearch, NOT_PICKED, NOTE, noteTitle, PICKED } from "@/chat/tools/bodies"
import { Markdown } from "#web/chat/markdown"
import { Streaming } from "@/chat/streaming"
import { FileLink } from "#web/chat/file-link"
import { BoundedText } from "#web/chat/show-more"
import { Details, Entries, Text, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"
import { cn } from "#web/lib/utils"

export function PlainBody({ value }: BodyProps<OutputOf<"Plain" | "ReadDir">>) {
  return <Text text={value.text} />
}

export function MarkdownBody({ value }: BodyProps<OutputOf<"Markdown">>) {
  return <Markdown text={value.text} streaming={useContext(Streaming)} />
}

export function SkillBody({ value }: BodyProps<OutputOf<"Skill">>) {
  return (
    <>
      <p className="font-mono">{value.location}</p>
      <Markdown text={value.body} />
    </>
  )
}

export function InstructionsBody({ value }: BodyProps<OutputOf<"Instructions">>) {
  return (
    <Entries entries={value.blocks}>
      {(block) => (
        <Details key={block.path} title={block.path}>
          <Markdown text={block.content} />
        </Details>
      )}
    </Entries>
  )
}

function AnswerOption({ label, description, picked }: { label: string; description: string; picked: boolean }) {
  const Mark = picked ? CheckIcon : CircleIcon
  return (
    <li className="flex items-start gap-1.5" data-picked={picked}>
      <Mark
        role="img"
        aria-label={picked ? PICKED : NOT_PICKED}
        className={cn("mt-0.5 size-3.5 shrink-0", picked ? "text-(--git-added)" : "p-0.5 text-muted-foreground")}
      />
      <span className={cn("min-w-0 whitespace-pre-wrap", !picked && "text-muted-foreground")}>
        {label}
        {description && <span className="block text-muted-foreground">{description}</span>}
      </span>
    </li>
  )
}

/** Each question as it was answered, as the TUI draws it: what it asked, the
 * options it offered with the picked ones marked, what was typed instead,
 * and the note under all of them. */
export function AnswersBody({ value, input }: BodyProps<OutputOf<"Answers">>) {
  const sheet = useMemo(() => answerSheet(value, input), [value, input])
  return (
    <>
      <Entries entries={sheet.questions} list="ol" className="flex flex-col gap-2">
        {(question, index) => (
          <li key={index} className="flex flex-col gap-0.5" data-testid="answered-question">
            <p className="font-medium">
              {question.header}
              {question.autopilot && <span className="font-normal text-muted-foreground"> · {AUTOPILOT}</span>}
            </p>
            {question.question && <BoundedText text={question.question} className="font-sans whitespace-pre-wrap text-muted-foreground" />}
            <ul className="flex flex-col gap-0.5">
              {question.options.map((option) => (
                <AnswerOption key={option.label} {...option} />
              ))}
              {question.typed.map((label, typed) => (
                <AnswerOption key={`typed:${typed}`} label={label} description="" picked />
              ))}
              {question.typed.length === 0 && question.options.every((option) => !option.picked) && <li className="text-muted-foreground">{NO_ANSWER}</li>}
            </ul>
          </li>
        )}
      </Entries>
      {sheet.note && (
        <div className="flex flex-col gap-0.5">
          <p className="font-medium">{NOTE}</p>
          <p className="whitespace-pre-wrap">{sheet.note}</p>
        </div>
      )}
    </>
  )
}

export function EnvironmentBody({ value }: BodyProps<OutputOf<"Environment">>) {
  return (
    <>
      <h4>{value.headline}</h4>
      <p>{value.summary}</p>
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1">
        {value.facts.map((fact) => (
          <div key={fact.label} className="contents">
            <dt className="text-muted-foreground">{fact.label}</dt>
            <dd className="break-words">{fact.value}</dd>
          </div>
        ))}
      </dl>
      <Entries entries={value.commands}>
        {(command) => (
          <p key={command.id}>{commandLine(command)}</p>
        )}
      </Entries>
    </>
  )
}

export function MemoryBody({ value }: BodyProps<OutputOf<"Memory">>) {
  return (
    <>
      {value.notices?.map((notice) => (
        <p key={notice}>{notice}</p>
      ))}
      {value.kind === "lines" ? (
        <>
          <h4>{value.heading}</h4>
          <Entries entries={value.lines}>
            {(line) => (
              <p key={line.id}>
                <span className="mr-2 font-mono text-muted-foreground">{line.id}</span>
                {line.text}
              </p>
            )}
          </Entries>
        </>
      ) : value.kind === "notes" ? (
        <Entries entries={value.notes}>
          {(note) => (
            <Details key={note.name} title={noteTitle(note)}>
              <Markdown text={note.body} />
            </Details>
          )}
        </Entries>
      ) : value.kind === "hits" ? (
        <>
          <h4>{memorySearch(value.query)}</h4>
          <Entries entries={value.hits}>
            {(hit) => (
              <p key={hit.seq}>
                {hit.path ? <FileLink path={hit.path}>{hit.name}</FileLink> : hit.name} · {hit.heading}
                {hitCollection(hit.collection)}
                <br />
                {hit.line}
              </p>
            )}
          </Entries>
        </>
      ) : (
        <Entries entries={value.groups}>
          {(group) => (
            <Details key={group.tag} title={group.tag}>
              <Entries entries={group.notes}>
                {(note) => (
                  <p key={note.name}>{noteTitle(note)}</p>
                )}
              </Entries>
            </Details>
          )}
        </Entries>
      )}
    </>
  )
}
