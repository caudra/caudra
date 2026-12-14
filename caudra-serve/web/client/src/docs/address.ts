import type { DocsHeading } from "@/docs/api"

const SITE_DOCS = "https://caudra.ai/docs/"
const DOCS_PATH = "/docs/"
const SLUG = /^[a-z0-9][a-z0-9-]*(\/[a-z0-9][a-z0-9-]*)?$/
const RELEASE_NOTES = "release-notes"
const RELEASE_TAG_PREFIX = "v"
const NOT_ALPHANUMERIC = /[^a-z0-9]+/g
const EDGE_DASHES = /^-|-$/g

/** A place in the docs: a page and one of its sections, or the contents
 * when `doc` is null. */
export interface DocsPlace {
  doc: string | null
  section: string | null
}

export const DOCS_HOME: DocsPlace = { doc: null, section: null }

/** Where `address` points in the docs, given as the site writes it,
 * `https://caudra.ai/docs/<page>/#<section>`, as a path `/docs/<page>/#…`,
 * or bare `<page>#<section>`. The docs root is the contents. Anything else,
 * a deeper path or a query among them, points elsewhere. */
export function docsAddress(address: string): DocsPlace | null {
  const trimmed = address.trim()
  const path = trimmed.startsWith(SITE_DOCS)
    ? trimmed.slice(SITE_DOCS.length)
    : trimmed.startsWith(DOCS_PATH)
      ? trimmed.slice(DOCS_PATH.length)
      : SLUG.test(trimmed.split("#")[0] ?? "")
        ? trimmed
        : null
  if (path === null || path.includes("?")) return null
  const [page = "", section = ""] = path.split("#", 2)
  const slug = page.replace(/\/$/, "")
  if (slug === "") return { doc: null, section: null }
  if (!SLUG.test(slug)) return null
  try {
    return { doc: slug, section: section ? decodeURIComponent(section) : null }
  } catch {
    return null
  }
}

/** `place` on the docs site, the address `docsAddress` reads back. */
export function siteAddress(place: DocsPlace): string {
  if (place.doc === null) return SITE_DOCS
  const page = `${SITE_DOCS}${place.doc}/`
  return place.section === null ? page : `${page}#${encodeURIComponent(place.section)}`
}

/** The Release notes page at `version`'s release, whose heading id is the
 * release tag slugged as the docs build slugs it. With no version, the top
 * of the page. */
export function releaseNotesPlace(version: string | null): DocsPlace {
  const section =
    version === null
      ? null
      : `${RELEASE_TAG_PREFIX}${version}`.toLowerCase().replace(NOT_ALPHANUMERIC, "-").replace(EDGE_DASHES, "")
  return { doc: RELEASE_NOTES, section }
}

/** The heading `section` names, exactly or else ignoring case, as the TUI
 * finds it. A section the page lacks finds no heading, so the page opens at
 * its top. */
export function sectionHeading(headings: DocsHeading[], section: string | null): DocsHeading | null {
  if (section === null) return null
  const folded = section.toLowerCase()
  return (
    headings.find((heading) => heading.anchor === section) ??
    headings.find((heading) => heading.anchor.toLowerCase() === folded) ??
    null
  )
}

export function samePlace(one: DocsPlace, other: DocsPlace): boolean {
  return one.doc === other.doc && one.section === other.section
}

/** `place` as the panel's link carries it, every key set so a move to the
 * contents clears the page. */
export function placeSearch(place: DocsPlace): { doc: string | undefined; section: string | undefined } {
  return { doc: place.doc ?? undefined, section: place.section ?? undefined }
}
