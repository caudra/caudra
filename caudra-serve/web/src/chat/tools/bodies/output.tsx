import { memo } from "react"

import type { ToolOutput } from "@/acp/structured"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { kindOf, MAX_NESTING, Text } from "#web/chat/tools/bodies/kit"
import { bodyOf } from "#web/chat/tools/bodies/registry"

export const TOO_DEEP = "Calls nested deeper than this are not shown."

/** The one way any call's output is drawn, wherever it sits: the body its kind
 * names in the registry, inside a group named for the kind. A call inside a
 * batch or a snippet comes back here one level deeper. */
export const OutputBody = memo(function OutputBody({ output, depth = 0, scope, input }: { output: ToolOutput; depth?: number; scope: string; input?: unknown }) {
  const kind = kindOf(output)
  const { label, Body } = bodyOf(kind)
  return (
    <div data-card-kind={kind} role="group" aria-label={label} className="tool-output">
      {depth >= MAX_NESTING ? <p>{TOO_DEEP}</p> : <Body value={(output as Record<string, unknown>)[kind] as never} depth={depth} scope={scope} input={input} />}
    </div>
  )
})

/** What a value no body is known for reads as: its text, else its JSON as a tree. */
export function FallbackBody({ value }: { value: unknown }) {
  if (typeof value === "string") return <Text text={value} />
  const text = typeof value === "object" && value !== null && "text" in value ? value.text : undefined
  return typeof text === "string" ? <Text text={text} /> : <JsonTree value={value} />
}
