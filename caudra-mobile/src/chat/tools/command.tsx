import { useMemo } from "react"

import { useLaidOutSnippet } from "@/chat/laid-out"
import { SNIPPET_LANGUAGE } from "@/chat/tools/nested"
import { COMMAND_LANGUAGE } from "@/chat/tools/output"
import { formatShell } from "@/highlight/shell-format"
import { CodeBlock } from "~/markdown/code-block"

/** A shell command laid out for reading, the copy button copying it as written. One the model is
 * still `drafting` shows as written. */
export function CommandBlock({ command, drafting }: { command: string; drafting: boolean }) {
  const formatted = useMemo(() => (drafting ? null : formatShell(command)), [command, drafting])
  return <CodeBlock text={formatted ?? command} copy={command} language={COMMAND_LANGUAGE} />
}

/** A snippet as the server laid it out, when it did, the copy button copying it as written. */
export function SnippetBlock({ source }: { source: string }) {
  return <CodeBlock text={useLaidOutSnippet(source) ?? source} copy={source} language={SNIPPET_LANGUAGE} />
}
