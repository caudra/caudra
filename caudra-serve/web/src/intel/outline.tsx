import { useEffect, useRef, useState } from "react"
import { activeTab, worktreeKey, type WorktreeRef } from "@/center/model"
import { Input } from "#web/components/ui/input"
import { useApp } from "@/store"
import { useOpenInTab } from "#web/workbench/open"
import { useFileInfo } from "./file-info"
import { intelStatus } from "./problems"
import { enclosingSymbols, flattenSymbols } from "./symbols"
import { useSymbols } from "./use-symbols"

export default function Outline({ worktree }: { worktree: WorktreeRef }) {
  const key = worktreeKey(worktree)
  const tab = useApp(state => state.center.tabs[activeTab(state.center)])
  const id = useApp(state => activeTab(state.center))
  const cursor = useApp(state => state.intelCursors[id])
  const state = useApp(state => state.intel[key])
  const enabled = useApp(state => state.intelPreferences.enabled)
  const path = tab?.kind === "file" && worktreeKey(tab) === key ? tab.path : null
  const info = useFileInfo(key, path)
  const { symbols, loading, truncated } = useSymbols(key, path)
  const [filter, setFilter] = useState("")
  const open = useOpenInTab()
  const list = useRef<HTMLDivElement>(null)
  const enclosing = cursor ? enclosingSymbols(symbols, cursor).at(-1) : undefined
  useEffect(() => { list.current?.querySelector('[aria-current="true"]')?.scrollIntoView({ block: "nearest" }) }, [enclosing])
  const rows = flattenSymbols(symbols).filter(({ symbol }) => symbol.name.toLowerCase().includes(filter.toLowerCase()))
  const status = intelStatus(state, enabled)
  return <div className="flex min-h-0 flex-1 flex-col" aria-label="Document outline">
    <Input aria-label="Filter outline" placeholder="Filter symbols" className="m-2 h-9 w-auto shrink-0 pointer-coarse:h-11" value={filter} onChange={event => setFilter(event.target.value)} />
    <div ref={list} className="min-h-0 overflow-auto">
      {rows.map(({ symbol, depth }, index) => <button key={index} aria-label={`${symbol.name} ${symbol.kind}`} aria-current={symbol === enclosing ? "true" : undefined} className="block min-h-8 w-full truncate py-1 pr-2 text-left text-xs hover:bg-accent aria-current:bg-accent pointer-coarse:min-h-11" style={{ paddingLeft: 12 + depth * 12 }} title={symbol.detail} onClick={() => { if (path) open.file(worktree, path, { line: symbol.selectionRange.start.line + 1, column: symbol.selectionRange.start.character + 1, keep: true, side: false }) }}>{symbol.name}<span className="pl-2 text-muted-foreground">{symbol.kind}</span></button>)}
      {!rows.length && <p className="p-3 text-xs text-muted-foreground">{!path ? "Open a file to see its outline" : status !== "Ready" ? status : info?.supported === false ? "Unsupported language" : loading ? "Loading symbols…" : info?.indexed === false ? "Not indexed yet" : "No symbols"}</p>}
      {truncated && <p className="p-2 text-xs text-muted-foreground">Outline truncated</p>}
    </div>
  </div>
}
