import { useEffect, useMemo, useState } from "react"
import { cn } from "cn"
import { RefreshCwIcon, SearchXIcon, TriangleAlertIcon } from "lucide-react"
import type { CenterTab } from "@/center/model"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"
import { relativeTime } from "#web/workbench/source-control/graph/format"
import { IntegrationFailure, RetryButton } from "../parts"
import { normalizeHost, sameHost } from "@/integrations/connection"
import { useIntegrations } from "../use-integrations"
import { labelColors } from "./extras-model"
import { useOpenChangeRequest } from "./open"
import { RowQuickActions, useCloseSweep } from "./quick-actions"
import { collectRepositories, DEFAULT_SEARCH_PREFERENCES, groupRows, readSearchPreferences, scopedRepositories, scopeSchema, searchNoun, SEARCH_PREFERENCES, splitRepositories, type Scope, type SearchPreferences } from "./search-model"
import { parseSearch } from "./search-query"
import { SearchToolbar } from "./search-toolbar"
import { useRequestSearch } from "./use-search"
import { RequestPills, stateIcon } from "./summary"
import { requestKey } from "./sweep-model"

export const REFRESH = "Refresh"
export const CLEAR_SEARCH = "Clear search"
const SEARCH_DEBOUNCE_MS = 250
function storedPreferences() {
  try { return readSearchPreferences(localStorage.getItem(SEARCH_PREFERENCES)) } catch { return DEFAULT_SEARCH_PREFERENCES }
}

