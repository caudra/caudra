import { useContext, useState } from "react"
import { Text, View } from "react-native"

import { exitLabel } from "@/chat/tools/model"
import type { OutputOf } from "@/chat/tools/output"
import { cutLine, filteredLine, OUTPUT_LIMIT, SESSION_WORKDIR, SHOW_FILTERED, SHOW_RAW, STDERR } from "@/chat/tools/shell"
import { BodyButton, Caption, ExitInHeader, TextBlock, type BodyProps } from "~/chat/tools/kit"
import { MONO } from "~/markdown/fonts"

/** A command's result: where it ran when that is not the session's directory,
 * how it exited where the header does not say, and what it printed, stdout
 * and stderr apart. Output the server filtered for the model shows as the
 * model read it, with the raw capture a tap away. */
export function ShellBody({ value }: BodyProps<OutputOf<"Shell">>) {
  const [raw, setRaw] = useState(false)
  const filtered = value.filter !== null && !raw
  const exit = useContext(ExitInHeader) ? null : exitLabel({ Shell: value })
  const workdir = value.relative_workdir !== "" && value.relative_workdir !== SESSION_WORKDIR ? value.relative_workdir : null
  const cuts = [
    cutLine("stdout", value.stdout, value.stdout_utf8_bytes, value.stdout_preview_truncated || value.stdout_capture_truncated),
    cutLine("stderr", value.stderr, value.stderr_utf8_bytes, value.stderr_preview_truncated || value.stderr_capture_truncated),
  ].filter((line) => line !== null)
  return (
    <>
      {(workdir || exit) && (
        <View className="flex-row flex-wrap items-center gap-2">
          {workdir && <Text selectable style={MONO} className="text-xs text-muted-foreground">{workdir}</Text>}
          {exit && <Text testID="shell-exit" className="text-xs text-destructive">{exit}</Text>}
        </View>
      )}
      {value.filter && (
        <View testID="shell-filtered" className="flex-row flex-wrap items-center gap-2">
          <Text className="text-xs text-muted-foreground">{filteredLine(value.filter)}</Text>
          <BodyButton label={raw ? SHOW_FILTERED : SHOW_RAW} onPress={() => setRaw(!raw)} />
        </View>
      )}
      {filtered ? (
        <TextBlock text={value.model_text} />
      ) : (
        <>
          {value.stdout !== "" && <TextBlock text={value.stdout} />}
          {value.stderr !== "" && (
            <View accessibilityLabel={STDERR} className="gap-1">
              <Caption>{STDERR}</Caption>
              <TextBlock text={value.stderr} />
            </View>
          )}
        </>
      )}
      {cuts.map((line) => (
        <Caption key={line}>{line}</Caption>
      ))}
      {value.output_limit_exceeded && <Caption>{OUTPUT_LIMIT}</Caption>}
    </>
  )
}
