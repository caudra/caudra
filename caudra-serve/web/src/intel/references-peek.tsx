import { useEffect, useMemo, useState } from "react"
import { ChevronDownIcon, ChevronUpIcon } from "lucide-react"
import { worktreeKey } from "@/center/model"
import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"
import type { IntelPanel } from "@/store/intel"
import { useOpenInTab } from "#web/workbench/open"
import { exactnessLabel } from "./completion"
import { comparePosition, groupByPath } from "./problems"
import { ResultList } from "./result-list"
import { intelRuntime } from "./runtime"
import type { Location } from "@/intel/schema"
import { useSourceLines } from "./source-lines"

export default function ReferencesPeek({ request, revealed }: { request: Extract<IntelPanel, { kind: "references" }>; revealed: () => void }) {
  const key = worktreeKey(request.worktree)
  const state = useApp(state => state.intel[key])
  const open = useOpenInTab()
  const [answer, setAnswer] = useState<{ items: Location[]; truncated: boolean } | null>(null)
  const [loading, setLoading] = useState(true)
  const [selected, setSelected] = useState(-1)
  useEffect(() => {
    const cancel = new AbortController()
    setAnswer(null); setLoading(true); setSelected(-1)
    void intelRuntime(key)?.query("references", { path: request.path, ...request.position, includeDeclaration: false }, { signal: cancel.signal, channel: "references-peek" }).then(reply => {
      if (cancel.signal.aborted) return
      setLoading(false)
      if (reply?.kind === "references") setAnswer({ items: groupByPath(reply.result).flatMap(group => group.items.sort((a, b) => comparePosition(a.range.start, b.range.start))), truncated: reply.truncated })
    })
    if (!intelRuntime(key)) setLoading(false)
    return () => cancel.abort()
  }, [key, request, state?.epoch, state?.status?.generation, state?.overlays[request.path]])
  const wanted = useMemo(() => new Map(answer?.items.map(item => [item.path, answer])), [answer])
  const lines = useSourceLines(key, wanted)
  const items = answer?.items ?? []
  const reveal = (item: Location) => { open.file(request.worktree, item.path, { line: item.range.start.line + 1, column: item.range.start.character + 1, keep: true, side: false }); revealed() }
  const step = (direction: number) => { const index = selected < 0 ? direction > 0 ? 0 : items.length - 1 : (selected + direction + items.length) % items.length; setSelected(index); if (items[index]) reveal(items[index]) }
  return <>
    <div className="flex shrink-0 items-center gap-2 border-b py-1 pr-1 pl-3 text-xs">
      <span className="min-w-0 flex-1 truncate text-muted-foreground"><span className="text-foreground tabular-nums">{items.length}{answer?.truncated ? "+" : ""} references</span> · Name-based results may miss or misidentify references</span>
      <Button variant="ghost" size="icon-xs" className="rounded-sm" aria-label="Previous reference" title="Previous reference" disabled={!items.length} onClick={() => step(-1)}><ChevronUpIcon /></Button>
      <Button variant="ghost" size="icon-xs" className="rounded-sm" aria-label="Next reference" title="Next reference" disabled={!items.length} onClick={() => step(1)}><ChevronDownIcon /></Button>
    </div>
    {items.length ? <ResultList label="References" items={items.map((item, index) => {
      const line = (Object.hasOwn(lines, item.path) ? lines[item.path] : undefined)?.[item.range.start.line]
      return { id: `${item.path}:${index}`, path: item.path,
        label: line?.trim() ? <span className="font-mono">{line.trim()}</span> : <span className="text-muted-foreground italic">Preview unavailable</span>,
        detail: `Ln ${item.range.start.line + 1}, Col ${item.range.start.character + 1} · ${exactnessLabel(item.exactness) || "Exact"}`, reveal: () => { setSelected(index); reveal(item) } }
    })} /> : <p className="flex flex-1 items-center justify-center p-4 text-sm text-muted-foreground">{loading ? "Finding references…" : answer ? "No references found" : "References unavailable"}</p>}
  </>
}
