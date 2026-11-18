import { worktreeKey, type TabId, type WorktreeTab } from "@/center/model"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useApp } from "@/store"
import { useOpenInTab } from "#web/workbench/open"
import { enclosingSymbols } from "./symbols"
import { useSymbols } from "./use-symbols"

export default function Breadcrumbs({ id, tab, shown }: { id: TabId; tab: Extract<WorktreeTab, { kind: "file" }>; shown: boolean }) {
  const phone = usePhoneLayout()
  const { symbols } = useSymbols(worktreeKey(tab), shown && !phone ? tab.path : null)
  const cursor = useApp(state => state.intelCursors[id])
  const open = useOpenInTab(id)
  if (phone) return null
  const chain = cursor ? enclosingSymbols(symbols, cursor) : []
  return <nav aria-label="Editor breadcrumbs" className="flex h-7 shrink-0 items-center gap-1 overflow-hidden border-b px-3 text-xs text-muted-foreground">
    <span className="truncate" title={tab.path}>{tab.path.split("/").join(" / ")}</span>
    {chain.map((symbol, index) => <button key={index} className="shrink-0 hover:text-foreground" onClick={() => open.file(tab, tab.path, { line: symbol.selectionRange.start.line + 1, column: symbol.selectionRange.start.character + 1, keep: true, side: false })}> / {symbol.name}</button>)}
  </nav>
}
