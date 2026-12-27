import { useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode, type RefObject } from "react"
import { FileTextIcon, FolderIcon, LoaderCircleIcon, SearchIcon, XIcon } from "lucide-react"
import { cn } from "cn"

import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { NodePicker, useListedNodes } from "#web/fleet/node-picker"
import { keyContext } from "#web/lib/keybindings"
import { useMemoryNavigate } from "#web/memory/links"
import { ItemPlace, useHeld } from "#web/spaces/page-scope"
import { collectionItem, type MemoryProjects } from "@/headless/use-memory-collection"
import { answered, MEMORY_SEARCH_LIMIT, searchQuery, shownReply, useMemorySearch, type MemorySearch } from "@/headless/use-memory-search"
import { HUB_MEMORY, LOCAL_PREFIX, MAX_SEARCH_QUERY, type CollectionHit, type Highlights, type MemoryCollection, type MemoryOwner, type NoteHit } from "@/memory/api"
import { highlightParts, movedActive, resultKey, searchResults, type SearchResult } from "@/memory/search"
import {
  CLEAR_SEARCH,
  COLLECTIONS_GROUP,
  LOCAL_SECTION,
  LOCAL_UNPLACED,
  localName,
  MATCHED_IN,
  noBestMatches,
  noMatches,
  noteCount,
  NOTES_GROUP,
  PROJECT_MEMORY,
  resultCount,
  RESULTS_LIMITED,
  SEARCH_MEMORY,
  SEARCH_MEMORY_HINT,
  SEARCH_SHORTCUT,
  SEARCHING,
  SHARED_SECTION,
} from "@/memory/text"

/** Keys that move through the results, opening them again after Escape closed them. */
const ARROWS = new Set(["ArrowDown", "ArrowUp"])
const ROW = "flex cursor-pointer flex-col gap-0.5 rounded-md px-2 py-1.5 text-sm pointer-coarse:min-h-11 pointer-coarse:py-2.5"

/** `text` with the ranges a search hit marked. */
export function Highlighted({ text, highlights }: { text: string; highlights: Highlights }) {
  return highlightParts(text, highlights).map((part, index) => (part.marked ? <mark key={index} className="rounded-sm bg-primary/15 text-foreground">{part.text}</mark> : part.text))
}

/** Focuses `field` on `/` while no text field, dialog or terminal has the keyboard. Mod+K stays the app's palette. */
function useSlashFocus(field: RefObject<HTMLInputElement | null>) {
  useEffect(() => {
    const focus = (event: globalThis.KeyboardEvent) => {
      if (event.key !== SEARCH_SHORTCUT || event.ctrlKey || event.metaKey || event.altKey || event.defaultPrevented || field.current === null) return
      const context = keyContext(event.target, true)
      if (context.typing || context.dialog || context.terminal) return
      event.preventDefault()
      field.current.focus()
    }
    document.addEventListener("keydown", focus)
    return () => document.removeEventListener("keydown", focus)
  }, [field])
}

interface RowProps<Hit> {
  hit: Hit
  collections: readonly MemoryCollection[]
  /** Which space it is from. */
  place: ReactNode
}

/** A collection found by its name or one of its rules. Its title is the one the pages show, a project's own memory by
 * its project's name, marked where the name matched. */
function CollectionRow({ hit, collections, place }: RowProps<CollectionHit>) {
  const { match } = hit
  const title = hit.kind === "local" ? localName(hit, collections) : hit.id
  return (
    <>
      <span className="flex items-center gap-2">
        <FolderIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
        <span className="min-w-0 flex-1 truncate font-mono">
          {match.field === "name" && title.startsWith(match.text) ? <><Highlighted text={match.text} highlights={match.highlights} />{title.slice(match.text.length)}</> : title}
        </span>
        <span className="shrink-0 text-xs text-muted-foreground">{hit.kind === "local" ? LOCAL_SECTION : SHARED_SECTION} · {noteCount(hit.note_count)}</span>
      </span>
      <span className="pl-6 empty:hidden">{place}</span>
      {match.field !== "name" && (
        <span className="line-clamp-2 pl-6 text-xs text-muted-foreground">
          <span className="font-medium">{MATCHED_IN[match.field]}: </span>
          <Highlighted text={match.text} highlights={match.highlights} />
        </span>
      )}
    </>
  )
}

