import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react"
import { ArrowLeftIcon, ArrowRightIcon, LinkIcon, TableOfContentsIcon } from "lucide-react"

import { LocalImages, MarkdownDocument } from "#web/chat/markdown"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { DOCS_HOME, placeSearch, samePlace, sectionHeading, siteAddress, type DocsPlace } from "@/docs/address"
import { docsApi, hitPlace, hitTitle, type DocsFound, type DocsHeading, type DocsPage } from "@/docs/api"
import { DocsLinks, SEARCH_REQUESTED, takeSearchRequest } from "#web/docs/links"
import { useDocsNavigation } from "#web/docs/navigation"
import { copy } from "#web/lib/clipboard"
import { isSignedIn } from "#web/lib/server-status"
import { cn } from "#web/lib/utils"
import { usePanel } from "#web/router"
import { Snippet } from "#web/sessions/session-list"
import { useApp } from "@/store"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"

const SEARCH_DELAY = 180
const PAGE_TITLE_LEVEL = 1
const SECTION_LEVEL = 2
/** How far below the reader's top a section may start and still be the one
 * being read, past its scroll margin. */
const IN_VIEW_OFFSET_PX = 24
/** How long scrolling rests before the link names the section it reached,
 * since rewriting the link re-renders the whole workspace. */
const LINK_AFTER_SCROLL_MS = 200
const DOCS_LINK = "Docs link"
export const SIGN_IN = "Sign in to read the docs."
export const NO_SECTIONS = "No section holds every word. Try fewer words."
const LOADING = "Loading the docs…"
const SEARCHING = "Searching…"

/** The manual this build shipped with: its contents, a page, or a search
 * over every section, and the place it shows in the panel's link. */
