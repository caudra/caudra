import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react"
import { ArrowLeftIcon, ArrowRightIcon, TableOfContentsIcon } from "lucide-react"

import { LocalImages, MarkdownDocument } from "@/chat/markdown"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { DOCS_HOME, placeSearch, samePlace, sectionHeading, type DocsPlace } from "@/docs/address"
import { docsApi, hitPlace, hitTitle, type DocsFound, type DocsPage } from "@/docs/api"
import { DocsLinks, SEARCH_REQUESTED, takeSearchRequest } from "@/docs/links"
import { useDocsNavigation } from "@/docs/navigation"
import { cn } from "@/lib/utils"
import { usePanel } from "@/router"
import { Snippet } from "@/sessions/session-list"
import { useApp } from "@/store"

const SEARCH_DELAY = 180
const SECTION_LEVEL = 2
const SITE_DOCS = "https://caudra.ai/docs/"
export const SIGN_IN = "Sign in to read the docs."
export const NO_SECTIONS = "No section holds every word. Try fewer words."
const LOADING = "Loading the docs…"
const SEARCHING = "Searching…"

/** The manual this build shipped with: its contents, a page, or a search
 * over every section, and the place it shows in the panel's link. */
export default function DocsPanel() {
  const online = useApp((state) => state.connection === "online")
  const place = useApp((state) => state.docsPlace)
  const query = useApp((state) => state.docsQuery)
  const setQuery = useApp((state) => state.setDocsQuery)
  const back = useApp((state) => state.docsBack.length > 0)
  const forward = useApp((state) => state.docsForward.length > 0)
  const visit = useApp((state) => state.visitDocs)
  const { search, setPanel } = usePanel()
  const navigation = useDocsNavigation()
  const [contentsOpen, setContentsOpen] = useState(false)
  const field = useRef<HTMLInputElement>(null)
  const go = (next: DocsPlace) => {
    setContentsOpen(false)
    setQuery("")
    navigation.open(next)
  }
  useEffect(() => {
    if (search.doc === undefined && search.section === undefined) {
      if (place.doc !== null) setPanel("docs", placeSearch(place))
      return
    }
    const linked = { doc: search.doc ?? null, section: search.section ?? null }
    if (!samePlace(linked, place)) visit(linked)
  }, [search.doc, search.section])
  useEffect(() => {
    const focus = () => {
      if (takeSearchRequest()) field.current?.focus()
    }
    focus()
    window.addEventListener(SEARCH_REQUESTED, focus)
    return () => window.removeEventListener(SEARCH_REQUESTED, focus)
  }, [])
  if (!online) return <p className="p-6 text-sm text-muted-foreground">{SIGN_IN}</p>
  return (
    <DocsLinks.Provider value={go}>
      <div className="@container flex min-h-0 flex-1 flex-col" data-testid="docs-panel">
        <div className="flex shrink-0 items-center gap-1 border-b p-1">
          <Button variant="ghost" size="icon-sm" aria-label="Back" disabled={!back} onClick={() => navigation.step("back")}>
            <ArrowLeftIcon />
          </Button>
          <Button variant="ghost" size="icon-sm" aria-label="Forward" disabled={!forward} onClick={() => navigation.step("forward")}>
            <ArrowRightIcon />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            className="@min-[40rem]:hidden"
            aria-label="Contents"
            aria-pressed={contentsOpen}
            onClick={() => setContentsOpen(!contentsOpen)}
          >
            <TableOfContentsIcon />
          </Button>
          <Input
            ref={field}
            type="search"
            aria-label="Search the docs"
            placeholder="Search the docs"
            className="h-8"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape" && query) {
                event.preventDefault()
                setQuery("")
              }
            }}
          />
        </div>
        <div className="flex min-h-0 flex-1">
          <Contents place={place} open={go} className={contentsOpen ? "flex flex-1 @min-[40rem]:flex-none" : "hidden @min-[40rem]:flex"} />
          <div className={cn("min-h-0 min-w-0 flex-1", contentsOpen && "hidden @min-[40rem]:block")}>
            {query.trim() ? <Search query={query} open={go} /> : <Reader place={place} open={go} />}
          </div>
        </div>
      </div>
    </DocsLinks.Provider>
  )
}

