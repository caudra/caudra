import { useEffect, useMemo, useState } from "react"
import { CircleAlertIcon, InfoIcon, LightbulbIcon, TriangleAlertIcon } from "lucide-react"
import { activeTab, worktreeKey, type WorktreeRef } from "@/center/model"
import { Input } from "@/components/ui/input"
import { useApp } from "@/store"
import { pathDiagnostics } from "@/store/intel"
import { useOpenInTab } from "@/workbench/open"
import { DEFAULT_FILTER, SEVERITIES, filterProblems, intelStatus, problemCounts, problems, type ProblemFilter } from "./problems"
import { ResultList } from "./result-list"
import { useFileInfo } from "./file-info"

const ANNOUNCE_MS = 700
const ICONS = { error: CircleAlertIcon, warning: TriangleAlertIcon, information: InfoIcon, hint: LightbulbIcon }

export default function ProblemsDrawer({ worktree, revealed }: { worktree: WorktreeRef; revealed: () => void }) {
  const key = worktreeKey(worktree)
  const status = useApp(state => intelStatus(state.intel[key], state.intelPreferences.enabled))
  const complete = useApp(state => state.intel[key]?.status?.complete)
  const truncated = useApp(state => Object.values(state.intel[key]?.diagnostics ?? {}).some(reports => reports.disk?.truncated || reports.overlay?.truncated))
  const all = useApp(state => problems(state.intel[key]))
  const counts = useApp(state => problemCounts(state.intel[key]))
  const center = useApp(state => state.center)
  const tab = center.tabs[activeTab(center)]
  const active = tab?.kind === "file" && worktreeKey(tab) === key ? tab.path : null
  const report = useApp(state => active ? pathDiagnostics(state.intel[key], active) : undefined)
  const unavailable = useApp(state => active && Object.hasOwn(state.intel[key]?.unavailable ?? {}, active) ? state.intel[key].unavailable[active] : undefined)
  const info = useFileInfo(key, active)
  const [filter, setFilter] = useState(DEFAULT_FILTER)
  const openPaths = useMemo(() => new Set(Object.values(center.tabs).flatMap(tab => tab.kind === "file" && worktreeKey(tab) === key ? [tab.path] : [])), [center.tabs, key])
  const filtered = useMemo(() => filterProblems(all, filter, active, openPaths), [all, filter, active, openPaths])
  const open = useOpenInTab()
  const [announcement, setAnnouncement] = useState("")
  useEffect(() => { const timer = setTimeout(() => setAnnouncement(`${filtered.length} problems shown, ${all.length} total`), ANNOUNCE_MS); return () => clearTimeout(timer) }, [filtered.length, all.length])
  const update = (change: Partial<ProblemFilter>) => setFilter(previous => ({ ...previous, ...change }))
  const pending = filter.scope === "active" && active && !report && !info?.indexed
  const empty = status !== "Ready" ? status === "Unsupported" ? "Unsupported language" : status : filter.scope === "active" && unavailable ? unavailable : filter.scope === "active" && info?.supported === false ? "Unsupported language" : pending ? "Not indexed yet" : all.length ? "No problems match these filters" : "No problems"
  const items = useMemo(() => filtered.map(({ path, diagnostic }, index) => ({
    id: `${path}:${index}`, path, label: `${SEVERITIES[diagnostic.severity]} · Syntax: ${diagnostic.message}`, detail: `Line ${diagnostic.range.start.line + 1}, column ${diagnostic.range.start.character + 1}`,
    reveal: () => { open.file(worktree, path, { line: diagnostic.range.start.line + 1, column: diagnostic.range.start.character + 1, keep: true, side: false }); revealed() },
  })), [filtered, open, worktree, revealed])
  return <>
    <div className="flex shrink-0 flex-wrap items-center gap-2 border-b p-2">
      <Input aria-label="Filter problem text" placeholder="Filter messages" value={filter.text} onChange={event => update({ text: event.target.value })} className="h-9 w-40 pointer-coarse:h-11" />
      <Input aria-label="Filter problem paths" placeholder="Filter paths" value={filter.path} onChange={event => update({ path: event.target.value })} className="h-9 w-40 pointer-coarse:h-11" />
      <select aria-label="Problem scope" value={filter.scope} onChange={event => update({ scope: event.target.value as ProblemFilter["scope"] })} className="h-9 rounded border bg-background px-2 text-xs pointer-coarse:h-11">
        <option value="active">Active file</option><option value="open">Open files</option><option value="worktree">Worktree</option>
      </select>
      {(Object.keys(SEVERITIES) as (keyof typeof SEVERITIES)[]).map(severity => {
        const Icon = ICONS[severity]
        return <button key={severity} className="wb-action flex items-center gap-1 text-xs aria-pressed:bg-accent" aria-pressed={filter.severities.includes(severity)} onClick={() => update({ severities: filter.severities.includes(severity) ? filter.severities.filter(value => value !== severity) : [...filter.severities, severity] })}><Icon aria-hidden className="size-4" />{SEVERITIES[severity]} ({counts[severity]})</button>
      })}
    </div>
    <p className="px-3 py-1 text-xs text-muted-foreground">{filtered.length} problems · {complete ? "Indexed worktree" : "Partial index"}{truncated ? " · Diagnostics truncated" : ""}</p>
    <span className="sr-only" role="status" aria-live="polite">{announcement}</span>
    {filtered.length ? <ResultList label="Problems" items={items} /> : <p className="p-4 text-sm text-muted-foreground">{empty}</p>}
  </>
}
