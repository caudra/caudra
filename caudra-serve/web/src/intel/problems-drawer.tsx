import { useEffect, useMemo, useState } from "react"
import { CircleAlertIcon, CircleCheckIcon, FileSearchIcon, InfoIcon, LightbulbIcon, SearchIcon, TriangleAlertIcon } from "lucide-react"
import { activeTab, worktreeKey, type WorktreeRef } from "@/center/model"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { useApp } from "@/store"
import { pathDiagnostics } from "@/store/intel"
import { useOpenInTab } from "@/workbench/open"
import { DEFAULT_FILTER, SEVERITIES, filterProblems, intelStatus, problemCounts, problems, type ProblemFilter } from "./problems"
import { ResultList } from "./result-list"
import { useFileInfo } from "./file-info"

const ANNOUNCE_MS = 700
const ICONS = { error: CircleAlertIcon, warning: TriangleAlertIcon, information: InfoIcon, hint: LightbulbIcon }
const TONES = { error: "text-destructive", warning: "text-amber-600 dark:text-amber-400", information: "text-sky-600 dark:text-sky-400", hint: "text-muted-foreground" }
const FIELD = "h-7 pl-7 text-xs md:text-xs pointer-coarse:h-11"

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
  const items = useMemo(() => filtered.map(({ path, diagnostic }, index) => {
    const Icon = ICONS[diagnostic.severity]
    const { line, character } = diagnostic.range.start
    return {
      id: `${path}:${index}`, path,
      icon: <Icon aria-hidden className={`size-3.5 shrink-0 ${TONES[diagnostic.severity]}`} />,
      label: <><span className="sr-only">{SEVERITIES[diagnostic.severity]}: </span>{diagnostic.message}</>,
      detail: <><span className="mr-2">Syntax</span>Ln {line + 1}, Col {character + 1}</>,
      reveal: () => { open.file(worktree, path, { line: line + 1, column: character + 1, keep: true, side: false }); revealed() },
    }
  }), [filtered, open, worktree, revealed])
  return <>
    <div className="flex shrink-0 flex-wrap items-center gap-1.5 border-b px-2 py-1.5">
      <label className="relative">
        <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-muted-foreground" />
        <Input aria-label="Filter problem text" placeholder="Filter messages" value={filter.text} onChange={event => update({ text: event.target.value })} className={`${FIELD} w-44`} />
      </label>
      <label className="relative">
        <FileSearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-muted-foreground" />
        <Input aria-label="Filter problem paths" placeholder="Filter paths" value={filter.path} onChange={event => update({ path: event.target.value })} className={`${FIELD} w-36`} />
      </label>
      <select aria-label="Problem scope" value={filter.scope} onChange={event => update({ scope: event.target.value as ProblemFilter["scope"] })} className="h-7 rounded-md border border-input bg-transparent px-2 text-xs shadow-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50 pointer-coarse:h-11">
        <option value="active">Active file</option><option value="open">Open files</option><option value="worktree">Worktree</option>
      </select>
      <div role="group" aria-label="Severities" className="flex items-center gap-0.5">
        {(Object.keys(SEVERITIES) as (keyof typeof SEVERITIES)[]).map(severity => {
          const Icon = ICONS[severity]
          const shown = filter.severities.includes(severity)
          return <Button key={severity} variant="ghost" size="xs" className="rounded-sm font-normal tabular-nums aria-pressed:bg-accent aria-[pressed=false]:opacity-50 pointer-coarse:h-11" aria-pressed={shown} aria-label={`${SEVERITIES[severity]} (${counts[severity]})`} title={`${shown ? "Hide" : "Show"} ${SEVERITIES[severity].toLowerCase()}s`}
            onClick={() => update({ severities: shown ? filter.severities.filter(value => value !== severity) : [...filter.severities, severity] })}>
            <Icon aria-hidden className={`size-3.5 ${TONES[severity]}`} />{counts[severity]}
          </Button>
        })}
      </div>
      <p className="ml-auto px-1 text-xs text-muted-foreground tabular-nums">
        {filtered.length === all.length ? `${all.length} problems` : `${filtered.length} of ${all.length} problems`}
        {complete ? "" : " · Partial index"}{truncated ? " · Diagnostics truncated" : ""}
      </p>
    </div>
    <span className="sr-only" role="status" aria-live="polite">{announcement}</span>
    {filtered.length ? <ResultList label="Problems" items={items} />
      : <div className="flex flex-1 flex-col items-center justify-center gap-2 p-4 text-sm text-muted-foreground">
        {empty === "No problems" && <CircleCheckIcon aria-hidden className="size-5 text-emerald-600 dark:text-emerald-400" />}
        <p>{empty}</p>
      </div>}
  </>
}
