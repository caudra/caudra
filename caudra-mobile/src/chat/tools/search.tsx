import { useMemo, useState } from "react"
import { Text, View } from "react-native"

import { languageOf } from "@/chat/tools/bodies"
import { moreEntries, type OutputOf } from "@/chat/tools/output"
import { graphRowDetail, GREP_LINES, grepPage, markedLines, markedPieces, matcherOf, searchCounts, type GrepLine } from "@/chat/tools/search"
import { BodyButton, CARD, Entries, FileLink, MUTED, PagedCode, type BodyProps } from "~/chat/tools/kit"
import { MONO } from "~/markdown/fonts"

/** What the pattern matched in `text`, marked. */
function Marked({ text, matcher }: { text: string; matcher: RegExp }) {
  return markedPieces(text, matcher).map((piece, index) =>
    typeof piece === "string" ? (
      piece
    ) : (
      <Text key={index} testID="grep-mark" className="bg-yellow-300/50 dark:bg-yellow-700/60">
        {piece.mark}
      </Text>
    )
  )
}

/** The lines a search found, under links to their files and lines, what
 * the pattern matched marked, up to one budget of lines across every file,
 * which each tap on the offer of the rest grows. */
export function GrepBody({ value, input }: BodyProps<OutputOf<"GrepResult">>) {
  const [budget, setBudget] = useState(GREP_LINES)
  const matcher = useMemo(() => matcherOf(input), [input])
  const marks = useMemo(() => (matcher === null ? new Set<GrepLine>() : markedLines(value)), [matcher, value])
  const { entries, hidden } = useMemo(() => grepPage(value, budget), [value, budget])
  return (
    <>
      <Text testID="search-counts" className={MUTED}>{searchCounts(value)}</Text>
      {entries.map((entry) => (
        <View key={entry.path} testID="grep-file" className={CARD}>
          <FileLink path={entry.path} />
          {entry.groups.map((group, index) => (
            <View key={index} className="border-t border-border pt-1">
              {group.lines.map((line, index) => (
                <View key={index} testID={line.is_match ? "grep-hit" : "grep-context"} className="flex-row gap-2">
                  <View className="w-10 items-end">
                    <FileLink path={entry.path} line={line.line_nr}>
                      {line.line_nr}
                    </FileLink>
                  </View>
                  <Text selectable style={MONO} className={`min-w-0 flex-1 text-xs ${line.is_match ? "text-foreground" : "text-muted-foreground"}`}>
                    {matcher !== null && marks.has(line) ? <Marked text={line.text} matcher={matcher} /> : line.text}
                  </Text>
                </View>
              ))}
            </View>
          ))}
        </View>
      ))}
      {hidden > 0 && <BodyButton label={moreEntries(hidden)} onPress={() => setBudget(budget + GREP_LINES)} />}
    </>
  )
}

/** The symbols a source graph query found, each opening where it is defined, and the source it read. */
export function GraphBody({ value }: BodyProps<OutputOf<"SourceCodeGraph">>) {
  return (
    <>
      <Text selectable className="text-sm font-medium text-foreground">{value.headline}</Text>
      <Entries entries={value.rows}>
        {(row, index) => (
          <View key={index} testID="graph-row" className={CARD}>
            <Text className="text-sm text-foreground">
              <FileLink path={row.path} line={row.line_start}>
                {row.name}
              </FileLink>
              <Text className="text-muted-foreground">{` ${row.kind}`}</Text>
            </Text>
            <Text selectable className={MUTED}>{graphRowDetail(row)}</Text>
          </View>
        )}
      </Entries>
      {value.source && <PagedCode text={value.source.lines.join("\n")} language={languageOf(value.source.path)} startLine={value.source.line_start} />}
      {value.footer !== "" && <Text selectable className={MUTED}>{value.footer}</Text>}
    </>
  )
}