function NoteRow({ hit, collections, place }: RowProps<NoteHit>) {
  const { match } = hit
  const local = hit.collection.startsWith(LOCAL_PREFIX)
  const collection = collections.find((item) => item.id === hit.collection)
  const title = collection?.kind === "local" ? localName(collection, collections) : local ? PROJECT_MEMORY : hit.collection
  return (
    <>
      <span className="flex items-center gap-2">
        <FileTextIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
        <span className="min-w-0 flex-1 truncate font-mono">{match.field === "name" ? <Highlighted text={match.text} highlights={match.highlights} /> : hit.name}</span>
        <span className="max-w-[40%] shrink-0 truncate text-xs text-muted-foreground" data-testid="memory-search-note-collection">{title}</span>
        <span className="shrink-0 text-xs text-muted-foreground">{local ? LOCAL_SECTION : SHARED_SECTION}</span>
      </span>
      <span className="pl-6 empty:hidden">{place}</span>
      {match.field === "heading" && <span className="truncate pl-6 text-xs font-medium"><Highlighted text={match.text} highlights={match.highlights} /></span>}
      {match.field === "body" && (
        <>
          {hit.heading && <span className="truncate pl-6 text-xs font-medium">{hit.heading}</span>}
          <span className="line-clamp-2 pl-6 text-xs text-muted-foreground" data-testid="memory-search-snippet"><Highlighted text={match.text} highlights={match.highlights} /></span>
        </>
      )}
    </>
  )
}

/** What the panel says besides its rows: that a search runs, that it failed, or in `none` that it found nothing. The live
 * region beside the field announces the counts. */
function SearchState({ search, none }: { search: MemorySearch; none: string | null }) {
  if (search.state === "failed") return <p role="alert" className="px-2 py-1.5 text-sm text-destructive" data-testid="memory-search-failed">{search.message}</p>
  if (search.state === "loading" && search.reply === null) return <p className="px-2 py-1.5 text-sm text-muted-foreground">{SEARCHING}</p>
  return none !== null && <p className="px-2 py-1.5 text-sm text-muted-foreground" data-testid="memory-search-empty">{none}</p>
}

interface QuickSearchProps {
  owner: MemoryOwner
  /** Every collection of `owner`, which names the results. */
  collections: readonly MemoryCollection[]
  projects: MemoryProjects
  /** Whose space the search on the hub looks in. */
  at?: "page" | "sidebar"
  className?: string
}

/** The quick search over `owner`'s memory: a field whose results open under it as you type, collections then notes,
 * each matched in its name or contents. Up and Down pick a row, Enter opens it, Escape closes the results, and `/`
 * focuses the field from anywhere on the page. In a space it shows only what that space has, for which it asks for as many
 * matches as the server gives, as the server searches all of them. */
