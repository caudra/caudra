import { createContext, type MouseEvent } from "react"

import { docsAddress, type DocsPlace } from "@/docs/address"

const DOCS_LINK = /^(https:\/\/caudra\.ai)?\/docs\//

/** Opens a place in the Docs panel. Absent outside the workspace, where a
 * docs link opens the site instead. */
export const DocsLinks = createContext<((place: DocsPlace) => void) | null>(null)

/** The event that asks an open Docs panel to focus its search. */
export const SEARCH_REQUESTED = "caudra:docs-search"
let searchRequested = false

/** Asks the Docs panel to focus its search, now if it is open, or once it
 * opens. */
export function requestDocsSearch() {
  searchRequested = true
  window.dispatchEvent(new Event(SEARCH_REQUESTED))
}

/** Whether a search was asked for since the last call. */
export function takeSearchRequest(): boolean {
  const requested = searchRequested
  searchRequested = false
  return requested
}

/** Follows a plain click on a link to the docs in the Docs panel. A click
 * with a modifier, or with another button, opens the site as a link does. */
export function followDocsLink(event: MouseEvent, href: string, open: ((place: DocsPlace) => void) | null) {
  if (open === null || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return
  const place = docsLinkPlace(href)
  if (place === null) return
  event.preventDefault()
  open(place)
}

/** The docs page `href` links to, or null for a link elsewhere. A bare word is a relative link,
 * never a docs page. */
export function docsLinkPlace(href: string): DocsPlace | null {
  return DOCS_LINK.test(href.trim()) ? docsAddress(href) : null
}
