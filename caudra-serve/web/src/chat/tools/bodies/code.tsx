import { useContext, useMemo } from "react"

import { CallDecisionContext } from "#web/chat/tools/decisions"
import { jsonTree, printedPieces } from "@/chat/json-tree"
import { CodeBlock } from "#web/chat/code-block"
import { DrawingDrafts } from "#web/chat/tools/bodies/drawing-drafts"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { Caption, Entries, Text, Unstarted, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"
import { NestedCalls } from "#web/chat/tools/bodies/nested"
import { SheetDrafts } from "#web/chat/tools/bodies/sheet-drafts"
import { PRINTED, RETURNED, rowRunner, SNIPPET_LANGUAGE, snippetCalls, snippetEnding, snippetSource, snippetUnobserved } from "@/chat/tools/nested"

/** A value the snippet returned: a tree where it reads as JSON, its text otherwise. */
function Returned({ text }: { text: string }) {
  const value = useMemo(() => jsonTree(text), [text])
  return value === null ? <Text text={text} /> : <JsonTree value={value} source={text} />
}

/** A snippet: its source, the sheet writes and drawing elements it drafts until it starts, the host
 * calls it made as rows of their own, what it printed, what it returned, and
 * how it ended where it did not end well. */
export function CodeBody({ value, depth, scope, runner, input }: BodyProps<OutputOf<"Code">>) {
  const item = useContext(CallDecisionContext)
  const calls = useMemo(() => snippetCalls(value.calls, runner ?? rowRunner(item), item?.decisions), [value.calls, runner, item])
  const prints = useMemo(() => printedPieces(value.stdout ?? ""), [value.stdout])
  const source = value.code || snippetSource(input)
  const outcome = snippetEnding(value.outcome)
  const unobserved = snippetUnobserved(value.unobserved)
  const unstarted = useContext(Unstarted)
  return (
    <>
      {source && <CodeBlock text={source} language={SNIPPET_LANGUAGE} />}
      {source && unstarted && <SheetDrafts source={source} />}
      {source && unstarted && <DrawingDrafts source={source} />}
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
      {unobserved && <p className="text-amber-600 dark:text-amber-400" data-unobserved>{unobserved}</p>}
      {value.state_note && <p className="text-muted-foreground">{value.state_note}</p>}
    </>
  )
}