function useContents() {
  const contents = useApp((state) => state.docsContents)
  const load = useApp((state) => state.loadDocsContents)
  useEffect(() => {
    void load()
  }, [load])
  return contents
}

function usePage(slug: string | null): DocsPage | null {
  const page = useApp((state) => (slug === null ? null : (state.docsPages[slug] ?? null)))
  const load = useApp((state) => state.loadDocsPage)
  useEffect(() => {
    if (slug !== null) void load(slug)
  }, [slug, load])
  return page
}

/** Every page under its group, the one being read with its sections. */
function Contents({ place, open, className }: { place: DocsPlace; open: (place: DocsPlace) => void; className: string }) {
  const contents = useContents()
  const page = usePage(place.doc)
  const sections = page?.headings.filter((heading) => heading.level === SECTION_LEVEL) ?? []
  return (
    <nav aria-label="Docs contents" className={cn("min-h-0 w-56 shrink-0 flex-col overflow-auto border-r p-2 text-sm", className)}>
      <button type="button" className="rounded px-2 py-1 text-left font-medium hover:bg-accent" onClick={() => open(DOCS_HOME)}>
        Contents
      </button>
      {contents?.groups.map((group) => (
        <div key={group.label} role="group" aria-label={group.label} className="mt-3">
          <h3 className="px-2 pb-1 text-xs font-medium text-muted-foreground">{group.label}</h3>
          {group.pages.map((listed) => (
            <div key={listed.slug}>
              <button
                type="button"
                aria-current={place.doc === listed.slug ? "page" : undefined}
                className="w-full rounded px-2 py-1 text-left hover:bg-accent aria-[current=page]:bg-accent aria-[current=page]:font-medium"
                onClick={() => open({ doc: listed.slug, section: null })}
              >
                {listed.title}
              </button>
              {place.doc === listed.slug &&
                sections.map((heading) => (
                  <button
                    type="button"
                    key={heading.anchor}
                    aria-current={place.section === heading.anchor ? "location" : undefined}
                    className="w-full rounded py-1 pr-2 pl-5 text-left text-xs text-muted-foreground hover:bg-accent aria-[current=location]:text-foreground"
                    onClick={() => open({ doc: listed.slug, section: heading.anchor })}
                  >
                    {heading.title}
                  </button>
                ))}
            </div>
          ))}
        </div>
      ))}
    </nav>
  )
}

/** The page `place` names at its section, or every page with what it is
 * about when it names none. */
