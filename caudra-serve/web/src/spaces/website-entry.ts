import type { Said } from "#web/spaces/entry-field"
import { covering } from "@/spaces/model"
import { alreadyCovers } from "@/spaces/text"

const SCHEME = /^[a-z][a-z\d+.-]*:\/\//i
const PAGE = /^(?:[\w-]+(?:\.[\w-]+)+|localhost|\[[a-f\d:]+\])(?::\d+)?[/?#]/i
const HOST = /^[\p{L}\p{N}._-]+$/u
const IP = /^\[[a-f\d:.]+\]$/
const ANYTHING_BELOW = "*."
const WWW = /^www\.(?=.+\.)/
const LOCAL = "localhost"

/** The website that a link leads to, or null for a text that is no link. */
export function siteOfLink(text: string): string | null {
  const written = text.trim()
  if (/\s/.test(written) || !(SCHEME.test(written) || PAGE.test(written))) return null
  try {
    return new URL(SCHEME.test(written) ? written : `https://${written}`).hostname.replace(/\.$/, "").replace(WWW, "") || null
  } catch {
    return null
  }
}

interface SiteContext {
  /** Whether the list says what is allowed. Else it says what is blocked. */
  only: boolean
  names: string[]
  /** The sites in the list that comes with the field. */
  known: string[]
  /** The website the field got from a pasted link. */
  link: string | null
}

/** What the field says of `text`, and the website it adds, null while it cannot add it. `held` says that the list covers it already. */
export function sayWebsite(text: string, { only, names, known, link }: SiteContext): { said: Said; name: string | null; held?: boolean } {
  const site = text.trim().toLowerCase().replace(/\.$/, "")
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
  const port = /^(.+):\d+$/.exec(site)?.[1]
  if (port && (HOST.test(port) || IP.test(port))) return wrong("A limit covers every port of a website.", port)
  if (/[\s,;]/.test(site)) return wrong("Write one website at a time.")
  if (!(HOST.test(site) || IP.test(site)) || site.includes("..") || !URL.canParse(`https://${site}`)) return wrong("Write a website such as github.com, with letters, digits, dots, dashes or underscores.")
  const holder = names.find((name) => covering("websites", name)(site))
  if (holder !== undefined) return { said: { text: alreadyCovers(holder, site) }, name: null, held: true }
  if (!site.includes(".") && site !== LOCAL && !IP.test(site) && site !== link && !known.includes(site)) {
    if (!known.some((name) => name.includes(site))) return wrong("Write the whole name, such as github.com.")
    return { said: { text: "Pick one below, or write the whole name, such as github.com.", finds: true }, name: null }
  }
  if (link === site) return say(`Taken from your link. Covers all of ${site}, not only this page.`)
  if (WWW.test(site)) {
    const right = site.replace(WWW, "")
    return { said: { text: `${right} also covers addresses without "www".`, fixes: [{ label: `Use ${right}`, take: right }] }, name: site }
  }
  return say(IP.test(site) || /^[\d.]+$/.test(site) ? "Covers every port at this address. Not added yet." : `Covers ${site} and everything below it. Not added yet.`)
}
