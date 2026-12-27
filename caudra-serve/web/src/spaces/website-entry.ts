import type { Said } from "#web/spaces/entry-field"

const SCHEME = /^[a-z][a-z\d+.-]*:\/\//i
const PAGE = /^[\w-]+(?:\.[\w-]+)+(?::\d+)?\//
const HOST = /^[a-z\d](?:[a-z\d-]*[a-z\d])?(?:\.[a-z\d](?:[a-z\d-]*[a-z\d])?)*$/
const ANYTHING_BELOW = "*."
const WWW = /^www\.(?=.+\.)/
const LOCAL = "localhost"

/** The website that a link leads to, or null for a text that is no link. */
export function siteOfLink(text: string): string | null {
  const written = text.trim()
  if (/\s/.test(written) || !(SCHEME.test(written) || PAGE.test(written))) return null
  try {
    return new URL(SCHEME.test(written) ? written : `https://${written}`).hostname.replace(WWW, "") || null
  } catch {
    return null
  }
}

/** Whether a limit that names `site` holds for `other` too. */
const covers = (site: string, other: string) => other === site || other.endsWith(`.${site}`)

export interface SiteContext {
  /** Whether the list says what is allowed. Else it says what is blocked. */
  only: boolean
  names: string[]
  /** The sites in the list that comes with the field. */
  known: string[]
  /** The website the field got from a pasted link. */
  link: string | null
  /** The websites that a space around this one blocks. */
  above: { space: string; names: string[] }[]
}

/** What the field says of `text`, and the website it adds, null while it cannot add it. `held` says that the list covers it already. */
export function sayWebsite(text: string, { only, names, known, link, above }: SiteContext): { said: Said; name: string | null; held?: boolean } {
  const site = text.trim().toLowerCase()
  const say = (text: string) => ({ said: { text }, name: site })
  const wrong = (text: string, right?: string | null) => ({ said: { text, wrong: true, ...(right && { fixes: [{ label: `Use ${right}`, take: right }] }) }, name: null })
  if (site === "") {
    if (names.length > 0) return { said: { text: "Paste a link or type a website. github.com also covers docs.github.com." }, name: null }
    return { said: { text: only ? "Nothing is picked yet, so agents here could open no website at all." : "Nothing is picked yet, so this blocks no website." }, name: null }
  }
  if (site.startsWith(ANYTHING_BELOW)) {
    const right = site.slice(ANYTHING_BELOW.length)
    return HOST.test(right) ? wrong(`Leave out "${ANYTHING_BELOW}" because ${right} already covers everything below it.`, right) : wrong("Write a website such as github.com.")
  }
  const linked = siteOfLink(site)
  if (linked !== null) return wrong("A limit covers a whole website, not one page of it.", linked)
  const [host = "", port] = site.split(":")
  if (port !== undefined) return wrong("A limit covers every port of a website.", HOST.test(host) ? host : null)
  if (!HOST.test(site)) return wrong("Write a website such as github.com, with letters, digits, dots and dashes.")
  if (!site.includes(".") && site !== LOCAL) {
    const right = known.find((name) => name.startsWith(`${site}.`))
    return { said: { text: "Pick one below, or write the whole name, such as github.com.", ...(right !== undefined && { fixes: [{ label: `Use ${right}`, take: right }] }) }, name: null }
  }
  const cover = names.find((name) => covers(name, site))
  if (cover !== undefined) return { said: { text: cover === site ? `${site} is in the list already.` : `${cover} is in the list and covers this already.` }, name: null, held: true }
  const blocker = above.find((level) => level.names.some((name) => covers(name, site)))
  if (blocker) return say(only ? `${blocker.space} blocks ${site}, so it stays blocked here too.` : `${blocker.space} blocks ${site} already.`)
  if (link === site) return say(`Taken from your link. Covers all of ${site}, not only this page.`)
  if (WWW.test(site)) {
    const right = site.replace(WWW, "")
    return { said: { text: `Covers only addresses that start with "www". ${right} covers them all.`, fixes: [{ label: `Use ${right}`, take: right }] }, name: site }
  }
  return say(`Covers ${site} and everything below it. Not added yet.`)
}
