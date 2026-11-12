import { Markdown } from "@/chat/markdown"
import { FileLink } from "@/chat/file-link"
import { Details, Entries, Text, type BodyProps, type OutputOf } from "@/chat/tools/bodies/kit"
import { Badge } from "@/components/ui/badge"

export function PlainBody({ value }: BodyProps<OutputOf<"Plain" | "ReadDir">>) {
  return <Text text={value.text} />
}

export function MarkdownBody({ value }: BodyProps<OutputOf<"Markdown">>) {
  return <Markdown text={value.text} />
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

export function AnswersBody({ value }: BodyProps<OutputOf<"Answers">>) {
  return (
    <>
      {!Array.isArray(value) && <p>{value.note}</p>}
      <Entries entries={Array.isArray(value) ? value : value.answers} list="dl">
        {(answer, index) => (
          <div key={index} className="mb-2">
            <dt className="font-medium">{answer.header}</dt>
            <dd>
              {answer.labels.join(", ")}
              {answer.by === "autopilot" && <Badge variant="secondary">Autopilot</Badge>}
            </dd>
          </div>
        )}
      </Entries>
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
          <p key={command.id}>
            {command.available ? "✓" : "×"} {command.id} {command.version}
          </p>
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
            <Details key={note.name} title={`${note.name} · ${note.tokens} tokens`}>
              <Markdown text={note.body} />
            </Details>
          )}
        </Entries>
      ) : value.kind === "hits" ? (
        <>
          <h4>Search · {value.query}</h4>
          <Entries entries={value.hits}>
            {(hit) => (
              <p key={hit.seq}>
                {hit.path ? <FileLink path={hit.path}>{hit.name}</FileLink> : hit.name} · {hit.heading}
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
                  <p key={note.name}>
                    {note.name} · {note.tokens} tokens
                  </p>
                )}
              </Entries>
            </Details>
          )}
        </Entries>
      )}
    </>
  )
}
