import { useContext, useMemo } from "react"

import { CallDecisionContext } from "#web/chat/tools/decisions"
import { jsonTree, printedPieces } from "@/chat/json-tree"
import { CodeBlock } from "#web/chat/code-block"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { Caption, Entries, Text, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"
import { NestedCalls } from "#web/chat/tools/bodies/nested"
import { PRINTED, RETURNED, rowRunner, SNIPPET_LANGUAGE, snippetCalls, snippetEnding, snippetSource } from "@/chat/tools/nested"

/** A value the snippet returned: a tree where it reads as JSON, its text otherwise. */
function Returned({ text }: { text: string }) {
  const value = useMemo(() => jsonTree(text), [text])
  return value === null ? <Text text={text} /> : <JsonTree value={value} source={text} />
}

/** A snippet: its source, the host calls it made as rows of their own, what
 * it printed, what it returned, and how it ended where it did not end well. */
export function CodeBody({ value, depth, scope, runner, input }: BodyProps<OutputOf<"Code">>) {
  const item = useContext(CallDecisionContext)
  const id = item?.id
  const decisions = item?.decisions
  const calls = useMemo(() => snippetCalls(value.calls, runner ?? rowRunner(id), decisions), [value.calls, runner, id, decisions])
  const prints = useMemo(() => printedPieces(value.stdout ?? ""), [value.stdout])
  const source = value.code || snippetSource(input)
  const outcome = snippetEnding(value.outcome)
  return (
    <>
      {source && <CodeBlock text={source} language={SNIPPET_LANGUAGE} />}
      {calls.length > 0 && <NestedCalls calls={calls} depth={depth} scope={scope} />}
      {value.stdout && (
        <>
          <Caption>{PRINTED}</Caption>
          <Entries entries={prints}>
            {(piece, index) =>
              piece.value === null ? (
                <Text key={index} text={piece.text} />
              ) : (
                <JsonTree key={index} value={piece.value} source={piece.text} />
              )
            }
          </Entries>
        </>
      )}
      {value.result && (
        <>
          <Caption>{RETURNED}</Caption>
          <Returned text={value.result} />
        </>
      )}
      {outcome && <p className="text-destructive" data-outcome={value.outcome.status}>{outcome}</p>}
      {value.state_note && <p className="text-muted-foreground">{value.state_note}</p>}
    </>
  )
}
