import { useEffect, useMemo, useRef, useState } from "react"
import { useShallow } from "zustand/react/shallow"

import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { docsApi, hitPlace, hitTitle, PALETTE_HITS, type DocsHit } from "@/docs/api"
import { useDocsNavigation } from "#web/docs/navigation"
import { SELF_NODE } from "@/lib/node"
import { matchesAction } from "#web/palette/match"
import { rankSessions } from "#web/palette/ranking"
import { readVisits } from "@/sessions/visits"
import { checkouts } from "@/projects/api"
import { usePick } from "#web/projects/project-tree"
import {
  sessionsApi,
  type ListedSession,
  type Segment,
  type SessionMatch,
  type SessionSearch,
} from "@/sessions/api"
import { INDEXING, Snippet } from "#web/sessions/session-list"
import { everyProject, useApp } from "@/store"
import { useCompareActions } from "#web/workbench/compare-selection"
import { useOpenInTab } from "#web/workbench/open"
import { useWorkbenchClient, useWorktree, worktreeRefOf } from "#web/workbench/use-worktree"
import { activeTab, worktreeKey } from "@/center/model"
import { intelRuntime } from "#web/intel/runtime"
import { searchSymbols, symbolQuery } from "#web/intel/symbol-search"
import { exactnessLabel } from "#web/intel/completion"
import type { Symbol } from "@/intel/schema"

const SEARCH_DELAY = 180
const GROUP_LIMIT = 20
export const NO_RESULTS = "No results. Try another search."
export const PROJECTS_GROUP = "Projects"
export const PICK_TO_SEARCH = "Pick a project to search its files."
export interface PaletteAction {
  id: string
  label: string
  aliases?: string
  run: () => void
}
type Result = { id: string; label: string; detail?: string; snippet?: Segment[]; run: () => void }

