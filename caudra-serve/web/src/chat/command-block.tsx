import { useContext, useMemo } from "react"

import { CodeBlock, type Toggle } from "#web/chat/code-block"
import { useCommandFormat } from "#web/chat/command-format-setting"
import { Streaming } from "@/chat/streaming"
import { COMMAND_LANGUAGE } from "@/chat/tools/output"
import { formatShell } from "@/highlight/shell-format"

/** Shell `command` laid out for reading, or as written where the reader chose that or it reads
 * well already, with the switch between the two where they differ. */
export function useLaidOut(command: string): { text: string; format: Toggle | undefined } {
  const streaming = useContext(Streaming)
  const formatted = useMemo(() => (streaming ? null : formatShell(command)), [command, streaming])
  const [on, set] = useCommandFormat()
  const format = useMemo(() => (formatted === null ? undefined : { on, set }), [formatted, on, set])
  return { text: formatted !== null && on ? formatted : command, format }
}

/** A shell command laid out for reading unless the reader chose otherwise, the copy button
 * copying it as written either way. One the model is still writing shows as written. */
export function CommandBlock({ command, numbered = false }: { command: string; numbered?: boolean }) {
  const { text, format } = useLaidOut(command)
  return <CodeBlock text={text} copy={command} language={COMMAND_LANGUAGE} numbered={numbered} format={format} />
}
