import { Text, View } from "react-native"

import { INDEX_TRUNCATED, languageOf, PARSE_ERROR, rangeLine } from "@/chat/tools/bodies"
import type { OutputOf } from "@/chat/tools/output"
import { Entries, FileLink, MUTED, PagedCode, type BodyProps } from "~/chat/tools/kit"
import { MONO } from "~/markdown/fonts"

const DIRECTORY_MARK = "/"

/** A read: its file, opened at the line it starts, the range it covers, and the lines it read, numbered. */
export function ReadCodeBody({ value }: BodyProps<OutputOf<"ReadCode">>) {
  return (
    <>
      <View className="flex-row flex-wrap items-baseline gap-2">
        <FileLink path={value.path} line={value.start_line} />
        <Text className={MUTED}>{rangeLine(value.start_line, value.lines.length, value.total_lines)}</Text>
      </View>
      <PagedCode text={value.lines.join("\n")} language={languageOf(value.path)} startLine={value.start_line} />
    </>
  )
}

/** A directory's entries, or a file's outline with each line opening the source it stands for. */
export function IndexBody({ value }: BodyProps<OutputOf<"Index">>) {
  return (
    <>
      <FileLink path={value.path} />
      {value.kind === "directory" ? (
        <View testID="index-entries" className="gap-0.5">
          <Entries entries={value.entries}>
            {(entry) => (
              <FileLink key={entry.name} path={`${value.path}/${entry.name}`}>
                {entry.kind === "directory" ? `${entry.name}${DIRECTORY_MARK}` : entry.name}
              </FileLink>
            )}
          </Entries>
        </View>
      ) : (
        <>
          <View testID="index-lines">
            <Entries entries={value.lines}>
              {(line) =>
                line.source_range ? (
                  <FileLink key={line.output_line} path={value.path} line={line.source_range.start_line}>
                    {line.text}
                  </FileLink>
                ) : (
                  <Text key={line.output_line} selectable style={MONO} className="text-xs text-foreground">
                    {line.text}
                  </Text>
                )
              }
            </Entries>
          </View>
          {value.parse_error && <Text className={MUTED}>{PARSE_ERROR}</Text>}
        </>
      )}
      {value.truncated && <Text className={MUTED}>{INDEX_TRUNCATED}</Text>}
    </>
  )
}
