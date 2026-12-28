import { useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react"
import { useRouter } from "@tanstack/react-router"
import { issues, sessionIssues, type Issue, type ReviewKind } from "@/attention/issues"
import { useQuotaRisks } from "@/attention/quota"
import { useAppsListing } from "@/headless/use-apps"
import { SELF_NODE } from "@/lib/node"
import { StoreContext, useApp, type AppState } from "@/store"
import { AttentionContext } from "#web/attention/context"
import { attentionIndex, HEADINGS, type Group } from "#web/attention/model"
import { requestQuotaFocus } from "#web/attention/quota-focus"
import { useSidebar } from "#web/components/ui/sidebar"
import { usePageVisible } from "#web/hooks/use-page-visible"
import { isSignedIn } from "#web/lib/server-status"
import { useOpenSession } from "#web/router"
import { useRevealInChat } from "#web/sessions/reveal"

function sessionSelector() {
  let previous: Pick<AppState, "statuses" | "sessions" | "inboxSummary" | "info" | "known"> | undefined
  let rows: Issue[] = []
  return (state: AppState) => {
    const { statuses, sessions, inboxSummary, info, known } = state
    if (previous && statuses === previous.statuses && inboxSummary === previous.inboxSummary && info === previous.info && known === previous.known) {
      const before = previous.sessions
      if (before === sessions) return rows
      const ids = Object.keys(sessions)
      if (ids.length === Object.keys(before).length && ids.every(id => {
        const a = before[id]
        const b = sessions[id]!
        return a && a.asks === b.asks && a.failure === b.failure && !!a.turn === !!b.turn
      })) {
        previous.sessions = sessions
        return rows
      }
    }
    const next = sessionIssues(state)
    previous = { statuses, sessions, inboxSummary, info, known }
    if (next.length !== rows.length || next.some((item, index) => {
      const old = rows[index]
      return old?.kind !== "session" || item.kind !== "session" || item.key !== old.key || item.inbox !== old.inbox || item.reason !== old.reason || item.block !== old.block || JSON.stringify(item.stall) !== JSON.stringify(old.stall)
    })) rows = next
    return rows
  }
}

function Announcements({ groups }: { groups: Group[] }) {
  const previous = useRef<Group[]>([])
  const [message, setMessage] = useState("")
  useEffect(() => {
    const added = groups.filter(group => group.priority !== "risk" && group.total > (previous.current.find(old => old.id === group.id)?.total ?? 0))
    previous.current = groups
    setMessage(added.map(group => `${HEADINGS[group.priority]}: ${group.label}`).join(". "))
  }, [groups])
  return <span aria-live="polite" className="sr-only">{message}</span>
}

export function AttentionProvider({ show, close, review, children }: {
  show: (group?: string) => void; close: () => void; review: (kind: ReviewKind) => void; children: ReactNode
}) {
  const router = useRouter()
  const session = useOpenSession()
  const reveal = useRevealInChat()
  const store = useContext(StoreContext)!
  const { setOpenMobile } = useSidebar()
  const visible = usePageVisible()
  const signedIn = useApp(isSignedIn)
  const online = useApp(state => state.connection === "online")
  const live = useApp(state => state.statusLive)
  const active = online && visible
  const follow = useApp(state => state.followInboxSummary)
  const inbox = useApp(state => state.inboxSummary)
  const inboxState = useApp(state => state.inboxSummaryState)
  useEffect(() => {
    if (active) return follow()
  }, [active, follow])
  const sessions = useApp(useMemo(sessionSelector, []))
  const { listing, error } = useAppsListing(active)
  const { risks, logins, state: quotaState } = useQuotaRisks(active)
  const index = useMemo(() => attentionIndex(signedIn ? issues(sessions, inbox, listing, risks, logins) : []), [signedIn, sessions, inbox, listing, risks, logins])
  const states = [inboxState, quotaState]
  const status = !online ? "Offline. Showing last known issues."
    : error || states.includes("unavailable") || states.includes("stale") ? "Some sources are unavailable. This list may be incomplete."
    : !live || !listing || states.includes("checking") ? "Checking for other issues…" : null
  function overview(group?: string) {
    setOpenMobile(false)
    show(group)
  }
  function visit(issue: Issue) {
    setOpenMobile(false)
    if (issue.kind === "review") return review(issue.review)
    close()
    if (issue.kind === "session") {
      const { known, open } = store.getState()
      const row = known[issue.id]
      if (!row) session(issue.id)
      else if (issue.stall?.subagent) reveal(row, { kind: "subagent", id: issue.stall.subagent.id })
      else open(row)
      return
    }
    if (issue.kind === "app") return void router.navigate({ to: "/hub/apps/$name", params: { name: issue.name } })
    // The hub signs in to its own accounts on its Providers page.
    const account = issue.kind === "quota" ? issue.risk : { ...issue.login, node: issue.login.node === SELF_NODE ? null : issue.login.node }
    requestQuotaFocus(account)
    if (account.node === null) void router.navigate({ to: "/hub/providers" })
    else void router.navigate({ to: "/nodes/$node/providers", params: { node: account.node } })
  }
  return (
    <AttentionContext.Provider value={{ ...index, risks, overview, visit, status, connected: true }}>
      <Announcements groups={index.groups} />
      {children}
    </AttentionContext.Provider>
  )
}