export default function PullRequestsTab({ tab, shown = true }: { tab: Extract<CenterTab, { kind: "pull-requests" }>; shown?: boolean }) {
  const catalog = useIntegrations()
  const projects = useApp(state => state.projectTree)
  const nodes = useApp(state => state.nodeProjects)
  const repositories = useMemo(() => catalog.data ? collectRepositories([...(projects ?? []), ...Object.values(nodes).flat()], catalog.data) : [], [projects, nodes, catalog.data])
  const [scope, setScope] = useState<Scope>(() => ({ ...(tab.host ? { host: normalizeHost(tab.host) } : {}), ...(tab.repo ? { repo: tab.repo } : {}) }))
  const repos = useMemo(() => scopedRepositories(repositories, scope), [repositories, scope])
  const batches = useMemo(() => splitRepositories(repos), [repos])
  const [preferences, setPreferences] = useState<SearchPreferences>(storedPreferences)
  const [text, setText] = useState("")
  const [debounced, setDebounced] = useState("")
  useEffect(() => { const timer = setTimeout(() => setDebounced(text), SEARCH_DEBOUNCE_MS); return () => clearTimeout(timer) }, [text])
  useEffect(() => { try { localStorage.setItem(SEARCH_PREFERENCES, JSON.stringify(preferences)) } catch {} }, [preferences])
  const parsed = parseSearch(debounced)
  const inputError = parseSearch(text).error
  const query = { ...parsed.filters, involvement: preferences.involvement, state: preferences.state }
  const search = useRequestSearch(batches, query, shown, !parsed.error && !inputError)
  const noun = searchNoun(repos)
  const open = useOpenChangeRequest()
  const rows = search.rows.filter(row => repos.some(repo => sameHost(repo.host, row.host) && repo.repo === row.repo))
  const quick = rows.flatMap(row => {
    const repo = repos.find(repo => sameHost(repo.host, row.host) && repo.repo === row.repo)
    return repo ? [{ ref: { host: row.host, repo: row.repo, number: row.number }, request: row, capabilities: repo.descriptor.capabilities }] : []
  })
  const sweep = useCloseSweep(quick, search.refresh, search.patch)
  const groups = groupRows(rows, repos, preferences.sort)
  const clear = () => { setText(""); setDebounced(""); setPreferences(DEFAULT_SEARCH_PREFERENCES) }
  const loading = search.busy || (!catalog.data && !catalog.error) || (projects === null && !Object.keys(nodes).length)
  const refresh = () => { if (!catalog.data || catalog.error) void catalog.refresh(); search.refresh() }
  return <section aria-label={`${noun.charAt(0).toUpperCase()}${noun.slice(1)}s`} className="min-h-0 flex-1 space-y-4 overflow-auto p-4 text-sm [--sticky-inset:-1rem]">
    <header className="flex flex-wrap items-center justify-between gap-2">
      <h1 className="text-xl font-semibold">{noun.charAt(0).toUpperCase() + noun.slice(1)}s</h1>
      <div className="flex min-w-0 items-center gap-1"><select aria-label="Repository scope" className="h-8 min-w-0 max-w-full rounded-md border bg-background px-2 pointer-coarse:min-h-11" value={JSON.stringify(scope)} onChange={event => setScope(scopeSchema.parse(JSON.parse(event.target.value)))}>
        <option value="{}">All projects</option>
        {[...new Set(repositories.map(repo => repo.host))].map(host => <optgroup key={host} label={host}><option value={JSON.stringify({ host })}>{host}</option>{repositories.filter(repo => sameHost(repo.host, host)).map(repo => <option key={repo.repo} value={JSON.stringify({ host, repo: repo.repo })}>{repo.repo}</option>)}</optgroup>)}
      </select><Button variant="ghost" size="icon-sm" className="shrink-0 pointer-coarse:size-11" aria-label={REFRESH} title={REFRESH} disabled={search.busy} onClick={refresh}><RefreshCwIcon className={cn(search.busy && "animate-spin motion-reduce:animate-none")} /></Button></div>
    </header>
    <SearchToolbar text={text} setText={(value, immediate) => { setText(value); if (immediate) setDebounced(value) }} submit={() => setDebounced(text)} noun={noun} preferences={preferences} setPreferences={setPreferences} rows={search.rows} />
    {inputError && <Notice tone="danger" role="alert">{inputError}</Notice>}
    {catalog.error && <IntegrationFailure error={catalog.error} onRetry={refresh} />}
    {search.failures.map((error, index) => <Notice tone="danger" role="alert" key={index} action={<RetryButton onRetry={search.refresh} disabled={search.busy} />}>{error}{search.rows.length > 0 ? ` Showing the last ${noun}s loaded.` : ""}</Notice>)}
    {search.errors.length > 0 && <Notice tone="warning" action={<RetryButton onRetry={search.refresh} disabled={search.busy} />}><details><summary className="cursor-pointer pointer-coarse:min-h-11">{search.errors.length} {search.errors.length === 1 ? "repository could" : "repositories could"} not be read</summary><ul className="mt-1 space-y-0.5">{search.errors.map(error => <li key={`${error.host}/${error.repo}`}>{error.host}/{error.repo}: {error.message}</li>)}</ul></details></Notice>}
    {loading && <div role="status" aria-label={`Loading ${noun}s…`} className="space-y-2"><p className="text-muted-foreground">Loading {noun}s…</p>{!rows.length && [0, 1, 2].map(index => <div key={index} className="h-16 animate-pulse rounded-xl bg-muted motion-reduce:animate-none" />)}</div>}
    {catalog.data && !loading && !rows.length && !inputError && <EmptyState compact icon={SearchXIcon} action={<Button variant="link" size="xs" className="h-auto p-0 pointer-coarse:min-h-11" onClick={clear}>{CLEAR_SEARCH}</Button>}>{!repos.length ? "No repositories on connected hosts in this scope." : search.failures.length || search.errors.length ? `No ${noun}s loaded.` : `No ${noun}s match this search.`}</EmptyState>}
    {sweep.selected && <p role="status">{sweep.selected.length} selected to close. Release to close them. Escape cancels.</p>}
    {groups.map(group => <section key={group.name} className="space-y-2">
      <Sticky className="-mx-4 -mt-1 mb-1 px-4 py-1"><h2 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">{group.name}</h2></Sticky>
      <ul className="space-y-2">{group.rows.map(row => {
        const key = requestKey(row)
        const item = quick.find(item => requestKey(item.ref) === key)!
        return <ListCard key={key} data-close-key={key} onPointerEnter={() => sweep.enter(key)} className={cn(sweep.selected?.includes(key) && "bg-destructive/10 ring-1 ring-destructive")}
          icon={stateIcon(row)}
          title={`${item.capabilities.change_request_sigil ?? "#"}${row.number} ${row.title}`}
          onOpen={() => open(item.ref)}
          pills={<>{row.state === "open" && row.mergeable === "conflicted" && <StatusPill size="sm" tone="warn" icon={TriangleAlertIcon} label="Conflicting" />}<RequestPills request={row} open={false} /></>}
          meta={<><span className="font-mono"><span className="text-(--git-added)">+{row.additions ?? "?"}</span> <span className="text-destructive">−{row.deletions ?? "?"}</span></span><span aria-hidden>·</span><span>{row.author?.login ?? "Unknown author"}</span>{repos.length > 1 && <><span aria-hidden>·</span><span>{row.host}/{row.repo}</span></>}<span aria-hidden>·</span><time dateTime={row.updated_at} title={row.updated_at}>{relativeTime(Date.parse(row.updated_at) / 1000)}</time></>}
        >
          {row.labels.length > 0 && <div className="mt-1 flex flex-wrap gap-1">{row.labels.map(label => <span key={label.name} className="rounded-full border px-2 py-0.5 text-xs" style={labelColors(label.color)}>{label.name}</span>)}</div>}
          {sweep.visible && <RowQuickActions item={item} sweep={sweep} refresh={search.refresh} changed={search.patch} />}
        </ListCard>
      })}</ul>
    </section>)}
    {search.capped ? <p className="text-muted-foreground">Narrow your search to find more {noun}s.</p> : search.more && search.loaded && <Button variant="outline" size="sm" className="pointer-coarse:min-h-11" disabled={search.busy} onClick={search.loadMore}>Load more {noun}s</Button>}
  </section>
}
