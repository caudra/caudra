import { CodeBlock } from "#web/chat/code-block"
import { FileLink } from "#web/chat/file-link"
import { Entries, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"
import { outputMedia } from "@/media/model"
import { MediaRow } from "#web/media/row"

function languageOf(path: string): string | undefined {
  return path.split(".").at(-1)
}

/** The range a read covers, and of how much. */
function rangeLine(start: number, count: number, total: number): string {
  if (count === 0) return `${total.toLocaleString()} lines in file`
  return `Lines ${start.toLocaleString()}–${(start + count - 1).toLocaleString()} of ${total.toLocaleString()}`
}

export function ReadCodeBody({ value }: BodyProps<OutputOf<"ReadCode">>) {
  return (
    <>
      <div className="flex flex-wrap items-baseline gap-2">
        <FileLink path={value.path} line={value.start_line} />
        <span className="text-muted-foreground">{rangeLine(value.start_line, value.lines.length, value.total_lines)}</span>
      </div>
      {outputMedia({ ReadCode: value }).map((item) => (
        <MediaRow key={item.title} item={item} />
      ))}
      <CodeBlock text={value.lines.join("\n")} language={languageOf(value.path)} startLine={value.start_line} />
    </>
  )
}

export function IndexBody({ value }: BodyProps<OutputOf<"Index">>) {
  return (
    <>
      <FileLink path={value.path} />
      {value.kind === "directory" ? (
        <Entries entries={value.entries} list="ul">
          {(entry) => (
            <li key={entry.name}>
              <FileLink path={`${value.path}/${entry.name}`}>
                {entry.name}
                {entry.kind === "directory" ? "/" : ""}
              </FileLink>
            </li>
          )}
        </Entries>
      ) : (
        <>
          <Entries entries={value.lines}>
            {(line) => (
              <div key={line.output_line} className="font-mono whitespace-pre-wrap" data-semantic={line.semantic}>
                {line.source_range ? (
                  <FileLink path={value.path} line={line.source_range.start_line}>
                    {line.text}
                  </FileLink>
                ) : (
                  line.text
                )}
              </div>
            )}
          </Entries>
          {value.parse_error && <p>Some syntax could not be parsed.</p>}
        </>
      )}
      {value.truncated && <p>Index truncated.</p>}
    </>
  )
}