export function MemoryQuickSearch({ owner, collections, projects, at, className }: QuickSearchProps) {
  const id = useId()
  const field = useRef<HTMLInputElement>(null)
  const [typed, setTyped] = useState("")
  const [open, setOpen] = useState(false)
  const [active, setActive] = useState(0)
  const { space, shows } = useHeld(at)
  const search = useMemorySearch(owner, typed, undefined, space === null ? undefined : MEMORY_SEARCH_LIMIT)
  const navigate = useMemoryNavigate(owner)
  useSlashFocus(field)
  const itemOf = (id: string) => collectionItem(collections.find((collection) => collection.id === id) ?? { kind: id.startsWith(LOCAL_PREFIX) ? "local" : "shared", id }, projects)
  const isHere = (id: string) => {
    const item = itemOf(id)
    return space === null || (item !== null && shows(item.kind, item.item))
  }
  const placeOf = (id: string) => {
    const item = owner === HUB_MEMORY ? itemOf(id) : null
    return item && <ItemPlace kind={item.kind} id={item.item} />
  }
  const found = shownReply(search)
  const reply = found && { ...found, collections: found.collections.filter(({ id }) => isHere(id)), notes: found.notes.filter(({ collection }) => isHere(collection)) }
  const fresh = answered(search, typed)
  const results = searchResults(reply)
  const none = search.state !== "ready" || results.length > 0 ? null : space !== null && search.reply.truncated ? noBestMatches(space.name) : noMatches(search.query, space?.name)
  const shown = open && searchQuery(typed) !== ""
  const current = Math.min(active, Math.max(results.length - 1, 0))
  const optionId = (index: number) => `${id}-option-${index}`
  const activeId = shown && results.length > 0 ? optionId(current) : undefined
  const announced = shown && fresh ? (none ?? resultCount(results.length)) : ""
  useEffect(() => {
    if (activeId !== undefined) document.getElementById(activeId)?.scrollIntoView({ block: "nearest" })
  }, [activeId])
  if (search.state === "unsupported") return null

  /** Opens `result` once the reply answers what the field holds now, never a row left from an earlier query. */
  const choose = (result: SearchResult) => {
    if (!fresh) return
    setOpen(false)
    if (result.kind === "collection") navigate.collection(result.hit.id)
    else navigate.note(result.hit.collection, result.hit.name)
  }
  const keyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (ARROWS.has(event.key)) {
      event.preventDefault()
      setActive(shown ? (movedActive(current, results.length, event.key) ?? 0) : 0)
      setOpen(true)
    } else if (event.key === "Enter" && !event.nativeEvent.isComposing && shown && results[current]) {
      event.preventDefault()
      choose(results[current])
    } else if (event.key === "Escape" && shown) {
      event.preventDefault()
      setOpen(false)
    }
  }
  const group = (label: string, kind: SearchResult["kind"]) => {
    const rows = results.map((result, index) => ({ result, index })).filter(({ result }) => result.kind === kind)
    if (rows.length === 0) return null
    return (
      <div role="group" aria-labelledby={`${id}-${kind}`} className="flex flex-col">
        <div id={`${id}-${kind}`} role="presentation" className="px-2 pt-1.5 pb-1 text-xs font-medium text-muted-foreground">{label}</div>
        {rows.map(({ result, index }) => (
          <div
            key={resultKey(result)}
            id={optionId(index)}
            role="option"
            aria-selected={index === current}
            className={cn(ROW, index === current && "bg-accent text-accent-foreground")}
            onPointerDown={(event) => event.preventDefault()}
            onPointerMove={() => setActive(index)}
            onClick={() => choose(result)}
            data-testid="memory-search-result"
            data-kind={result.kind}
          >
            {result.kind === "collection" ? <CollectionRow hit={result.hit} collections={collections} place={placeOf(result.hit.id)} /> : <NoteRow hit={result.hit} collections={collections} place={placeOf(result.hit.collection)} />}
          </div>
        ))}
      </div>
    )
  }

  return (
    <div
      className={cn("relative w-full sm:max-w-sm", className)}
      onBlur={(event) => { if (!event.currentTarget.contains(event.relatedTarget)) setOpen(false) }}
      data-testid="memory-search"
    >
      <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
      <Input
        ref={field}
        type="search"
        role="combobox"
        aria-label={SEARCH_MEMORY}
        aria-expanded={shown}
        aria-controls={shown ? `${id}-results` : undefined}
        aria-autocomplete="list"
        aria-activedescendant={activeId}
        aria-keyshortcuts={SEARCH_SHORTCUT}
        placeholder={SEARCH_MEMORY_HINT}
        maxLength={MAX_SEARCH_QUERY}
        autoComplete="off"
        spellCheck={false}
        value={typed}
        onChange={(event) => { setTyped(event.target.value); setActive(0); setOpen(true) }}
        onFocus={() => setOpen(true)}
        onKeyDown={keyDown}
        className="pr-9 pl-8 pointer-coarse:min-h-11 [&::-webkit-search-cancel-button]:hidden"
        data-testid="memory-search-field"
      />
      <span className="absolute top-1/2 right-1.5 flex -translate-y-1/2 items-center">
        {search.state === "loading" && search.reply !== null && <LoaderCircleIcon aria-hidden className="size-4 animate-spin text-muted-foreground motion-reduce:animate-none" />}
        {typed === "" ? (
          <kbd aria-hidden className="rounded border bg-muted px-1.5 font-mono text-xs text-muted-foreground pointer-coarse:hidden">{SEARCH_SHORTCUT}</kbd>
        ) : (
          <Button type="button" size="icon-xs" variant="ghost" aria-label={CLEAR_SEARCH} title={CLEAR_SEARCH} onClick={() => { setTyped(""); field.current?.focus() }} className="pointer-coarse:size-9" data-testid="memory-search-clear">
            <XIcon />
          </Button>
        )}
      </span>
      {shown && (
        <div className="absolute inset-x-0 top-full z-50 mt-1 flex max-h-[min(28rem,60dvh)] flex-col overflow-y-auto overscroll-contain rounded-lg bg-popover p-1 text-popover-foreground shadow-md ring-1 ring-foreground/10" data-testid="memory-search-results">
          <SearchState search={search} none={none} />
          <div id={`${id}-results`} role="listbox" aria-label={SEARCH_MEMORY} aria-busy={!fresh} className={cn("flex flex-col transition-opacity", !fresh && "opacity-60")}>
            {group(COLLECTIONS_GROUP, "collection")}
            {group(NOTES_GROUP, "note")}
          </div>
          {reply?.truncated && results.length > 0 && <p className="px-2 pt-1.5 pb-1 text-xs text-muted-foreground" data-testid="memory-search-limited">{RESULTS_LIMITED}</p>}
          {space !== null && projects.failed && <p className="px-2 pt-1.5 pb-1 text-xs text-muted-foreground" data-testid="memory-search-unplaced">{LOCAL_UNPLACED}</p>}
        </div>
      )}
      <span role="status" className="sr-only" data-testid="memory-search-status">{announced}</span>
    </div>
  )
}

/** The row above a memory page's header: `children`, such as the way back, and the quick search. A page of one thing
 * belongs to no space, so the search looks where the way back leads. */
export function MemoryTopBar({ owner, collections, projects, children }: Pick<QuickSearchProps, "owner" | "collections" | "projects"> & { children: ReactNode }) {
  useListedNodes()
  return (
    <div className="flex flex-wrap items-center gap-2">
      {children}
      {owner === HUB_MEMORY && <NodePicker current={owner} section="memory" />}
      <MemoryQuickSearch owner={owner} collections={collections} projects={projects} at={owner === HUB_MEMORY ? "sidebar" : "page"} className="sm:ml-auto" />
    </div>
  )
}
