import { useEffect, useMemo, useState } from "react"
import { CheckCircleIcon, CircleDashedIcon, CircleDotIcon, GitMergeIcon, GitPullRequestClosedIcon, GitPullRequestDraftIcon, GitPullRequestIcon, TriangleAlertIcon, XCircleIcon } from "lucide-react"
import type { CenterTab } from "@/center/model"
import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"
import { relativeTime } from "#web/workbench/source-control/graph/format"
import { IntegrationFailure } from "../parts"
import { normalizeHost, sameHost } from "@/integrations/connection"
import { useIntegrations } from "../use-integrations"
import { labelColors } from "./extras-model"
import { useOpenChangeRequest } from "./open"
import { RowQuickActions, useCloseSweep } from "./quick-actions"
import { collectRepositories, DEFAULT_SEARCH_PREFERENCES, groupRows, readSearchPreferences, scopedRepositories, scopeSchema, searchNoun, SEARCH_PREFERENCES, splitRepositories, type Scope, type SearchPreferences, type SearchRow } from "./search-model"
import { parseSearch } from "./search-query"
import { SearchToolbar } from "./search-toolbar"
import { useRequestSearch } from "./use-search"
import { requestKey } from "./sweep-model"

const SEARCH_DEBOUNCE_MS = 250
function storedPreferences() {
  try { return readSearchPreferences(localStorage.getItem(SEARCH_PREFERENCES)) } catch { return DEFAULT_SEARCH_PREFERENCES }
}
function StateGlyph({ row }: { row: SearchRow }) {
  const state = row.state === "merged" ? "Merged" : row.state === "closed" ? "Closed" : row.mergeable === "conflicted" ? "Conflicting" : row.draft ? "Draft" : "Open"
  const Icon = state === "Merged" ? GitMergeIcon : state === "Closed" ? GitPullRequestClosedIcon : state === "Conflicting" ? TriangleAlertIcon : state === "Draft" ? GitPullRequestDraftIcon : GitPullRequestIcon
  return <Icon aria-label={state} className="size-4 shrink-0" />
}
function ChecksGlyph({ row }: { row: SearchRow }) {
  const Icon = row.checks === "success" ? CheckCircleIcon : row.checks === "failure" ? XCircleIcon : row.checks === "pending" ? CircleDashedIcon : CircleDotIcon
  return <Icon aria-label={`Checks: ${row.checks ?? "unknown"}`} className="size-4 shrink-0" />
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
  return <section aria-label={`${noun.charAt(0).toUpperCase()}${noun.slice(1)}s`} className="min-h-0 flex-1 space-y-4 overflow-auto p-4 text-sm">
    <header className="flex flex-wrap items-center justify-between gap-2">
      <h1 className="text-xl font-semibold">{noun.charAt(0).toUpperCase() + noun.slice(1)}s</h1>
      <div className="flex flex-wrap gap-2"><select aria-label="Repository scope" className="max-w-full rounded border bg-background p-2 pointer-coarse:min-h-11" value={JSON.stringify(scope)} onChange={event => setScope(scopeSchema.parse(JSON.parse(event.target.value)))}>
        <option value="{}">All projects</option>
        {[...new Set(repositories.map(repo => repo.host))].map(host => <optgroup key={host} label={host}><option value={JSON.stringify({ host })}>{host}</option>{repositories.filter(repo => sameHost(repo.host, host)).map(repo => <option key={repo.repo} value={JSON.stringify({ host, repo: repo.repo })}>{repo.repo}</option>)}</optgroup>)}
      </select><Button variant="outline" className="pointer-coarse:min-h-11" disabled={search.busy} onClick={refresh}>Refresh</Button></div>
    </header>
    <SearchToolbar text={text} setText={(value, immediate) => { setText(value); if (immediate) setDebounced(value) }} submit={() => setDebounced(text)} noun={noun} preferences={preferences} setPreferences={setPreferences} rows={search.rows} />
    {inputError && <p role="alert">{inputError}</p>}
    {catalog.error && <IntegrationFailure error={catalog.error} />}
    {search.failures.map((error, index) => <p role="alert" key={index}>{error}{search.rows.length > 0 ? ` Showing the last ${noun}s loaded.` : ""}</p>)}
    {search.errors.length > 0 && <details className="rounded border p-2"><summary className="cursor-pointer pointer-coarse:min-h-11">{search.errors.length} {search.errors.length === 1 ? "repository could" : "repositories could"} not be read</summary><ul>{search.errors.map(error => <li key={`${error.host}/${error.repo}`}>{error.host}/{error.repo}: {error.message}</li>)}</ul><Button variant="outline" className="pointer-coarse:min-h-11" disabled={search.busy} onClick={search.refresh}>Retry</Button></details>}
    {loading && <div role="status" aria-label={`Loading ${noun}s…`} className="space-y-2"><p>Loading {noun}s…</p>{!rows.length && [0, 1, 2].map(index => <div key={index} className="h-16 rounded bg-muted" />)}</div>}
    {catalog.data && !loading && !rows.length && !inputError && <div className="space-y-2"><p>{!repos.length ? "No repositories on connected hosts in this scope." : search.failures.length || search.errors.length ? `No ${noun}s loaded.` : `No ${noun}s match this search.`}</p><Button variant="outline" className="pointer-coarse:min-h-11" onClick={clear}>Clear search</Button>{search.failures.length > 0 && <Button variant="outline" className="pointer-coarse:min-h-11" onClick={search.refresh}>Retry</Button>}</div>}
    {sweep.selected && <p role="status">{sweep.selected.length} selected to close. Release to close them. Escape cancels.</p>}
    {groups.map(group => <section key={group.name} className="space-y-2"><h2 className="font-medium">{group.name}</h2><ul className="space-y-2">{group.rows.map(row => {
      const key = requestKey(row)
      const item = quick.find(item => requestKey(item.ref) === key)!
      return <li key={key} data-close-key={key} onPointerEnter={() => sweep.enter(key)} className={`rounded border p-2 ${sweep.selected?.includes(key) ? "bg-destructive/10 ring-1 ring-destructive" : ""}`}>
        <Button variant="ghost" className="h-auto w-full justify-start gap-2 whitespace-normal text-left pointer-coarse:min-h-11" onClick={() => open(item.ref)}><StateGlyph row={row} /><span>{item.capabilities.change_request_sigil ?? "#"}{row.number} {row.title}</span></Button>
        <div className="flex flex-wrap items-center gap-3 px-2 text-xs text-muted-foreground"><ChecksGlyph row={row} />{row.review_decision && <span>{row.review_decision.replaceAll("_", " ")}</span>}<span className="font-mono"><span className="text-(--git-added)">+{row.additions ?? "?"}</span> <span className="text-destructive">−{row.deletions ?? "?"}</span></span><span>{row.author?.login ?? "Unknown author"}</span>{repos.length > 1 && <span>{row.host}/{row.repo}</span>}<time dateTime={row.updated_at} title={row.updated_at}>{relativeTime(Date.parse(row.updated_at) / 1000)}</time></div>
        <div className="flex flex-wrap gap-1 px-2">{row.labels.map(label => <span key={label.name} className="rounded-full border px-2 py-0.5 text-xs" style={labelColors(label.color)}>{label.name}</span>)}</div>
        {sweep.visible && <RowQuickActions item={item} sweep={sweep} refresh={search.refresh} changed={search.patch} />}
      </li>
    })}</ul></section>)}
    {search.capped ? <p>Narrow your search to find more {noun}s.</p> : search.more && search.loaded && <Button variant="outline" className="pointer-coarse:min-h-11" disabled={search.busy} onClick={search.loadMore}>Load more {noun}s</Button>}
  </section>
}
