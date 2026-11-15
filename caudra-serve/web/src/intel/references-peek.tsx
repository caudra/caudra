import { useEffect, useMemo, useState } from "react"
import { ChevronDownIcon, ChevronUpIcon } from "lucide-react"
import { worktreeKey } from "@/center/model"
import { Button } from "@/components/ui/button"
import { useApp } from "@/store"
import type { IntelPanel } from "@/store/intel"
import { useHostedWorkbench } from "@/workbench/editors"
import { useOpenInTab } from "@/workbench/open"
import { exactnessLabel } from "./completion"
import { comparePosition, groupByPath } from "./problems"
import { ResultList } from "./result-list"
import { intelRuntime } from "./runtime"
import type { Location } from "./schema"

const PREVIEW_BYTES = 256 * 1024
const PREVIEW_FILES = 64
const PREVIEW_WORKERS = 4

export default function ReferencesPeek({ request, revealed }: { request: Extract<IntelPanel, { kind: "references" }>; revealed: () => void }) {
  const key = worktreeKey(request.worktree)
  const state = useApp(state => state.intel[key])
  const hosted = useHostedWorkbench(key)
  const open = useOpenInTab()
  const [answer, setAnswer] = useState<{ items: Location[]; truncated: boolean } | null>(null)
  const [loading, setLoading] = useState(true)
  const [previews, setPreviews] = useState<Record<string, string[]>>({})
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
  useEffect(() => {
    const cancel = new AbortController()
    setPreviews({})
    const paths = [...new Set(answer?.items.map(item => item.path))].slice(0, PREVIEW_FILES)
    let index = 0
    const load = async () => {
      while (index < paths.length && !cancel.signal.aborted) {
        const path = paths[index++]
        if (!hosted || Object.hasOwn(hosted.workbench.documents, path)) continue
        try {
          const read = await hosted.client.read(path, { range: `bytes=0-${PREVIEW_BYTES - 1}`, signal: cancel.signal })
          if (!cancel.signal.aborted && read.status !== 304 && !read.binary) {
            const lines = new TextDecoder().decode(read.bytes).split(/\r?\n/)
            setPreviews(previous => ({ ...previous, [path]: lines }))
          }
        } catch { /* A preview is optional; the location can still be opened. */ }
      }
    }
    for (let worker = 0; worker < PREVIEW_WORKERS; worker++) void load()
    return () => cancel.abort()
  }, [answer, hosted?.client])
  const items = answer?.items ?? []
  const draftLines = useMemo(() => Object.fromEntries([...new Set(answer?.items.map(item => item.path))].flatMap(path => {
    const document = hosted && Object.hasOwn(hosted.workbench.documents, path) ? hosted.workbench.documents[path] : undefined
    return document ? [[path, document.draft.split(/\r?\n/)]] : []
  })), [answer, hosted?.workbench.documents])
  const reveal = (item: Location) => { open.file(request.worktree, item.path, { line: item.range.start.line + 1, column: item.range.start.character + 1, keep: true, side: false }); revealed() }
  const step = (direction: number) => { const index = selected < 0 ? direction > 0 ? 0 : items.length - 1 : (selected + direction + items.length) % items.length; setSelected(index); if (items[index]) reveal(items[index]) }
  return <>
    <div className="flex shrink-0 items-center gap-2 border-b py-1 pr-1 pl-3 text-xs">
      <span className="min-w-0 flex-1 truncate text-muted-foreground"><span className="text-foreground tabular-nums">{items.length}{answer?.truncated ? "+" : ""} references</span> · Name-based results may miss or misidentify references</span>
      <Button variant="ghost" size="icon-xs" className="rounded-sm" aria-label="Previous reference" title="Previous reference" disabled={!items.length} onClick={() => step(-1)}><ChevronUpIcon /></Button>
      <Button variant="ghost" size="icon-xs" className="rounded-sm" aria-label="Next reference" title="Next reference" disabled={!items.length} onClick={() => step(1)}><ChevronDownIcon /></Button>
    </div>
    {items.length ? <ResultList label="References" items={items.map((item, index) => {
      const line = (Object.hasOwn(draftLines, item.path) ? draftLines[item.path] : previews[item.path])?.[item.range.start.line]
      return { id: `${item.path}:${index}`, path: item.path,
        label: line?.trim() ? <span className="font-mono">{line.trim()}</span> : <span className="text-muted-foreground italic">Preview unavailable</span>,
        detail: `Ln ${item.range.start.line + 1}, Col ${item.range.start.character + 1} · ${exactnessLabel(item.exactness) || "Exact"}`, reveal: () => { setSelected(index); reveal(item) } }
    })} /> : <p className="flex flex-1 items-center justify-center p-4 text-sm text-muted-foreground">{loading ? "Finding references…" : answer ? "No references found" : "References unavailable"}</p>}
  </>
}
