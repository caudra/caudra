import { createContext, useContext, useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react"

import type { QuotaRisk } from "@/attention/quota"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { useReducedMotion } from "#web/hooks/use-reduced-motion"

/** The scope of the hub's Providers page, where a risk names no node. */
export const HUB_PAGE = "hub-page"
export const REFRESH_READING = "Refresh"
export const LAST_KNOWN_READING = "This is the last known reading. Refresh to read the quota again."
export const accountGone = (account: string, provider: string) => `${provider} no longer lists ${account} here.`
export const providerGone = (account: string, provider: string) => `This page no longer lists ${provider}, so it cannot show ${account}.`
export const accountsUnread = (account: string) => `Caudra could not read the accounts here, so it cannot show ${account}.`
/** The ring around the account or group asked for. */
export const FOCUSED_RING = "ring-2 ring-amber-500/60 outline-none"
/** How long a request waits for its page, so one a guard held back never moves focus on a later visit. */
const REQUEST_EXPIRES_MS = 30_000
const FOCUS_MARK = "[data-quota-focus]"
const FOCUS_ATTRIBUTES = { tabIndex: -1, "data-quota-focus": "" } as const
type FocusAttributes = Partial<typeof FOCUS_ATTRIBUTES>
const UNFOCUSED: FocusAttributes = {}

/** Where a page stands on the account asked for: listed, only its provider listed, neither, or not read. */
export type QuotaFound = "account" | "provider" | "missing" | "unread"

interface QuotaFocus {
  scope: string
  provider: string
  providerName: string
  account: string
  window: string | null
  stale: boolean
  requestedAt: number
}

interface FocusState {
  target: QuotaFocus
  found: QuotaFound | null
  /** Reads the accounts again and drops the stale note, null once the reader asked. */
  readAgain: (() => void) | null
}

let requested: QuotaFocus | null = null
const watchers = new Set<() => void>()
const FocusContext = createContext<FocusState | null>(null)

function ask(next: QuotaFocus | null) {
  requested = next
  for (const watcher of watchers) watcher()
}

function watch(watcher: () => void) {
  watchers.add(watcher)
  return () => {
    watchers.delete(watcher)
  }
}

type FocusRequest = Pick<QuotaRisk, "node" | "provider" | "providerName" | "account"> & Partial<Pick<QuotaRisk, "machines" | "window" | "stale">>

/** Asks the page `risk` leads to to show its account once: the hub's Providers page when no node owns it, else the
 * owning node's. Call it right before navigating there. A later request replaces it. */
export function requestQuotaFocus(risk: FocusRequest): void {
  const account = risk.node === null ? risk.account : (risk.machines?.find((machine) => machine.node === risk.node)?.account ?? risk.account)
  ask({ scope: risk.node ?? HUB_PAGE, provider: risk.provider, providerName: risk.providerName, account, window: risk.window ?? null, stale: risk.stale ?? false, requestedAt: Date.now() })
}

/**
 * Takes a focus request for `scope` once, then scrolls to and focuses what `find` says the page lists of it: the
 * account, else its provider with why the account is missing, else a notice over `children`. `find` answers null
 * while the accounts load. `refresh` reads them again.
 */
export function QuotaFocusScope({ scope, find, refresh, children }: { scope: string; find: (provider: string, account: string) => QuotaFound | null; refresh: () => void; children: ReactNode }) {
  const asked = useSyncExternalStore(watch, () => requested)
  const [target, setTarget] = useState<QuotaFocus | null>(null)
  const [readAgain, setReadAgain] = useState(false)
  const shown = useRef<QuotaFound | null>(null)
  const container = useRef<HTMLDivElement>(null)
  const reduced = useReducedMotion()
  useEffect(() => {
    if (asked?.scope !== scope) return
    ask(null)
    if (Date.now() - asked.requestedAt > REQUEST_EXPIRES_MS) return
    shown.current = null
    setReadAgain(false)
    setTarget(asked)
  }, [asked, scope])
  const found = target && find(target.provider, target.account)
  useEffect(() => {
    if (found === null || shown.current === found) return
    const element = container.current?.querySelector<HTMLElement>(FOCUS_MARK)
    if (!element) return
    shown.current = found
    element.scrollIntoView({ block: "center", behavior: reduced ? "auto" : "smooth" })
    element.focus({ preventScroll: true })
  }, [found, target, reduced])
  const reread = () => {
    setReadAgain(true)
    refresh()
  }
  return (
    <FocusContext value={target && { target, found, readAgain: readAgain ? null : reread }}>
      <div ref={container} className="contents">
        {target && (found === "missing" || found === "unread") && (
          <Notice tone="warning" {...FOCUS_ATTRIBUTES} data-testid="quota-focus-missing" action={<RefreshAction refresh={refresh} />}>
            {found === "missing" ? providerGone(target.account, target.providerName) : accountsUnread(target.account)}
          </Notice>
        )}
        {children}
      </div>
    </FocusContext>
  )
}

function RefreshAction({ refresh }: { refresh: () => void }) {
  return <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={refresh}>{REFRESH_READING}</Button>
}

/** Whether `account` of `provider` is the account asked for, the window that limits it, the attributes that let the
 * scope focus its row, and a note while its reading is only the last known one. */
export function useQuotaFocusAccount(provider: string, account: string): { focused: boolean; window: string | null; attributes: FocusAttributes; note: ReactNode } {
  const focus = useContext(FocusContext)
  if (focus?.found !== "account" || focus.target.provider !== provider || focus.target.account !== account) return { focused: false, window: null, attributes: UNFOCUSED, note: null }
  const { readAgain, target } = focus
  const note = target.stale && readAgain && <Notice tone="warning" data-testid="quota-focus-stale" action={<RefreshAction refresh={readAgain} />}>{LAST_KNOWN_READING}</Notice>
  return { focused: true, window: target.window, attributes: FOCUS_ATTRIBUTES, note: note || null }
}

/** The attributes that let the scope focus `provider`'s group, and why, once the page lists the provider but no
 * longer the account asked for. */
export function useQuotaFocusPool(provider: string): { focused: boolean; attributes: FocusAttributes; note: ReactNode } {
  const focus = useContext(FocusContext)
  if (focus?.found !== "provider" || focus.target.provider !== provider) return { focused: false, attributes: UNFOCUSED, note: null }
  return { focused: true, attributes: FOCUS_ATTRIBUTES, note: <Notice tone="warning" data-testid="quota-focus-gone">{accountGone(focus.target.account, focus.target.providerName)}</Notice> }
}
