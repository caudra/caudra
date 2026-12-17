import { useMemo } from "react"

import { COMMAND_LANGUAGE } from "@/chat/tools/output"
import { formatShell } from "@/highlight/shell-format"
import { CodeBlock } from "~/markdown/code-block"

/** A shell command laid out for reading, the copy button copying it as written. One the model is
 * still `drafting` shows as written. */
export function CommandBlock({ command, drafting }: { command: string; drafting: boolean }) {
  const formatted = useMemo(() => (drafting ? null : formatShell(command)), [command, drafting])
  return <CodeBlock text={formatted ?? command} copy={command} language={COMMAND_LANGUAGE} />
}