export default function DocsPanel() {
  const signedIn = useApp(isSignedIn)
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
      if (takeSearchRequest()) moveKeyboardTo(field.current)
    }
    focus()
    window.addEventListener(SEARCH_REQUESTED, focus)
    return () => window.removeEventListener(SEARCH_REQUESTED, focus)
  }, [])
  if (!signedIn) return <p className="p-6 text-sm text-muted-foreground">{SIGN_IN}</p>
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
  const reading = page ? sectionHeading(page.headings, place.section) : null
  const current = reading && sections.findLast((heading) => heading.line <= reading.line)
  return (
    <nav aria-label="Docs contents" className={cn("min-h-0 w-56 shrink-0 flex-col overflow-auto border-r p-2 text-sm [--sticky-inset:-0.5rem]", className)}>
      <button type="button" className="rounded px-2 py-1 text-left font-medium hover:bg-accent" onClick={() => open(DOCS_HOME)}>
        Contents
      </button>
      {contents?.groups.map((group) => (
        <div key={group.label} role="group" aria-label={group.label} className="mt-3">
          <Sticky className="-mx-2 px-4 pb-1"><h3 className="text-xs font-medium text-muted-foreground">{group.label}</h3></Sticky>
          {group.pages.map((listed) => (
            <div key={listed.slug}>
              <button
                type="button"
                aria-current={place.doc === listed.slug ? "page" : undefined}
                className={cn(
                  "w-full rounded px-2 py-1 text-left hover:bg-accent aria-[current=page]:bg-accent aria-[current=page]:font-medium",
                  listed.parent !== null && "pl-5"
                )}
                onClick={() => open({ doc: listed.slug, section: null })}
              >
                {listed.title}
              </button>
              {place.doc === listed.slug &&
                sections.map((heading) => (
                  <button
                    type="button"
                    key={heading.anchor}
                    aria-current={current === heading ? "location" : undefined}
                    className={cn(
                      "w-full rounded py-1 pr-2 text-left text-xs text-muted-foreground hover:bg-accent aria-[current=location]:text-foreground",
                      listed.parent === null ? "pl-5" : "pl-8"
                    )}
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
 * about when it names none. Scrolling moves the place to the section at the
 * top of the reader. */
function Reader({ place, open }: { place: DocsPlace; open: (place: DocsPlace) => void }) {
  const contents = useContents()
  const page = usePage(place.doc)
  const error = useApp((state) => state.docsError)
  const settle = useApp((state) => state.settleDocs)
  const { link } = useDocsNavigation()
  const scroller = useRef<HTMLDivElement>(null)
  /** The place scrolling settled on, which the link is yet to name. */
  const unlinked = useRef<DocsPlace | null>(null)
  const linkTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  /** Names the place scrolling settled on in the link, unless reading moved
   * on to another place since. */
  const flush = useRef(() => {})
  flush.current = () => {
    clearTimeout(linkTimer.current)
    if (unlinked.current && samePlace(unlinked.current, place)) link(unlinked.current)
    unlinked.current = null
  }
  /** The section reading scrolled to, which needs no scroll to show. */
  const scrolledTo = useRef<string | null | undefined>(undefined)
  const sections = useMemo(() => (page ? pageSections(page) : []), [page])
  const reading = page ? sectionHeading(page.headings, place.section) : null
  /** Scrolls the section being read to the top. */
  const show = useRef(() => {})
  show.current = () => {
    const target = [...(scroller.current?.querySelectorAll<HTMLElement>("[data-docs-anchor]") ?? [])].find(
      (section) => reading !== null && section.dataset.docsAnchor === reading.anchor
    )
    if (target) target.scrollIntoView({ block: "start" })
    else scroller.current?.scrollTo({ top: 0 })
  }
  const follow = useRef(() => {})
  follow.current = () => {
    const view = scroller.current
    // At the end, the last sections cannot reach the top, so the one opened
    // there stays the place.
    if (!view || view.scrollTop + view.clientHeight >= view.scrollHeight - 1) return
    const top = view.getBoundingClientRect().top + IN_VIEW_OFFSET_PX
    const above = [...view.querySelectorAll<HTMLElement>("[data-docs-anchor]")].filter(
      (section) => section.getBoundingClientRect().top <= top
    )
    const anchor = above.at(-1)?.dataset.docsAnchor
    const heading = sections.find((section) => section.heading.anchor === anchor)?.heading
    const section = heading && heading.level !== PAGE_TITLE_LEVEL ? heading.anchor : null
    if (section === (reading?.anchor ?? null)) return
    scrolledTo.current = section
    unlinked.current = settle(section)
    clearTimeout(linkTimer.current)
    linkTimer.current = setTimeout(() => flush.current(), LINK_AFTER_SCROLL_MS)
  }
  useEffect(() => {
    const view = scroller.current
    if (!view) return
    let frame: number | null = null
    const scrolled = () => {
      frame ??= requestAnimationFrame(() => {
        frame = null
        follow.current()
      })
    }
    // A resize reflows the page, which would scroll another section to the
    // top, as when the panel opens and then widens.
    const resized = new ResizeObserver(() => show.current())
    view.addEventListener("scroll", scrolled, { passive: true })
    resized.observe(view)
    return () => {
      view.removeEventListener("scroll", scrolled)
      resized.disconnect()
      if (frame !== null) cancelAnimationFrame(frame)
      flush.current()
    }
  }, [page])
  useLayoutEffect(() => {
    if (scrolledTo.current === place.section) {
      scrolledTo.current = undefined
      return
    }
    scrolledTo.current = undefined
    show.current()
  }, [page, place.section])
  if (error && (place.doc === null ? !contents : !page)) {
    return (
      <div className="p-6 text-sm" role="alert">
        <p className="text-destructive">{error}</p>
        <a className="text-primary underline" href={siteAddress(place)} target="_blank" rel="noopener noreferrer">
          Read it on caudra.ai
        </a>
      </div>
    )
  }
  if (place.doc === null) {
    if (!contents) return <p className="p-6 text-sm text-muted-foreground">{LOADING}</p>
    return (
      <div ref={scroller} className="h-full overflow-auto p-4 text-sm [--sticky-inset:-1rem]">
        <h2 className="text-lg font-semibold">Caudra docs</h2>
        <p className="text-muted-foreground">The manual that shipped with this build, version {contents.version}.</p>
        {contents.groups.map((group) => (
          <section key={group.label} className="mt-4">
            <Sticky className="-mx-4 -mt-1 px-4 py-1"><h3 className="font-semibold">{group.label}</h3></Sticky>
            <ul className="space-y-1">
              {group.pages.map((listed) => (
                <li key={listed.slug} className={cn(listed.parent !== null && "ml-4")}>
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
    <div className="flex h-full min-h-0 flex-col">
      <p className="shrink-0 truncate border-b px-4 py-1 text-xs text-muted-foreground" data-testid="docs-place">
        {reading && reading.level !== PAGE_TITLE_LEVEL ? `${page.title} › ${reading.title}` : page.title}
      </p>
      <div ref={scroller} className="min-h-0 flex-1 overflow-auto p-4 text-sm" data-testid="docs-reader">
        <LocalImages.Provider value={false}>
          {sections.map(({ heading, text }) => (
            <DocsSection key={heading.anchor} slug={page.slug} heading={heading} text={text} />
          ))}
        </LocalImages.Provider>
      </div>
    </div>
  )
}

/** One section of a page, drawn once per page, since reading on through the
 * sections moves the place on every one it passes. */
const DocsSection = memo(function DocsSection({ slug, heading, text }: { slug: string; heading: DocsHeading; text: string }) {
  return (
    <section data-docs-anchor={heading.anchor} className="group relative scroll-mt-2 [@media(hover:none)]:pr-11">
      <Button
        variant="ghost"
        size="icon-sm"
        className="absolute top-0 right-0 min-h-11 min-w-11 opacity-0 group-hover:opacity-100 focus-visible:opacity-100 [@media(hover:none)]:opacity-100"
        aria-label={`Copy link to ${heading.title}`}
        onClick={() => copyLink({ doc: slug, section: heading.level === PAGE_TITLE_LEVEL ? null : heading.anchor })}
      >
        <LinkIcon />
      </Button>
      <MarkdownDocument text={text} />
    </section>
  )
})

function copyLink(place: DocsPlace) {
  copy(siteAddress(place), DOCS_LINK)
}

/** The page cut at each heading, so the reader can scroll to one. */
function pageSections(page: DocsPage): { heading: DocsHeading; text: string }[] {
  const lines = page.markdown.split("\n")
  return page.headings.map((heading, index) => ({
    heading,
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