/** `actions` run as given. Every other result is something in the workspace, which `reveal` shows first. */
export default function Palette({
  close,
  actions,
  reveal = () => undefined,
}: {
  close: () => void
  actions: PaletteAction[]
  reveal?: () => void
}) {
  const open = useApp((state) => state.open)
  const listed = useApp((state) => state.listed)
  const list = useApp((state) => state.listSessions)
  const worktree = useWorktree()
  const projects = useApp(useShallow(everyProject))
  const pick = usePick()
  const client = useWorkbenchClient(worktree?.id ?? "", worktree?.node)
  const openInTab = useOpenInTab()
  const docs = useDocsNavigation()
  const [query, setQuery] = useState("")
  const [selection, setSelection] = useState(0)
  const [allSessions, setAllSessions] = useState<ListedSession[]>([])
  const [matches, setMatches] = useState<SessionMatch[]>([])
  const [docsHits, setDocsHits] = useState<DocsHit[]>([])
  const [paths, setPaths] = useState<string[]>([])
  const [symbols, setSymbols] = useState<Symbol[]>([])
  const tab = useApp(state => state.center.tabs[activeTab(state.center)])
  const symbolWorktree = tab?.kind === "file" ? tab : worktree ? worktreeRefOf(worktree) : null
  const symbolKey = symbolWorktree && worktreeKey(symbolWorktree)
  const symbolPath = tab?.kind === "file" ? tab.path : null
  const intel = useApp(state => symbolKey ? state.intel[symbolKey] : undefined)
  const intelEnabled = useApp(state => state.intelPreferences.enabled)
  const [errors, setErrors] = useState<string[]>([])
  const [searching, setSearching] = useState(false)
  const [indexing, setIndexing] = useState(false)
  const results = useRef<HTMLDivElement>(null)
  const trigger = useRef(document.activeElement)
  const visits = useMemo(() => readVisits(localStorage), [])
  const api = useMemo(() => sessionsApi(fetch, localStorage, SELF_NODE), [])
  const manual = useMemo(() => docsApi(fetch, localStorage), [])
  const compareActions = useCompareActions(worktree ? worktreeRefOf(worktree) : null, () => client.refs())
  const actionQuery = query.trimStart().startsWith(">")
  useEffect(() => {
    let disposed = false
    void list()
      .then((page) => {
        if (!disposed) setAllSessions(page.sessions)
      })
      .catch((error) => {
        if (!disposed) setErrors([String(error)])
      })
    return () => {
      disposed = true
    }
  }, [list])
  useEffect(() => {
    let disposed = false
    setMatches([])
    setDocsHits([])
    setPaths([])
    setSymbols([])
    setErrors([])
    setSelection(0)
    setIndexing(false)
    setSearching(!actionQuery && query.trim().length > 0)
    if (actionQuery) return
    const symbolSearch = symbolQuery(query)
    if (symbolSearch) {
      const cancel = new AbortController()
      const runtime = symbolKey && intelRuntime(symbolKey)
      if (!runtime || !intelEnabled || intel?.phase !== "connected") { setSearching(false); setErrors(["Code intelligence is unavailable"]); return }
      const timer = setTimeout(() => {
        void searchSymbols(runtime, symbolSearch, symbolPath, cancel.signal, GROUP_LIMIT).then(found => { if (!cancel.signal.aborted) { setSymbols(found); setSearching(false) } })
      }, SEARCH_DELAY)
      return () => { cancel.abort(); clearTimeout(timer) }
    }
    const words = query.trim()
    const failed = (error: unknown) => {
      if (disposed) return
      setIndexing(false)
      setErrors((previous) => [...previous, String(error)])
    }
    // While the server's index is still catching up, each answer asks for
    // the next, until one comes back complete or the query or palette goes.
    const shown = (answer: SessionSearch) => {
      if (disposed) return
      setMatches(answer.matches)
      setIndexing(answer.indexing)
      if (answer.indexing) void api.search(words, null).then(shown, failed)
    }
    const timer = setTimeout(() => {
      const requests = [
        words ? api.search(words, null).then(shown) : Promise.resolve(),
        words
          ? manual.search(words, PALETTE_HITS).then((found) => {
              if (!disposed) setDocsHits(found.hits)
            })
          : Promise.resolve(),
        worktree
          ? client.quickOpen(query).then((files) => {
              if (!disposed) setPaths(files.slice(0, GROUP_LIMIT))
            })
          : Promise.resolve(),
      ]
      void Promise.all(
        requests.map((request) =>
          request.catch((error) => {
            if (!disposed) setErrors((previous) => [...previous, String(error)])
          })
        )
      ).finally(() => {
        if (!disposed) setSearching(false)
      })
    }, SEARCH_DELAY)
    return () => {
      disposed = true
      clearTimeout(timer)
    }
  }, [query, actionQuery, api, manual, client, worktree?.id, symbolKey, symbolPath, intel?.epoch, intel?.status?.generation, intel?.overlays[symbolPath ?? ""], intelEnabled])
  const merged = [
    ...new Map([...allSessions, ...(listed ?? [])].map((row) => [row.id, row])).values(),
  ]
  const sessionResults: Result[] = rankSessions(merged, query, visits)
    .slice(0, GROUP_LIMIT)
    .map((row) => ({
      id: `session-${row.id}`,
      label: row.title || row.name,
      detail: row.cwd,
      run: () => open(row),
    }))
  const command = query.trimStart().slice(1).trim().toLowerCase()
  const groups: { label: string; results: Result[] }[] = actionQuery
    ? [
        {
          label: "Actions",
          results: [...actions, ...compareActions]
            .filter((action) => matchesAction(action, command))
            .sort((a, b) => Number(b.label.toLowerCase().includes(command)) - Number(a.label.toLowerCase().includes(command))),
        },
      ]
    : symbolQuery(query) ? [{ label: symbolQuery(query)?.scope === "document" ? "Document symbols" : "Workspace symbols", results: symbols.map((symbol, index) => ({
      id: `symbol-${index}`, label: symbol.name, detail: `${symbol.path}:${symbol.selectionRange.start.line + 1} · ${symbol.kind} · ${exactnessLabel(symbol.exactness) || "Exact"}`,
      run: () => symbolWorktree && openInTab.file(symbolWorktree, symbol.path, { line: symbol.selectionRange.start.line + 1, column: symbol.selectionRange.start.character + 1, keep: true, side: false }),
    })) }] : [
        { label: "Sessions", results: sessionResults },
        {
          label: "In messages",
          results: matches.map((match) => ({
            id: `message-${match.id}`,
            label: match.title,
            snippet: match.snippet,
            run: () => open(match),
          })),
        },
        {
          label: "Docs",
          results: docsHits.map((hit) => ({
            id: `doc-${hit.page}-${hit.anchor ?? ""}`,
            label: hitTitle(hit),
            snippet: hit.snippet,
            run: () => docs.open(hitPlace(hit)),
          })),
        },
        {
          label: PROJECTS_GROUP,
          results: worktree
            ? []
            : checkouts(projects)
                .filter(({ project, label }) => project.worktrees !== null && label.toLowerCase().includes(query.trim().toLowerCase()))
                .slice(0, GROUP_LIMIT)
                .map(({ label, group }) => ({
                  id: `project-${group.sessions}`,
                  label,
                  detail: group.root,
                  run: () => pick(group),
                })),
        },
        {
          label: "Files",
          results: paths.map((path) => ({
            id: `file-${path}`,
            label: path,
            run: () => worktree && openInTab.file(worktreeRefOf(worktree), path),
          })),
        },
      ]
  const flat = groups.flatMap((group) => group.results)
  const selected = flat[Math.min(selection, Math.max(0, flat.length - 1))]
  const choose = (result?: Result) => {
    if (result) {
      trigger.current = null
      close()
      if (!(actions as Result[]).includes(result)) reveal()
      result.run()
    }
  }
  useEffect(() => {
    results.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest" })
  }, [selected?.id])
  let index = 0
  return (
    <Dialog
      open
      onOpenChange={(value) => {
        if (!value) close()
      }}
    >
      <DialogContent
        foldable={false}
        onCloseAutoFocus={(event) => {
          if (!(trigger.current instanceof HTMLElement)) return
          event.preventDefault()
          trigger.current.focus()
        }}
        className="palette-dialog flex max-h-[85dvh] flex-col sm:max-w-2xl max-sm:max-w-none max-sm:rounded-none max-sm:pb-[max(1rem,env(safe-area-inset-bottom))]">
        <DialogHeader>
          <DialogTitle>Go to anything</DialogTitle>
          <DialogDescription>
            Sessions, messages, docs and files. &gt; actions, @ document symbols, # workspace symbols.
          </DialogDescription>
        </DialogHeader>
        <Input
          autoFocus
          role="combobox"
          aria-expanded
          aria-controls="palette-results"
          aria-activedescendant={selected?.id}
          aria-autocomplete="list"
          aria-label="Search everything"
          placeholder="Search, > actions, @ symbols, # workspace"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          autoCapitalize="none"
          autoCorrect="off" autoComplete="off"
          spellCheck={false}
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing) return
            if (event.key === "ArrowDown" || event.key === "ArrowUp") {
              event.preventDefault()
              setSelection((current) =>
                Math.max(
                  0,
                  Math.min(flat.length - 1, current + (event.key === "ArrowDown" ? 1 : -1))
                )
              )
            } else if (event.key === "Enter") {
              event.preventDefault()
              choose(selected)
            }
          }}
        />
        <div
          ref={results}
          id="palette-results"
          role="listbox"
          aria-label="Search results"
          className="min-h-0 flex-1 scroll-pt-8 overflow-auto overscroll-contain"
        >
          {groups
            .filter((group) => group.results.length)
            .map((group) => (
              <div role="group" aria-label={group.label} key={group.label} className="mb-3">
                <h3 className="sticky top-0 bg-popover px-2 py-2 text-xs font-medium text-muted-foreground">
                  {group.label}
                </h3>
                {group.results.map((result) => {
                  const position = index++
                  return (
                    <button
                      type="button"
                      role="option"
                      aria-selected={result.id === selected?.id}
                      tabIndex={-1}
                      id={result.id}
                      key={result.id}
                      className="flex min-h-11 w-full flex-col gap-1 rounded-md px-3 py-2 text-left text-sm aria-selected:bg-accent"
                      onPointerMove={() => setSelection(position)}
                      onClick={() => choose(result)}
                    >
                      <span className="w-full truncate">{result.label}</span>
                      {result.detail && (
                        <span className="w-full truncate text-xs text-muted-foreground">
                          {result.detail}
                        </span>
                      )}
                      {result.snippet && <Snippet segments={result.snippet} />}
                    </button>
                  )
                })}
              </div>
            ))}
          {flat.length === 0 && (
            <p className="p-3 text-sm text-muted-foreground">
              {searching ? "Searching…" : indexing ? INDEXING : NO_RESULTS}
            </p>
          )}
        </div>
        <div className="text-xs text-muted-foreground" role="status">
          {searching ? "Searching messages…" : `${flat.length} results`}
          {!searching && indexing && ` · ${INDEXING}`}
          {!worktree && !actionQuery && ` · ${PICK_TO_SEARCH}`}
        </div>
        {errors.map((error, index) => (
          <p key={index} role="alert" className="text-xs text-destructive">
            {error}
          </p>
        ))}
      </DialogContent>
    </Dialog>
  )
}