function Reader({ place, open }: { place: DocsPlace; open: (place: DocsPlace) => void }) {
  const contents = useContents()
  const page = usePage(place.doc)
  const error = useApp((state) => state.docsError)
  const scroller = useRef<HTMLDivElement>(null)
  const sections = useMemo(() => (page ? pageSections(page) : []), [page])
  useLayoutEffect(() => {
    const anchor = page ? sectionHeading(page.headings, place.section)?.anchor : undefined
    const target = anchor === undefined
      ? undefined
      : [...(scroller.current?.querySelectorAll<HTMLElement>("[data-docs-anchor]") ?? [])].find(
          (section) => section.dataset.docsAnchor === anchor
        )
    if (target) target.scrollIntoView({ block: "start" })
    else scroller.current?.scrollTo({ top: 0 })
  }, [page, place.section])
  if (error && (place.doc === null ? !contents : !page)) {
    return (
      <div className="p-6 text-sm" role="alert">
        <p className="text-destructive">{error}</p>
        <a className="text-primary underline" href={`${SITE_DOCS}${place.doc ?? ""}`} target="_blank" rel="noopener noreferrer">
          Read it on caudra.ai
        </a>
      </div>
    )
  }
  if (place.doc === null) {
    if (!contents) return <p className="p-6 text-sm text-muted-foreground">{LOADING}</p>
    return (
      <div ref={scroller} className="h-full overflow-auto p-4 text-sm">
        <h2 className="text-lg font-semibold">Caudra docs</h2>
        <p className="text-muted-foreground">The manual that shipped with this build, version {contents.version}.</p>
        {contents.groups.map((group) => (
          <section key={group.label} className="mt-4">
            <h3 className="mb-1 font-semibold">{group.label}</h3>
            <ul className="space-y-1">
              {group.pages.map((listed) => (
                <li key={listed.slug}>
                  <button type="button" className="text-left text-primary underline underline-offset-2" onClick={() => open({ doc: listed.slug, section: null })}>
                    {listed.title}
                  </button>
                  <span className="text-muted-foreground">: {listed.description}</span>
                </li>
              ))}
            </ul>
          </section>
        ))}
      </div>
    )
  }
  if (!page) return <p className="p-6 text-sm text-muted-foreground">{LOADING}</p>
  return (
    <div ref={scroller} className="h-full overflow-auto p-4 text-sm" data-testid="docs-reader">
      <LocalImages.Provider value={false}>
        {sections.map((section) => (
          <section key={section.anchor} data-docs-anchor={section.anchor} className="scroll-mt-2">
            <MarkdownDocument text={section.text} />
          </section>
        ))}
      </LocalImages.Provider>
    </div>
  )
}

/** The page cut at each heading, so the reader can scroll to one. */
function pageSections(page: DocsPage): { anchor: string; text: string }[] {
  const lines = page.markdown.split("\n")
  return page.headings.map((heading, index) => ({
    anchor: heading.anchor,
    text: lines.slice(heading.line, page.headings[index + 1]?.line ?? lines.length).join("\n"),
  }))
}

/** The sections holding every word of `query`, best first. */
function Search({ query, open }: { query: string; open: (place: DocsPlace) => void }) {
  const api = useMemo(() => docsApi(fetch, localStorage), [])
  const [found, setFound] = useState<DocsFound | null>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => {
    let disposed = false
    setFound(null)
    setError(null)
    const timer = setTimeout(() => {
      api.search(query.trim()).then(
        (answer) => !disposed && setFound(answer),
        (failure: unknown) => !disposed && setError(String(failure))
      )
    }, SEARCH_DELAY)
    return () => {
      disposed = true
      clearTimeout(timer)
    }
  }, [api, query])
  if (error) return <p role="alert" className="p-4 text-sm text-destructive">{error}</p>
  if (!found) return <p className="p-4 text-sm text-muted-foreground">{SEARCHING}</p>
  return (
    <div className="h-full overflow-auto p-2 text-sm">
      <p role="status" className="px-2 pb-2 text-xs text-muted-foreground">
        {found.corrections.length > 0 &&
          `Showing results for ${found.corrections.map((correction) => correction.used).join(" ")}. `}
        {found.hits.length === 0 ? NO_SECTIONS : hitCount(found)}
      </p>
      <ul aria-label="Docs search results">
        {found.hits.map((hit) => (
          <li key={`${hit.page}#${hit.anchor ?? ""}`}>
            <button
              type="button"
              className="flex w-full flex-col gap-1 rounded-md px-2 py-2 text-left hover:bg-accent"
              onClick={() => open(hitPlace(hit))}
            >
              <span>{hitTitle(hit)}</span>
              <Snippet segments={hit.snippet} />
            </button>
          </li>
        ))}
      </ul>
    </div>
  )
}

function hitCount(found: DocsFound): string {
  const shown = found.hits.length
  const sections = shown === 1 ? "section" : "sections"
  return shown < found.matched ? `${shown} of ${found.matched} ${sections}` : `${shown} ${sections}`
}
