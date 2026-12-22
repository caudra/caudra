import { useId, useState } from "react"
import { cn } from "cn"
import { LoaderCircleIcon, ShieldAlertIcon, ShieldBanIcon, ShieldCheckIcon, type LucideIcon } from "lucide-react"

import type { Computer, ComputerRefusal } from "@/computers/api"
import {
  AFFECTED,
  appliedText,
  APPLY,
  APPLYING,
  applyToText,
  BLOCK_NOW,
  BLOCKING,
  CANCEL,
  CHANGED_ELSEWHERE,
  changeLines,
  CHANGES,
  DONE,
  firewallLabel,
  firewallOutdated,
  firewallSummary,
  followerProblem,
  followersOf,
  LOADING_FIREWALLS,
  MACHINE_OFFLINE,
  NO_CHANGES,
  NOT_OFFLINE_ONLY,
  OWN_RULES,
  PROFILE_CHANGED,
  profileOption,
  profileReview,
  REVIEW,
  RULES_FROM,
  samePolicy,
  sharedText,
  sheetTitle,
  sourceOf,
  startsFollowing,
  stopsFollowing,
  targetOf,
  TRY_AGAIN,
  UNREACHABLE_FIREWALL,
  UNSUPPORTED_TARGET,
  outcomeOf,
  type FirewallChange,
  type FirewallPolicy,
  type FirewallProfile,
  type FirewallsRead,
  type FirewallSummary,
  type FirewallView,
} from "@/computers/firewall"
import { EDIT_ON_HUB, HUB_COPY, HUB_GROUP, hubOriginOf, LOCAL_GROUP, MANAGED_ELSEWHERE, SOURCE_DETAILS, SOURCE_LABELS } from "@/computers/hub-firewall"
import { useNodeFirewalls } from "@/headless/use-firewalls"
import { useHubFirewall } from "@/headless/use-hub-firewall"
import type { NodeId } from "@/lib/node"
import { isComputerRefusal, machineLabel, nodeComputers, nodeFirewalls, nodeOffline, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Select, SelectContent, SelectGroup, SelectItem, SelectLabel, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { useEditOnHub } from "./address"
import { Checker, Limits, MODE_ICON, PolicyEditor, RefusalNotice, useAccessReview } from "./firewall-rules"
import { FailedRead } from "./parts"

const OWN = "own"

/** How the firewall of `computer` stands on `node` as last read, and whether a change to it is on its way. */
export function useFirewallOf(node: NodeId, computer: Computer): { view: FirewallView | undefined; summary: FirewallSummary; applying: boolean } {
  const view = useApp((state) => {
    const { catalog, error } = nodeFirewalls(state, node)
    return !error && !nodeOffline(state, node) && catalog?.state === "ready" ? catalog.computers.find((candidate) => candidate.id === computer.id && (!computer.lifecycle || candidate.boot === computer.lifecycle.boot)) : undefined
  })
  const applying = useApp((state) => nodeFirewalls(state, node).applying.includes(computer.id))
  const read = useApp((state): FirewallsRead => {
    const { catalog, error } = nodeFirewalls(state, node)
    return error || nodeOffline(state, node) ? "failed" : catalog?.state ?? "reading"
  })
  return { view, summary: firewallSummary(view, computer.network, read), applying }
}

function summaryIcon(summary: FirewallSummary, applying: boolean): LucideIcon {
  if (applying) return LoaderCircleIcon
  if (summary.tone === "error") return ShieldAlertIcon
  return summary.mode ? MODE_ICON[summary.mode] : ShieldCheckIcon
}

/** A computer's firewall in a word, which opens its sheet while its machine is `reachable`, and otherwise only shows what
 * was last read. */
export function FirewallButton({ node, computer, reachable, className }: { node: NodeId; computer: Computer; reachable: boolean; className?: string }) {
  const [open, setOpen] = useState(false)
  const { summary, applying, view } = useFirewallOf(node, computer)
  const Icon = summaryIcon(summary, applying)
  const label = applying ? APPLYING : summary.label
  if (!reachable) return <StatusPill size="sm" tone={summary.tone} icon={Icon} label={label} title={UNREACHABLE_FIREWALL} aria-label={`${firewallLabel(computer.name, summary)}. ${UNREACHABLE_FIREWALL}`} data-testid="computer-firewall" data-status={view?.status ?? "unread"} />
  return (
    <>
      <Button
        type="button"
        size="xs"
        variant="outline"
        className={cn("max-w-full pointer-coarse:min-h-11", summary.tone === "error" && "border-destructive/40 text-destructive", summary.tone === "warn" && "border-amber-500/40 text-amber-700 dark:text-amber-400", className)}
        aria-label={firewallLabel(computer.name, { ...summary, label })}
        title={summary.detail || undefined}
        onClick={() => setOpen(true)}
        data-testid="computer-firewall"
        data-status={view?.status ?? "unread"}
      >
        <Icon aria-hidden className={cn(applying && "animate-spin motion-reduce:animate-none")} />
        <span className="truncate">{label}</span>
      </Button>
      {open && <FirewallSheet node={node} name={computer.name} close={() => setOpen(false)} />}
    </>
  )
}

/** The firewall of a computer in its desktop's header, which opens its sheet. */
export function DesktopFirewall({ node, computer, opened }: { node: NodeId; computer: Computer; opened: () => void }) {
  const [open, setOpen] = useState(false)
  const { summary, applying } = useFirewallOf(node, computer)
  const Icon = summaryIcon(summary, applying)
  const label = firewallLabel(computer.name, applying ? { ...summary, label: APPLYING } : summary)
  return (
    <>
      <button
        type="button"
        className={cn("browser-button", summary.tone === "error" && "text-destructive")}
        aria-label={label}
        title={label}
        onClick={() => {
          opened()
          setOpen(true)
        }}
        data-testid="desktop-firewall"
      >
        <Icon className={cn(applying && "animate-spin motion-reduce:animate-none")} />
        <span className="browser-label">{applying ? APPLYING : summary.label}</span>
      </button>
      {open && <FirewallSheet node={node} name={computer.name} close={() => setOpen(false)} />}
    </>
  )
}

/** Where the sheet's edit goes: this computer's own rules, or a profile, which it may start using. */
type Source = typeof OWN | number

/** The firewall of computer `name` on `node`, as a sheet: what is in force, the mode and destinations to change, a checker,
 * and the emergency block. */
export function FirewallSheet({ node, name, close }: { node: NodeId; name: string; close: () => void }) {
  const returnFocus = useFocusReturn(true)
  const offline = useApp((state) => nodeOffline(state, node))
  const machine = useApp((state) => machineLabel(state, node)) ?? node
  const computer = useApp((state) => nodeComputers(state, node).listing?.find((listed) => listed.name === name))
  const [opened] = useState(computer)
  const { catalog, error } = useNodeFirewalls(node, !offline)
  const refresh = useApp((state) => state.refreshFirewalls)
  const view = catalog?.state === "ready" ? catalog.computers.find((candidate) => candidate.id === computer?.id) : undefined
  const changed = !opened || opened.id !== computer?.id || opened.lifecycle?.boot !== computer.lifecycle?.boot || (opened.lifecycle && view?.boot !== opened.lifecycle.boot)
  return (
    <Sheet open onOpenChange={(next) => { if (!next) close() }}>
      <SheetContent onCloseAutoFocus={returnFocus} className="gap-0 pt-[env(safe-area-inset-top)] data-[side=right]:w-full data-[side=right]:sm:max-w-lg" data-testid="firewall-sheet">
        <SheetHeader className="border-b">
          <SheetTitle>{sheetTitle(name)}</SheetTitle>
          <SheetDescription>{machine}</SheetDescription>
        </SheetHeader>
        {offline && <SheetBody className="py-4"><Notice tone="warning" data-testid="firewall-machine-offline">{MACHINE_OFFLINE}</Notice></SheetBody>}
        {!offline && error && <SheetBody className="py-4"><FailedRead refusal={error} retry={() => void refresh(node)} data-testid="firewall-failed" /></SheetBody>}
        {!offline && !error && catalog?.state === "outdated" && <SheetBody className="py-4"><Notice tone="warning" data-testid="firewall-outdated">{firewallOutdated(machine)}</Notice></SheetBody>}
        {!offline && !error && catalog === null && <SheetBody className="py-4"><p role="status" className="text-sm text-muted-foreground">{LOADING_FIREWALLS}</p></SheetBody>}
        {!offline && !error && catalog?.state === "ready" && (changed || !view) && <SheetBody className="py-4"><Notice tone="warning" role="alert">This computer changed. Close the firewall and reopen it to review the current rules.</Notice></SheetBody>}
        {!offline && !error && catalog?.state === "ready" && view && computer && !changed && (
          <FirewallEditor key={view.id} node={node} machine={machine} computer={computer} view={view} profiles={catalog.profiles} views={catalog.computers} close={close} />
        )}
      </SheetContent>
    </Sheet>
  )
}

/** The policy `view` holds, else what its network was set to before firewalls. */
function savedPolicy(view: FirewallView, computer: Computer): FirewallPolicy {
  return view.policy ?? { version: 1, mode: computer.network === "none" ? "offline" : "internet", rules: [] }
}

/** Whether `next` is a later state of the same boot than `base`, which only someone else's change makes. */
function movedOn(base: FirewallView, next: FirewallView): boolean {
  return next.boot !== base.boot || (next.revision ?? 0) > (base.revision ?? 0)
}

function StateLine({ view, computer, machine, applying }: { view: FirewallView; computer: Computer; machine: string; applying: boolean }) {
  const summary = firewallSummary(view, computer.network, "ready")
  if (applying) {
    return (
      <p role="status" className="flex items-center gap-1.5 text-xs text-muted-foreground" data-testid="firewall-state" data-state="applying">
        <LoaderCircleIcon aria-hidden className="size-3.5 animate-spin motion-reduce:animate-none" />
        {`Waiting for ${machine} to confirm which rules are in force.`}
      </p>
    )
  }
  if (view.status === "unknown") return <Notice tone="danger" role="alert" data-testid="firewall-unknown"><ServerText message={summary.detail} /></Notice>
  if (view.status === "busy" || view.status === "disabled" || view.status === "legacy") return <Notice tone={view.status === "legacy" ? "warning" : "info"} data-testid="firewall-state" data-state={view.status}>{summary.detail}</Notice>
  const Icon = summary.mode ? MODE_ICON[summary.mode] : ShieldCheckIcon
  const text = view.status === "live" ? `${summary.label} is in force. ${machine} confirmed it.` : `${summary.label} is saved. It applies when ${computer.name} starts.`
  return (
    <p className="flex items-center gap-1.5 text-xs text-muted-foreground" data-testid="firewall-state" data-state={view.status}>
      <Icon aria-hidden className="size-3.5" />
      {text}
    </p>
  )
}

export function ResultList({ results, label }: { results: FirewallView[]; label: string }) {
  return (
    <ul aria-label={label} className="flex flex-col divide-y rounded-lg border" data-testid="firewall-results">
      {results.map((result) => {
        const outcome = outcomeOf(result)
        return (
          <li key={result.id} className="flex min-h-11 flex-wrap items-center gap-x-2 gap-y-1 px-2.5 py-1.5 text-sm" data-testid="firewall-result" data-outcome={outcome.tone}>
            <span className="min-w-0 flex-1 basis-40 break-all">{result.name}</span>
            <StatusPill size="sm" tone={outcome.tone} label={outcome.label} />
            {outcome.detail && <span className="w-full text-xs text-destructive"><ServerText message={outcome.detail} /></span>}
          </li>
        )
      })}
    </ul>
  )
}

/** The computers a change of `profile` reaches, each with why it would be refused. */
export function Followers({ followers, policy, title = AFFECTED }: { followers: FirewallView[]; policy: FirewallPolicy; title?: string }) {
  return (
    <section className="flex flex-col gap-2">
      <h3 className="text-sm font-medium">{title}</h3>
      <ul className="flex flex-col divide-y rounded-lg border" data-testid="firewall-followers">
        {followers.map((follower) => {
          const problem = followerProblem(follower, policy)
          return (
            <li key={follower.id} className="flex min-h-11 flex-wrap items-center gap-x-2 gap-y-1 px-2.5 py-1.5 text-sm" data-testid="firewall-follower">
              <span className="min-w-0 flex-1 basis-40 break-all">{follower.name}</span>
              <StatusPill size="sm" tone={problem ? "error" : "muted"} label={problem ? "Can't change" : follower.status === "live" ? "Changes now" : "At next start"} />
              {problem && <span className="w-full text-xs text-destructive"><ServerText message={problem} /></span>}
            </li>
          )
        })}
      </ul>
    </section>
  )
}

/** A profile as the picker names it: a detached one says so. */
function optionText(profile: FirewallProfile, views: FirewallView[]): string {
  const option = profileOption(profile, followersOf(profile.id, views).length)
  return sourceOf(profile).kind === "detached" ? `${option} · ${SOURCE_LABELS.detached}` : option
}

/** Picks one of a machine's profiles, the hub's copies apart from the machine's own, after this computer's own rules
 * when `own`. */
export function ProfileSelect({ labelledBy, value, profiles, views, disabled, onChange, own = false, testId }: {
  labelledBy: string
  value: string
  profiles: FirewallProfile[]
  views: FirewallView[]
  disabled: boolean
  onChange: (value: string) => void
  own?: boolean
  testId: string
}) {
  const fromHub = profiles.filter((profile) => sourceOf(profile).kind === "hub")
  const local = profiles.filter((profile) => sourceOf(profile).kind !== "hub")
  const item = (profile: FirewallProfile) => <SelectItem key={profile.id} value={String(profile.id)} className="pointer-coarse:min-h-11">{optionText(profile, views)}</SelectItem>
  return (
    <Select value={value} disabled={disabled} onValueChange={onChange}>
      <SelectTrigger aria-labelledby={labelledBy} className="w-full pointer-coarse:min-h-11" data-testid={testId}><SelectValue /></SelectTrigger>
      <SelectContent>
        {own && <SelectItem value={OWN} className="pointer-coarse:min-h-11">{OWN_RULES}</SelectItem>}
        {fromHub.length > 0 && <SelectGroup data-testid={`${testId}-hub`}><SelectLabel>{HUB_GROUP}</SelectLabel>{fromHub.map(item)}</SelectGroup>}
        {local.length > 0 && <SelectGroup data-testid={`${testId}-local`}><SelectLabel>{LOCAL_GROUP}</SelectLabel>{local.map(item)}</SelectGroup>}
      </SelectContent>
    </Select>
  )
}

/** Says a hub's copy changes only on the hub, with a way there while this hub keeps it. */
function HubCopyNotice({ profile, close }: { profile: FirewallProfile; close: () => void }) {
  const { listing } = useHubFirewall(true)
  const origin = hubOriginOf(listing, profile)
  const editOnHub = useEditOnHub()
  const source = sourceOf(profile)
  const detached = source.kind === "detached"
  return (
    <Notice
      tone={detached ? "warning" : "info"}
      action={origin && !detached && <Button type="button" size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={() => { close(); editOnHub(origin.profile.id) }} data-testid="firewall-edit-on-hub">{EDIT_ON_HUB}</Button>}
      data-testid="firewall-hub-copy"
      data-source={source.kind}
    >
      {detached ? SOURCE_DETAILS.detached : origin || listing === null ? HUB_COPY : `${HUB_COPY} ${MANAGED_ELSEWHERE}`}
    </Notice>
  )
}

function FirewallEditor({ node, machine, computer, view, profiles, views, close }: {
  node: NodeId
  machine: string
  computer: Computer
  view: FirewallView
  profiles: FirewallProfile[]
  views: FirewallView[]
  close: () => void
}) {
  const id = useId()
  const changeFirewall = useApp((state) => state.changeFirewall)
  const blockFirewall = useApp((state) => state.blockFirewall)
  const applyingElsewhere = useApp((state) => nodeFirewalls(state, node).applying.includes(computer.id))
  const [base, setBase] = useState(view)
  const [source, setSource] = useState<Source>(OWN)
  const [draft, setDraft] = useState(() => savedPolicy(view, computer))
  const [busy, setBusy] = useState<"apply" | "block" | null>(null)
  const [results, setResults] = useState<FirewallView[] | null>(null)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const [said, setSaid] = useState<string | null>(null)
  const latest = movedOn(view, base) && view.boot === base.boot ? base : view
  const [reviewedProfile, setReviewedProfile] = useState<string | null>(null)
  const target = targetOf(latest)
  const profile = source === OWN ? undefined : profiles.find((candidate) => candidate.id === source)
  const shared = profile !== undefined && profile.id === latest.profile
  const attaching = profile !== undefined && !shared
  /** A profile from a hub, which changes only there. */
  const copy = profile !== undefined && sourceOf(profile).kind !== "local"
  const followers = shared ? followersOf(profile.id, views) : []
  const conflict = movedOn(base, view) || (source !== OWN && (!profile || reviewedProfile !== profileReview(profile, views)))
  const saved = savedPolicy(latest, computer)
  const before = shared ? profile.policy : saved
  const next = attaching ? profile.policy : draft
  const lines = [
    ...(source === OWN && latest.profile !== null && !samePolicy(saved, draft) ? [stopsFollowing(profiles.find((candidate) => candidate.id === latest.profile)?.name ?? "")] : []),
    ...(attaching ? [startsFollowing(profile.name)] : []),
    ...changeLines(latest.policy === null && !shared ? null : before, next),
  ]
  const unknown = latest.status === "unknown"
  const disabled = latest.status === "disabled"
  const blockedFollowers = followers.filter((follower) => followerProblem(follower, next) !== null)
  const failed = results?.some((result) => outcomeOf(result).tone === "error") ?? false
  const problem = target === null ? UNSUPPORTED_TARGET : unknown && next.mode !== "offline" ? NOT_OFFLINE_ONLY : null
  const pending = busy !== null || applyingElsewhere
  const access = useAccessReview(shared ? followers : [latest], next, reviewedProfile, pending || conflict)
  const ready = access.ready && !pending && !conflict && !disabled && latest.status !== "busy" && problem === null && lines.length > 0 && blockedFollowers.length === 0

  const settle = (answer: FirewallView[] | ComputerRefusal) => {
    if (isComputerRefusal(answer)) {
      setRefusal(answer)
      setResults(null)
      return null
    }
    setRefusal(null)
    setResults(answer)
    const mine = answer.find((result) => result.id === computer.id)
    if (mine && targetOf(mine)) {
      setBase(mine)
      if (mine.policy) {
        setSource(OWN)
        setDraft(mine.policy)
      }
    }
    return mine ?? null
  }

  const apply = async () => {
    if (!ready || !target) return
    const change: FirewallChange = shared
      ? { action: "update_profile", profile: profile.id, revision: profile.revision, targets: followers.flatMap((follower) => targetOf(follower) ?? []), policy: draft }
      : attaching
        ? { action: "attach", target, profile: profile.id, revision: profile.revision }
        : { action: "apply", target, policy: draft }
    setBusy("apply")
    setSaid(null)
    const answer = await changeFirewall(node, change)
    setBusy(null)
    const mine = settle(answer)
    if (shared && !isComputerRefusal(answer)) setSaid(sharedText(answer))
    else if (mine) setSaid(appliedText(computer.name, mine, machine))
  }

  const block = async () => {
    setBusy("block")
    setSaid(null)
    const answer = await blockFirewall(node, computer.id, target)
    setBusy(null)
    const mine = settle(answer)
    if (mine) setSaid(appliedText(computer.name, mine, machine))
  }

  const chooseSource = (value: string) => {
    const next: Source = value === OWN ? OWN : Number(value)
    setSource(next)
    const chosen = profiles.find((candidate) => candidate.id === next)
    setReviewedProfile(chosen ? profileReview(chosen, views) : null)
    setDraft(chosen ? chosen.policy : saved)
    setResults(null)
  }

  return (
    <>
      <SheetBody className="flex flex-col gap-4 py-4">
        <StateLine view={latest} computer={computer} machine={machine} applying={pending} />
        {said && <p role="status" className="text-sm" data-testid="firewall-said">{said}</p>}
        {refusal && <RefusalNotice refusal={refusal} testId="firewall-refused" />}
        {conflict && (
          <Notice
            tone="warning"
            role="alert"
            action={<Button type="button" size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={() => { setBase(view); setRefusal(null); if (profile) setReviewedProfile(profileReview(profile, views)); else setSource(OWN) }} data-testid="firewall-review">{REVIEW}</Button>}
            data-testid="firewall-conflict"
          >
            {source !== OWN ? PROFILE_CHANGED : CHANGED_ELSEWHERE}
          </Notice>
        )}
        {profiles.length > 0 && (
          <div className="flex flex-col gap-1 text-sm">
            <span id={`${id}-source`} className="font-medium">{RULES_FROM}</span>
            <ProfileSelect labelledBy={`${id}-source`} value={String(source)} profiles={profiles} views={views} disabled={pending || disabled} onChange={chooseSource} own testId="firewall-source" />
          </div>
        )}
        {copy && <HubCopyNotice profile={profile} close={close} />}
        <PolicyEditor key={String(source)} node={node} policy={next} edit={attaching || disabled || copy ? undefined : setDraft} disabled={pending} />
        {shared && <Followers followers={followers} policy={next} />}
        {!disabled && access.prompt}
        {results && results.length > 1 && <ResultList results={results} label={CHANGES} />}
        {!disabled && <Checker node={node} policy={next} />}
        <Limits />
      </SheetBody>
      <SheetFooter className="border-t bg-muted/50 pb-[max(1rem,env(safe-area-inset-bottom))]">
        <ul aria-label={CHANGES} className="flex max-h-28 flex-col gap-0.5 overflow-auto text-xs break-words" data-testid="firewall-diff">
          {lines.length === 0 ? <li className="text-muted-foreground">{NO_CHANGES}</li> : lines.map((line) => <li key={line}>{line}</li>)}
        </ul>
        {problem && lines.length > 0 && <p className="text-xs text-destructive">{problem}</p>}
        <div className="grid grid-cols-2 gap-2 sm:flex">
          {!disabled && (
            <Button type="button" variant="outline" disabled={busy !== null} aria-busy={busy === "block"} className="col-span-2 text-destructive pointer-coarse:min-h-11 sm:mr-auto" onClick={() => void block()} data-testid="firewall-block-now">
              {busy === "block" ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <ShieldBanIcon aria-hidden />}
              {busy === "block" ? BLOCKING : BLOCK_NOW}
            </Button>
          )}
          <Button type="button" variant="outline" className="pointer-coarse:min-h-11" onClick={close}>{results ? DONE : CANCEL}</Button>
          <Button type="button" disabled={!ready} aria-busy={busy === "apply"} className="pointer-coarse:min-h-11" onClick={() => void apply()} data-testid="firewall-apply">
            {busy === "apply" && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
            {busy === "apply" ? APPLYING : failed ? TRY_AGAIN : shared ? applyToText(followers.length) : APPLY}
          </Button>
        </div>
      </SheetFooter>
    </>
  )
}
