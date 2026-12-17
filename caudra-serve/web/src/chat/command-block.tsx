import { useContext, useMemo } from "react"

import { CodeBlock, type Toggle } from "#web/chat/code-block"
import { useCodeFormat } from "#web/chat/code-format-setting"
import { useLaidOutSnippet } from "@/chat/laid-out"
import { Streaming } from "@/chat/streaming"
import { COMMAND_LANGUAGE } from "@/chat/tools/output"
import { SNIPPET_LANGUAGE } from "@/chat/tools/nested"
import { formatShell } from "@/highlight/shell-format"

interface Shown {
  text: string
  format: Toggle | undefined
}

/** `laidOut` unless the reader chose `written` or the model is still writing it, with the switch
 * between the two where there is a laid out text to switch to. */
function useShown(written: string, laidOut: string | null): Shown {
  const streaming = useContext(Streaming)
  const [on, set] = useCodeFormat()
  const shown = streaming ? null : laidOut
  const format = useMemo(() => (shown === null ? undefined : { on, set }), [shown, on, set])
  return { text: shown !== null && on ? shown : written, format }
}

/** Shell `command` laid out for reading, or as written where the reader chose that or it reads
 * well already, with the switch between the two where they differ. */
export function useLaidOut(command: string): Shown {
  const streaming = useContext(Streaming)
  const formatted = useMemo(() => (streaming ? null : formatShell(command)), [command, streaming])
  return useShown(command, formatted)
}

/** A shell command laid out for reading unless the reader chose otherwise, the copy button
 * copying it as written either way. One the model is still writing shows as written. */
export function CommandBlock({ command, numbered = false }: { command: string; numbered?: boolean }) {
  const { text, format } = useLaidOut(command)
  return <CodeBlock text={text} copy={command} language={COMMAND_LANGUAGE} numbered={numbered} format={format} />
}

/** A snippet as the server laid it out, when it did, under the same switch as commands. */
export function SnippetBlock({ source }: { source: string }) {
  const { text, format } = useShown(source, useLaidOutSnippet(source))
  return <CodeBlock text={text} copy={source} language={SNIPPET_LANGUAGE} format={format} />
}
