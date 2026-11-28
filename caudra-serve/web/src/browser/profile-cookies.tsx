import { useState } from "react"
import type { CookieReport, DomainCookies } from "@/browser/schema"
import { errorMessage } from "@/lib/error-message"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"

export const IMPORT_COOKIES = "Import cookies"
export const COOKIE_SOURCE = "Cookie source"
export const COOKIE_DOMAINS = "Domains"
export const COOKIE_COUNTS = "Cookies per domain"
export const PREVIEW = "Preview"
export const IMPORT = "Import"
export const NO_COOKIES_CHOSEN = "Pick at least one domain with cookies."
const COOKIES_HELP = "Copies the cookies of the domains you name, and of their subdomains, from a Chrome, Edge or Brave profile directory, a cookies.txt file, or a JSON export on the machine that runs Caudra. Every project that uses the profile shares them."
const SOURCE_PLACEHOLDER = "/home/you/.config/google-chrome/Default"
const DOMAINS_PLACEHOLDER = "example.com, example.org"
const SEPARATOR = ", "

type Props = {
  /** The profile the cookies go into, `null` for the project's own. */
  profile: string | null
  preview: (from: string, domains: string[]) => Promise<CookieReport>
  run: (from: string, domains: string[], declined: string[]) => Promise<CookieReport>
  close: () => void
}

/** The domains a field lists, split on commas and spaces. */
export function domainsOf(text: string) {
  return [...new Set(text.split(/[\s,]+/).filter(Boolean))]
}

/** One domain's counts, never a value, and what was skipped and why. */
export function describeDomain(domain: DomainCookies, imported: boolean) {
  const skipped = ([
    [domain.expired, "expired"],
    [domain.undecryptable, "undecryptable"],
    [domain.unsupported, "unsupported"],
    [domain.refused, "refused by the browser"],
  ] as const).filter(([count]) => count > 0).map(([count, why]) => `${count} ${why}`)
  const line = `${domain.domain}: ${domain.cookies} cookies ${imported ? "imported" : "to import"}`
  return skipped.length ? `${line} (skipped ${skipped.join(SEPARATOR)})` : line
}

/** Imports cookies into a profile in two steps: a preview counts them per domain, then only the domains the user ticks go in. */
export function ProfileCookies({ profile, preview, run, close }: Props) {
  const [from, setFrom] = useState("")
  const [domains, setDomains] = useState("")
  const [previewed, setPreviewed] = useState<CookieReport | null>(null)
  const [chosen, setChosen] = useState<string[]>([])
  const [imported, setImported] = useState<CookieReport | null>(null)
  const [busy, setBusy] = useState(false)
  const [refusal, setRefusal] = useState<string | null>(null)
  const attempt = async (step: () => Promise<void>) => {
    setBusy(true)
    setRefusal(null)
    try {
      await step()
    } catch (error) {
      setRefusal(errorMessage(error))
    }
    setBusy(false)
  }
  const edit = (change: () => void) => {
    change()
    setPreviewed(null)
    setChosen([])
  }
  const count = () =>
    attempt(async () => {
      const report = await preview(from.trim(), domainsOf(domains))
      setPreviewed(report)
      setChosen(report.domains.filter((domain) => domain.cookies > 0).map((domain) => domain.domain))
    })
  const declined = () => previewed!.domains.map((domain) => domain.domain).filter((domain) => !chosen.includes(domain))
  const write = () => attempt(async () => setImported(await run(from.trim(), chosen, declined())))
  const target = profile === null ? "this project's own profile" : `profile ${profile}`
  const report = imported ?? previewed
  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <DialogContent className="browser-dialog">
        <form
          data-testid="browser-cookies"
          onSubmit={(event) => {
            event.preventDefault()
            if (imported) close()
            else if (previewed) void write()
            else void count()
          }}
        >
          <DialogHeader>
            <DialogTitle>{IMPORT_COOKIES}</DialogTitle>
            <DialogDescription>{`${COOKIES_HELP} They go into ${target}.`}</DialogDescription>
          </DialogHeader>
          <DialogBody>
            <Input
              aria-label={COOKIE_SOURCE}
              placeholder={SOURCE_PLACEHOLDER}
              value={from}
              disabled={busy || imported !== null}
              onChange={(event) => edit(() => setFrom(event.target.value))}
              autoCapitalize="none"
              autoCorrect="off"
              autoComplete="off"
              spellCheck={false}
            />
            <Input
              aria-label={COOKIE_DOMAINS}
              placeholder={DOMAINS_PLACEHOLDER}
              value={domains}
              disabled={busy || imported !== null}
              onChange={(event) => edit(() => setDomains(event.target.value))}
              autoCapitalize="none"
              autoCorrect="off"
              autoComplete="off"
              spellCheck={false}
            />
            {report && (
              <ul className="flex flex-col gap-1 text-sm" aria-label={COOKIE_COUNTS}>
                {report.domains.map((domain) => (
                  <li key={domain.domain}>
                    {imported ? (
                      describeDomain(domain, true)
                    ) : (
                      <label className="flex items-center gap-2">
                        <input
                          type="checkbox"
                          checked={chosen.includes(domain.domain)}
                          disabled={busy || domain.cookies === 0}
                          onChange={(event) =>
                            setChosen((shown) =>
                              event.target.checked ? [...shown, domain.domain] : shown.filter((name) => name !== domain.domain)
                            )
                          }
                        />
                        {describeDomain(domain, false)}
                      </label>
                    )}
                  </li>
                ))}
              </ul>
            )}
            {report?.notes.map((note) => (
              <p key={note} className="text-xs text-muted-foreground">{note}</p>
            ))}
            {previewed && !imported && chosen.length === 0 && (
              <p className="text-xs text-muted-foreground">{NO_COOKIES_CHOSEN}</p>
            )}
            {refusal && (
              <p role="alert" className="text-sm text-destructive">
                {refusal}
              </p>
            )}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={close}>
              {imported ? "Done" : "Cancel"}
            </Button>
            {!imported && (
              <Button
                type="submit"
                disabled={busy || from.trim() === "" || domainsOf(domains).length === 0 || (previewed !== null && chosen.length === 0)}
              >
                {previewed ? IMPORT : PREVIEW}
              </Button>
            )}
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
