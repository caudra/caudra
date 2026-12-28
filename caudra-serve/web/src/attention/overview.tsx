import { ChevronRightIcon } from "lucide-react"
import type { Issue } from "@/attention/issues"
import { HEALTH, reasonText } from "@/apps/text"
import { nodeOf } from "@/lib/node"
import { ATTENTION_LABELS } from "@/sessions/organization"
import { stallText, weekdayTime } from "@/sessions/stall"
import { loginEndText } from "@/provider-accounts/usage"
import { sessionSpace } from "@/spaces/scope"
import { machineLabel, useApp } from "@/store"
import { TONES, useAttention } from "#web/attention/context"
import { groupLabel, HEADINGS, NEEDS_YOU, PRIORITIES, remaining } from "#web/attention/model"
import { Sticky } from "#web/components/surfaces/sticky"
import { Sheet, SheetBody, SheetContent, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { appPlace, placeText } from "#web/spaces/switch"

const BLOCKS: Record<string, string> = { permission: "Permission", auth: "Sign in", question: "Question", secret: "Secret", plan: "Plan review", provider: "Provider" }

function SessionTitle({ id }: { id: string }) {
  const known = useApp(state => state.known[id])
  const title = useApp(state => state.sessions[id]?.title)
  const machine = useApp(state => machineLabel(state, nodeOf(state.statuses[id] ?? state.known[id])))
  const space = useApp(state => state.statuses[id] || state.known[id] ? placeText(state.spaces, sessionSpace(state, { id, space: known?.space })) : null)
  const cwd = useApp(state => state.sessions[id]?.cwd)
  return <>{known?.title || title || id}<span className="block text-xs text-muted-foreground">{[machine, space, known?.cwd ?? cwd].filter(Boolean).join(" · ")}</span></>
}

function AppDetail({ name, reason }: Pick<Extract<Issue, { kind: "app" }>, "name" | "reason">) {
  const space = useApp(state => appPlace(state, name))
  return [space, reason && reasonText(reason).title].filter(Boolean).join(" · ")
}

function details(issue: Issue) {
  switch (issue.kind) {
    case "session": return { title: <SessionTitle id={issue.id} />, detail: issue.reason === "provider" && stallText(issue.stall), action: BLOCKS[issue.block ?? ""] ?? ATTENTION_LABELS[issue.reason] }
    case "review": return { title: groupLabel(issue, issue.count), action: "Review" }
    case "app": return { title: issue.name, detail: <AppDetail name={issue.name} reason={issue.reason} />, action: HEALTH[issue.health].label }
    case "login": {
      const { login } = issue
      return { title: [login.providerName, login.account, login.machineLabel].filter(Boolean).join(" · "), detail: `${loginEndText(login)} · ${weekdayTime(login.endsAt)}`, action: "Sign in again" }
    }
    case "quota": {
      const risk = issue.risk
      const detail = [risk.window, risk.spent && "Below switch threshold", risk.resetsAt && `Resets ${weekdayTime(risk.resetsAt)}`,
        risk.observedAt && `${risk.stale ? "Last known" : "Checked"} ${weekdayTime(risk.observedAt)}`].filter(Boolean).join(" · ")
      return { title: [risk.providerName, risk.account, risk.machineLabel].filter(Boolean).join(" · "), detail, action: remaining(risk) }
    }
  }
}

export function OverviewSheet({ filter, close, onCloseAutoFocus }: { filter: string | null; close: () => void; onCloseAutoFocus: (event: Event) => void }) {
  const { groups, total, overview, visit, status } = useAttention()
  const shown = groups.filter(group => !filter || group.id === filter)
  return (
    <Sheet open onOpenChange={open => { if (!open) close() }}>
      <SheetContent aria-describedby={undefined} onCloseAutoFocus={onCloseAutoFocus} data-testid="needs-you-overview" className="gap-0 data-[side=right]:w-full sm:data-[side=right]:max-w-lg">
        <SheetHeader>
          <SheetTitle>{NEEDS_YOU} · {total}</SheetTitle>
          {filter && <button type="button" className="self-start text-sm underline pointer-coarse:min-h-11" onClick={() => overview()}>Show all</button>}
        </SheetHeader>
        <SheetBody className="flex flex-col gap-5">
          {status && <p role="status" className="text-sm text-muted-foreground">{status}</p>}
          {!shown.length && !status && <p role="status">{filter ? "Nothing left in this group." : "Nothing needs your attention."}</p>}
          {PRIORITIES.map(priority => {
            const rows = shown.filter(group => group.priority === priority).flatMap(group => group.items)
            if (!rows.length) return null
            return (
              <section key={priority}>
                <Sticky className="-mx-4 px-6 pb-1"><h3 className="text-xs font-medium text-muted-foreground">{HEADINGS[priority]}</h3></Sticky>
                {rows.map(issue => {
                  const { title, detail, action } = details(issue)
                  return (
                    <button type="button" key={issue.key} className="flex min-h-11 w-full items-center gap-2 rounded-md p-2 text-left text-sm hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring" onClick={() => visit(issue)}>
                      <span className="min-w-0 flex-1 break-words">{title}{detail && <span className="block text-xs text-muted-foreground">{detail}</span>}</span>
                      <span className={`text-xs font-medium ${TONES[priority]}`}>{action}</span><ChevronRightIcon className="size-4 shrink-0 text-muted-foreground" />
                    </button>
                  )
                })}
              </section>
            )
          })}
        </SheetBody>
      </SheetContent>
    </Sheet>
  )
}
