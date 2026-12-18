import { ChevronRightIcon } from "lucide-react"
import { useContext, useMemo, useState } from "react"

import { CallDecisionContext } from "#web/chat/tools/decisions"
import { jsonTree, printedPieces, type Container } from "@/chat/json-tree"
import { SnippetBlock } from "#web/chat/command-block"
import { DrawingDrafts } from "#web/chat/tools/bodies/drawing-drafts"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { Caption, Entries, Text, Unstarted, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"
import { NestedCalls } from "#web/chat/tools/bodies/nested"
import { SheetDrafts } from "#web/chat/tools/bodies/sheet-drafts"
import { PRINTED, RETURNED, rowRunner, snippetCalls, snippetEnding, snippetSource, snippetUnobserved } from "@/chat/tools/nested"

const PREVIEW_KEYS = 3
const KEY_LENGTH = 32

function JsonResult({ value, source, label }: { value: Container; source: string; label: string }) {
  const [mode, setMode] = useState<"closed" | "preview" | "tools">("closed")
  const open = mode !== "closed"
  const { count, noun, preview } = useMemo(() => {
    if (Array.isArray(value)) return { count: value.length, noun: "item" }
    const keys = Object.keys(value)
    const names = keys.slice(0, PREVIEW_KEYS).map(key => key.length > KEY_LENGTH ? `${key.slice(0, KEY_LENGTH)}…` : key)
    return { count: keys.length, noun: "key", preview: names.join(", ") + (keys.length > PREVIEW_KEYS ? "…" : "") }
  }, [value])
  return (
    <div className="min-w-0">
      <div className="flex items-center gap-2 text-xs text-muted-foreground">
        <button type="button" aria-expanded={open} onClick={() => setMode(open ? "closed" : "preview")}
          className="flex min-h-7 min-w-0 flex-1 items-center gap-1.5 text-left hover:text-foreground">
          <ChevronRightIcon className={`size-3.5 shrink-0 ${open ? "rotate-90" : ""}`} />
          <span className="shrink-0 font-medium">{label}</span>
          <span className="shrink-0">{count} {noun}{count === 1 ? "" : "s"}</span>
          {preview && <span className="truncate font-mono">{preview}</span>}
        </button>
        {open && <button type="button" className="min-h-7 px-1 hover:text-foreground" aria-expanded={mode === "tools"}
          onClick={() => setMode(mode === "tools" ? "preview" : "tools")}>Tools</button>}
      </div>
      {mode !== "closed" && <JsonTree value={value} source={source} mode={mode} />}
    </div>
  )
}

function Returned({ text }: { text: string }) {
  const value = useMemo(() => jsonTree(text), [text])
  return value === null ? <><Caption>{RETURNED}</Caption><Text text={text} /></> : <JsonResult value={value} source={text} label={RETURNED} />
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
      {source && <SnippetBlock source={source} />}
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
                <JsonResult key={index} value={piece.value} source={piece.text} label="JSON" />
              )
            }
          </Entries>
        </>
      )}
      {value.result && <Returned text={value.result} />}
      {outcome && <p className="text-destructive" data-outcome={value.outcome.status}>{outcome}</p>}
      {unobserved && <p className="text-amber-600 dark:text-amber-400" data-unobserved>{unobserved}</p>}
      {value.state_note && <p className="text-muted-foreground">{value.state_note}</p>}
    </>
  )
}
