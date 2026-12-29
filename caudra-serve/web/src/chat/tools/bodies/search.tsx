import { useMemo } from "react"

import { CodeBlock } from "#web/chat/code-block"
import { FileLink, LineLink } from "#web/chat/file-link"
import { STICKY_HEADER, STICKY_SCOPE } from "#web/chat/sticky"
import { Entries, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"
import { languageOf } from "@/chat/tools/bodies"
import { graphRowDetail, markedLines, markedPieces, matcherOf, searchCounts, type GrepLine } from "@/chat/tools/search"

/** The lines a search found, under links to their files and lines, what the pattern matched marked. */
export function GrepBody({ value, input }: BodyProps<OutputOf<"GrepResult">>) {
  const matcher = useMemo(() => matcherOf(input), [input])
  const marks = useMemo(() => (matcher === null ? new Set<GrepLine>() : markedLines(value)), [matcher, value])
  return (
    <>
      <p className="text-muted-foreground" data-testid="search-counts">
        {searchCounts(value)}
      </p>
      <Entries entries={value.entries}>
        {(entry) => (
          <section key={entry.path} className={`${STICKY_SCOPE} overflow-clip rounded border p-2`}>
            <div className={`${STICKY_HEADER} -mx-2 -my-1 px-2 py-1 max-sm:in-[.tool[data-nested]]:static!`}>
              <FileLink path={entry.path} />
            </div>
            <Entries entries={entry.groups}>
              {(group, index) => (
                <div key={index} className="my-1 border-t pt-1">
                  <Entries entries={group.lines}>
                    {(line, index) => (
                      <div key={index} className="flex gap-3 font-mono leading-5" data-hit={line.is_match}>
                        <LineLink path={entry.path} line={line.line_nr} />
                        <span className="min-w-0 whitespace-pre-wrap break-words">
                          {matcher !== null && marks.has(line)
                            ? markedPieces(line.text, matcher).map((piece) => (typeof piece === "string" ? piece : <mark key={piece.at}>{piece.mark}</mark>))
                            : line.text}
                        </span>
                      </div>
                    )}
                  </Entries>
                </div>
              )}
            </Entries>
          </section>
        )}
      </Entries>
    </>
  )
}

export function GraphBody({ value }: BodyProps<OutputOf<"SourceCodeGraph">>) {
  return (
    <>
      <h4>{value.headline}</h4>
      <Entries entries={value.rows}>
        {(row, index) => (
          <div key={index} className="rounded border p-2">
            <FileLink path={row.path} line={row.line_start}>
              {row.name}
            </FileLink>{" "}
            <span className="text-muted-foreground">{row.kind}</span>
            <p className="text-muted-foreground">{graphRowDetail(row)}</p>
          </div>
        )}
      </Entries>
      {value.source && <CodeBlock text={value.source.lines.join("\n")} startLine={value.source.line_start} language={languageOf(value.source.path)} />}
      <p>{value.footer}</p>
    </>
  )
}
