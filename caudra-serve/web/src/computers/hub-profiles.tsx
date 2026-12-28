import { useEffect, useId, useRef, useState, type FormEvent } from "react"
import { cn } from "cn"
import { LoaderCircleIcon, PencilIcon, PlusIcon, RefreshCwIcon, ServerIcon, Trash2Icon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import {
  CANCEL,
  CHANGES,
  changeLines,
  CREATE_PROFILE,
  DONE,
  MAX_PROFILE_NAME,
  modeText,
  NO_CHANGES,
  policyOf,
  PROFILE_NAME,
  PROFILE_NAME_PROBLEM,
  REVIEW,
  samePolicy,
  TRY_AGAIN,
  type FirewallPolicy,
  type FirewallView,
} from "@/computers/firewall"
import {
  affectedOn,
  ALL_MACHINES,
  ALL_MACHINES_DETAIL,
  DELETE,
  DELETE_HUB_PROFILE_DETAIL,
  deleteHubProfileTitle,
  EDIT,
  editHubProfileTitle,
  holderComputers,
  holderDetail,
  HOLDER_LABELS,
  HOLDER_TONES,
  holderStatus,
  HUB_PROFILE_CHANGED,
  HUB_PROFILES,
  HUB_PROFILES_DETAIL,
  hubRefusal,
  lastSeenOn,
  LOADING_HUB_PROFILES,
  MACHINES,
  MACHINES_DETAIL,
  machineLines,
  machineUsage,
  nameFree,
  NEW_HUB_PROFILE,
  NO_HUB_PROFILES,
  NO_MANAGED_MACHINES,
  NAME_TAKEN,
  NO_RESULTS,
  ON_RECONNECT,
  PROFILE_GONE,
  REFRESH,
  renamedLine,
  RESULTS,
  REVIEW_AGAIN,
  REVIEWED_LINE,
  SAVE,
  savedText,
  SAVING,
  THIS_HUB,
  UNKNOWN_USAGE,
  unreachableText,
  usedOnText,
  type HubHolder,
  type HubProfile,
  type ListedHubProfile,
  type MachineUsage,
} from "@/computers/hub-firewall"
import { useHubProfileEditor, type HubProfileEditor } from "@/headless/use-hub-firewall"
import { OUTCOME_LABELS, outcomeReason } from "@/hub-provider-accounts/text"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { machineLabel, nodeFirewalls, nodeOffline, useApp, type AppState } from "@/store"
import { ActionCard } from "#web/components/surfaces/action-card"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { ListCard, RowMenu } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { Switch } from "#web/components/ui/switch"
import { Field } from "#web/env/env-sections"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { BuiltInPresets } from "./built-in-presets"
import { Checker, Limits, PolicyEditor, useAccessReview } from "./firewall-rules"
import { Followers, ResultList } from "./firewall-sheet"
import { actionsFor } from "./parts"

const NEW_POLICY = policyOf("restricted", [])
const NEW = "new"

/** The name a holder goes by: this hub's own, or the machine's. */
function holderName(state: AppState, node: NodeId): string {
  return node === SELF_NODE ? THIS_HUB : (machineLabel(state, node) ?? node)
}

function HolderRow({ holder, profile }: { holder: HubHolder; profile: HubProfile }) {
  const name = useApp((state) => holderName(state, holder.node))
  const status = holderStatus(holder, profile)
  return (
    <li className="flex min-w-0 max-w-full items-center gap-1.5 text-xs" title={holderDetail(name, holder, status)} data-testid="hub-profile-holder" data-holder={holder.node} data-status={status}>
      <span className="min-w-0 break-words">{name}</span>
      <StatusPill size="sm" tone={HOLDER_TONES[status]} label={HOLDER_LABELS[status]} />
    </li>
  )
}

function HolderProblem({ holder, profile }: { holder: HubHolder; profile: HubProfile }) {
  const name = useApp((state) => holderName(state, holder.node))
  const status = holderStatus(holder, profile)
  if (status !== "failed" && status !== "unreviewed") return null
  return <p className={status === "failed" ? "text-xs text-destructive" : "text-xs text-amber-700 dark:text-amber-400"} data-testid="hub-profile-holder-error" data-status={status}>{holderDetail(name, holder, status)}</p>
}

function HubProfileCard({ listed, edit, remove }: { listed: ListedHubProfile; edit: () => void; remove: () => void }) {
  const { profile, holders } = listed
  return (
    <ListCard
      id={`hub-profile-${profile.id}`}
      icon={ServerIcon}
      title={profile.name}
      onOpen={edit}
      wholeCard
      className="scroll-mt-16"
      pills={<>
        <StatusPill size="sm" label={modeText(profile.policy)} data-testid="hub-profile-mode" />
        {profile.all_nodes && <StatusPill size="sm" tone="busy" label={ALL_MACHINES} title={ALL_MACHINES_DETAIL} data-testid="hub-profile-all" />}
      </>}
      meta={<span data-testid="hub-profile-usage">{usedOnText(listed)}</span>}
      menu={<RowMenu label={actionsFor(profile.name)} testId="hub-profile-menu" actions={[
        { label: EDIT, icon: PencilIcon, onSelect: edit, testId: "hub-profile-edit" },
        { label: DELETE, icon: Trash2Icon, destructive: true, movesFocus: true, onSelect: remove, testId: "hub-profile-delete" },
      ]} />}
      data-testid="hub-profile"
      data-profile={profile.name}
    >
      {holders.length > 0 && <ul className="flex flex-wrap items-center gap-x-3 gap-y-1 pt-1">{holders.map((holder) => <HolderRow key={holder.node} holder={holder} profile={profile} />)}</ul>}
      {holders.map((holder) => <HolderProblem key={holder.node} holder={holder} profile={profile} />)}
    </ListCard>
  )
}

/** The computers each of `holders` runs on a copy of hub profile `id`, as each machine was read, or last reported while
 * the page can't reach it. */
function useHubFollowers(id: string | null, holders: readonly HubHolder[]): ({ node: NodeId; machine: string } & MachineUsage)[] {
  const nodes = holders.map((holder) => holder.node)
  const catalogs = useApp(useShallow((state) => nodes.map((node) => nodeFirewalls(state, node).catalog)))
  const reachable = useApp(useShallow((state) => nodes.map((node) => !nodeOffline(state, node) && nodeFirewalls(state, node).error === null)))
  const machines = useApp(useShallow((state) => nodes.map((node) => holderName(state, node))))
  if (id === null) return []
  return holders.map((holder, at) => ({ node: holder.node, machine: machines[at] ?? holder.node, ...machineUsage(id, holder, catalogs[at] ?? null, reachable[at] ?? false) }))
}

/** A machine the page can't reach, which takes the rules when it reconnects, with the computers last seen using them. */
function Unreachable({ machine, known, followers }: { machine: string; known: boolean; followers: FirewallView[] }) {
  return (
    <section className="flex flex-col gap-2" data-testid="hub-profile-unreachable">
      <Notice tone="warning">{known ? unreachableText(machine) : `${unreachableText(machine)} ${UNKNOWN_USAGE}`}</Notice>
      {followers.length > 0 && (
        <>
          <h3 className="text-sm font-medium">{lastSeenOn(machine)}</h3>
          <ul className="flex flex-col divide-y rounded-lg border">
            {followers.map((follower) => (
              <li key={follower.id} className="flex min-h-11 flex-wrap items-center gap-x-2 gap-y-1 px-2.5 py-1.5 text-sm" data-testid="hub-profile-last-seen">
                <span className="min-w-0 flex-1 basis-40 break-all">{follower.name}</span>
                <StatusPill size="sm" label={ON_RECONNECT} />
              </li>
            ))}
          </ul>
        </>
      )}
    </section>
  )
}

function Machines({ editor, disabled }: { editor: HubProfileEditor; disabled: boolean }) {
  const id = useId()
  const others = editor.rows.filter((row) => row.id !== SELF_NODE)
  return (
    <fieldset className="flex min-w-0 flex-col gap-2" disabled={disabled} data-testid="hub-profile-machines">
      <legend className="text-sm font-medium">{MACHINES}</legend>
      <p className="text-xs text-muted-foreground">{MACHINES_DETAIL}</p>
      <div className="flex items-start gap-2 rounded-lg border p-2.5">
        <Switch id={`${id}-all`} checked={editor.allChosen} onCheckedChange={editor.chooseAll} aria-describedby={`${id}-all-detail`} className="mt-0.5" data-testid="hub-profile-all-machines" />
        <div className="flex flex-col">
          <Label htmlFor={`${id}-all`} className="text-sm">{ALL_MACHINES}</Label>
          <span id={`${id}-all-detail`} className="text-xs text-muted-foreground">{ALL_MACHINES_DETAIL}</span>
        </div>
      </div>
      <ul className="flex flex-col divide-y rounded-lg border">
        {editor.rows.map((row) => (
          <li key={row.id} className="flex min-h-11 items-center gap-2 px-2.5 py-1.5 text-sm" data-testid="hub-profile-machine" data-node={row.id}>
            <Checkbox
              id={`${id}-${row.id}`}
              checked={editor.chosen(row)}
              disabled={editor.allChosen && row.managed}
              onCheckedChange={(checked) => editor.choose(row, checked === true)}
              className="pointer-coarse:size-5"
            />
            <Label htmlFor={`${id}-${row.id}`} className="min-w-0 flex-1 break-words">{row.label}</Label>
            {row.id !== SELF_NODE && !row.online && <StatusPill size="sm" label={HOLDER_LABELS.offline} />}
          </li>
        ))}
      </ul>
      {others.length === 0 && <p className="text-xs text-muted-foreground">{NO_MANAGED_MACHINES}</p>}
    </fieldset>
  )
}

/** What a save did on each machine: whether it got or lost the profile, then how far it is with applying it and how its
 * computers took it. */
function Results({ editor, listed }: { editor: HubProfileEditor; listed: ListedHubProfile | undefined }) {
  const label = useApp(useShallow((state) => Object.fromEntries((listed?.holders ?? []).map((holder) => [holder.node, holderName(state, holder.node)]))))
  const outcomes = (editor.results ?? []).filter((result) => result.outcome !== "assigned" && result.outcome !== "already_assigned")
  const name = (node: string) => label[node] ?? editor.assignments?.nodes.find((holding) => holding.node === node)?.label ?? (node === SELF_NODE ? THIS_HUB : node)
  return (
    <section className="flex flex-col gap-2" aria-labelledby="hub-profile-results" data-testid="hub-profile-results">
      <h3 id="hub-profile-results" className="text-sm font-medium">{RESULTS}</h3>
      {listed?.holders.length === 0 && outcomes.length === 0 && <p className="text-xs text-muted-foreground">{NO_RESULTS}</p>}
      <ul className="flex flex-col gap-2" aria-live="polite">
        {outcomes.map((result) => (
          <li key={`outcome-${result.node}`} className="flex min-h-11 flex-wrap items-center gap-x-2 gap-y-1 rounded-lg border px-2.5 py-1.5 text-sm" data-testid="hub-profile-outcome" data-node={result.node} data-outcome={result.outcome}>
            <span className="min-w-0 flex-1 basis-40 break-all">{name(result.node)}</span>
            <StatusPill size="sm" tone={result.outcome === "refused" ? "error" : "muted"} label={OUTCOME_LABELS[result.outcome]} />
            {outcomeReason(result) && <span className="w-full text-xs text-destructive">{outcomeReason(result)}</span>}
          </li>
        ))}
        {listed?.holders.map((holder) => {
          const status = holderStatus(holder, listed.profile)
          const computers = holderComputers(holder, listed.profile)
          return (
            <li key={holder.node} className="flex flex-col gap-1.5 rounded-lg border px-2.5 py-1.5 text-sm" data-testid="hub-profile-result" data-node={holder.node} data-status={status}>
              <div className="flex min-h-8 flex-wrap items-center gap-x-2 gap-y-1">
                <span className="min-w-0 flex-1 basis-40 break-all">{name(holder.node)}</span>
                <StatusPill size="sm" tone={HOLDER_TONES[status]} spin={status === "updating"} icon={status === "updating" ? LoaderCircleIcon : undefined} label={HOLDER_LABELS[status]} />
              </div>
              {status !== "applied" && <span className={status === "failed" ? "text-xs text-destructive" : "text-xs text-muted-foreground"}>{holderDetail(name(holder.node), holder, status)}</span>}
              {computers.length > 0 && <ResultList results={computers} label={affectedOn(name(holder.node))} />}
            </li>
          )
        })}
      </ul>
    </section>
  )
}

/** Makes a hub profile, or changes hub profile `id` and which machines get it, showing first the computers each machine
 * changes and then how each machine took it. A new one starts from `initial` when given. */
function HubProfileSheet({ id, initial, close }: { id: string | null; initial?: FirewallPolicy; close: () => void }) {
  const fieldId = useId()
  const returnFocus = useFocusReturn(true)
  const editor = useHubProfileEditor(id, true)
  const listing = useApp((state) => state.hubFirewall.listing)
  const [base, setBase] = useState(editor.listed?.profile)
  const [name, setName] = useState(base?.name ?? "")
  const [draft, setDraft] = useState<FirewallPolicy>(base?.policy ?? initial ?? NEW_POLICY)
  const [said, setSaid] = useState<string | null>(null)
  const creating = editor.profileId === null
  const current = editor.listed?.profile
  const gone = !creating && listing !== null && current === undefined
  const conflict = !creating && current !== undefined && current.revision !== base?.revision
  const usage = useHubFollowers(editor.profileId, editor.listed?.holders ?? [])
  const unreachable = usage.filter((machine) => !machine.reachable)
  const lines = base ? changeLines(base.policy, draft) : []
  const typedName = name.trim()
  const nameProblem = name === "" && creating ? null : typedName === "" || [...typedName].length > MAX_PROFILE_NAME ? PROFILE_NAME_PROBLEM : !nameFree(listing, typedName, editor.profileId) ? NAME_TAKEN : null
  const policyChanged = base === undefined || !samePolicy(base.policy, draft)
  const reviewAgain = current !== undefined && (editor.listed?.holders.some((holder) => holderStatus(holder, current) === "unreviewed") ?? false)
  const reviewing = !creating && (policyChanged || reviewAgain)
  const reviewed = reviewing ? Object.fromEntries(usage.filter((machine) => machine.known).map((machine) => [machine.node, machine.followers.map((follower) => follower.id)])) : null
  const changed = creating || policyChanged || reviewAgain || typedName !== base?.name || editor.machinesChanged
  const access = useAccessReview(usage.flatMap((machine) => machine.followers), draft, editor.profileId, editor.saving || conflict, reviewing && unreachable.length > 0)
  const ready = access.ready && !editor.saving && !gone && !conflict && editor.assignments !== null && typedName !== "" && nameProblem === null && changed

  /** Takes the profile as the hub has it now as the one being edited, keeping what the person changed. */
  const reviewLatest = () => {
    if (current) {
      if (name === base?.name) setName(current.name)
      if (base && samePolicy(base.policy, draft)) setDraft(current.policy)
      setBase(current)
    }
    editor.review()
  }
  const conflictNotice = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (conflict) conflictNotice.current?.scrollIntoView({ block: "nearest" })
  }, [conflict])
  const summary = [
    ...lines,
    ...(base && typedName !== "" && typedName !== base.name ? [renamedLine(typedName)] : []),
    ...machineLines(editor.plan, editor.allNodes),
    ...(reviewAgain && !policyChanged ? [REVIEWED_LINE] : []),
  ]
  const reviewButton = <Button type="button" size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={reviewLatest} data-testid="hub-profile-review">{REVIEW}</Button>

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready) return
    setSaid(null)
    const saved = await editor.save({ name: typedName, policy: draft, policyChanged, reviewed }, base)
    if (saved === null) return
    setBase(saved)
    setSaid(savedText(typedName))
  }

  return (
    <Sheet open onOpenChange={(next) => { if (!next) close() }}>
      <SheetContent onCloseAutoFocus={returnFocus} className="gap-0 pt-[env(safe-area-inset-top)] data-[side=right]:w-full data-[side=right]:sm:max-w-lg" data-testid="hub-profile-sheet">
        <form onSubmit={(event) => void submit(event)} noValidate className="flex min-h-0 flex-1 flex-col">
          <SheetHeader className="border-b">
            <SheetTitle>{creating ? NEW_HUB_PROFILE : editHubProfileTitle(current?.name ?? base?.name ?? "")}</SheetTitle>
            <SheetDescription>{HUB_PROFILES_DETAIL}</SheetDescription>
          </SheetHeader>
          <SheetBody className="flex flex-col gap-4 py-4">
            {said && editor.failure === null && editor.stale === null && <p role="status" className="text-sm" data-testid="hub-profile-said">{said}</p>}
            {editor.failure && (
              <Notice tone="danger" role="alert" action={editor.assignments === null && <Button type="button" size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={editor.retryAssignments} data-testid="hub-profile-retry">{TRY_AGAIN}</Button>} data-testid="hub-profile-failed">
                {editor.failure}
              </Notice>
            )}
            {conflict ? (
              <Notice ref={conflictNotice} tone="warning" role="alert" action={reviewButton} data-testid="hub-profile-conflict">{HUB_PROFILE_CHANGED}</Notice>
            ) : editor.stale && !gone && <Notice tone="warning" role="alert" action={reviewButton} data-testid="hub-profile-stale">{editor.stale}</Notice>}
            {gone && <Notice tone="warning" role="alert" data-testid="hub-profile-gone">{PROFILE_GONE}</Notice>}
            <Field id={`${fieldId}-name`} label={PROFILE_NAME} problem={nameProblem}>
              <Input id={`${fieldId}-name`} value={name} autoComplete="off" disabled={editor.saving} aria-invalid={nameProblem !== null} aria-describedby={nameProblem ? `${fieldId}-name-hint` : undefined} onChange={(event) => setName(event.target.value)} className="pointer-coarse:min-h-11" data-testid="hub-profile-name" />
            </Field>
            <PolicyEditor node={SELF_NODE} policy={draft} edit={setDraft} disabled={editor.saving} offered={listing?.presets} />
            {editor.assignments === null && editor.failure === null ? <p role="status" className="text-sm text-muted-foreground">{LOADING_HUB_PROFILES}</p> : <Machines editor={editor} disabled={editor.saving} />}
            {reviewAgain && !policyChanged && <Notice tone="warning" data-testid="hub-profile-review-again">{REVIEW_AGAIN}</Notice>}
            {reviewing && usage.filter((machine) => machine.reachable && machine.followers.length > 0).map((machine) => <Followers key={machine.node} followers={machine.followers} policy={draft} title={affectedOn(machine.machine)} />)}
            {reviewing && unreachable.map((machine) => <Unreachable key={machine.node} machine={machine.machine} known={machine.known} followers={machine.followers} />)}
            {access.prompt}
            {(editor.results !== null || (editor.listed?.holders.length ?? 0) > 0) && <Results editor={editor} listed={editor.listed} />}
            <Checker node={SELF_NODE} policy={draft} />
            <Limits />
          </SheetBody>
          <SheetFooter className="border-t bg-muted/50 pb-[max(1rem,env(safe-area-inset-bottom))]">
            {!creating && (
              <ul aria-label={CHANGES} className="flex max-h-28 flex-col gap-0.5 overflow-auto text-xs break-words" data-testid="hub-profile-diff">
                {summary.length === 0 ? <li className="text-muted-foreground">{NO_CHANGES}</li> : summary.map((line) => <li key={line}>{line}</li>)}
              </ul>
            )}
            <div className="grid grid-cols-2 gap-2 sm:flex sm:justify-end">
              <Button type="button" variant="outline" className="pointer-coarse:min-h-11" onClick={close}>{editor.results ? DONE : CANCEL}</Button>
              <Button type="submit" disabled={!ready} aria-busy={editor.saving} className="pointer-coarse:min-h-11" data-testid="hub-profile-save">
                {editor.saving && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
                {editor.saving ? SAVING : creating ? CREATE_PROFILE : SAVE}
              </Button>
            </div>
          </SheetFooter>
        </form>
      </SheetContent>
    </Sheet>
  )
}

/** The hub's firewall profiles, each with how far each machine is with it, and the built-in presets they can start from.
 * `editing` names the profile whose sheet the address opens. */
export function HubProfiles({ editing, edit }: { editing: string | undefined; edit: (id: string | undefined) => void }) {
  const { listing, error } = useApp((state) => state.hubFirewall)
  const api = useApp((state) => state.hubFirewallApi)
  const refresh = useApp((state) => state.refreshHubFirewall)
  const [removing, setRemoving] = useState<HubProfile | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [reading, setReading] = useState(false)
  const [initial, setInitial] = useState<FirewallPolicy | undefined>(undefined)
  const profiles = listing?.profiles ?? []
  const shown = listing !== null
  useEffect(() => {
    if (editing !== undefined && shown) document.getElementById(`hub-profile-${editing}`)?.scrollIntoView({ block: "center" })
  }, [editing, shown])
  const create = (policy?: FirewallPolicy) => {
    setInitial(policy)
    edit(NEW)
  }
  const reload = async () => {
    setReading(true)
    await refresh()
    setReading(false)
  }
  const remove = async (profile: HubProfile) => {
    setFailure(null)
    try {
      if (listing) await api.remove(listing.revision, profile.id)
    } catch (refused) {
      setFailure(hubRefusal(refused).message)
    } finally {
      await refresh()
    }
  }
  return (
    <section className="flex min-w-0 flex-col gap-4" aria-labelledby="hub-profiles" data-testid="hub-profiles">
      <div className="flex flex-col gap-2">
        <Sticky className="-mx-4 -mt-1 -mb-1.25 flex flex-wrap items-center gap-2 px-4 py-1 max-sm:static max-sm:data-stuck:border-transparent">
          <div className="flex min-w-0 flex-1 basis-64 flex-col">
            <h2 id="hub-profiles" className="text-sm font-medium">{HUB_PROFILES}</h2>
            <p className="text-xs text-muted-foreground">{HUB_PROFILES_DETAIL}</p>
          </div>
          <Button size="sm" variant="ghost" className="pointer-coarse:min-h-11" disabled={reading} aria-busy={reading} onClick={() => void reload()} data-testid="hub-profiles-refresh">
            <RefreshCwIcon aria-hidden className={cn(reading && "animate-spin motion-reduce:animate-none")} />
            {REFRESH}
          </Button>
          {profiles.length > 0 && (
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => create()} data-testid="hub-profile-new">
              <PlusIcon aria-hidden />
              {NEW_HUB_PROFILE}
            </Button>
          )}
        </Sticky>
        {failure && <Notice tone="danger" role="alert" data-testid="hub-profiles-failed">{failure}</Notice>}
        {error && <Notice tone="danger" role="alert" data-testid="hub-profiles-unreadable">{error.message}</Notice>}
        {listing === null && !error && <p role="status" className="text-sm text-muted-foreground">{LOADING_HUB_PROFILES}</p>}
        {listing !== null && (profiles.length === 0 ? (
          <ActionCard title={NEW_HUB_PROFILE} detail={NO_HUB_PROFILES} onClick={() => create()} data-testid="hub-profile-new" />
        ) : (
          <ul className="flex flex-col gap-2" data-testid="hub-profile-list">
            {profiles.map((listed) => <HubProfileCard key={listed.profile.id} listed={listed} edit={() => edit(listed.profile.id)} remove={() => setRemoving(listed.profile)} />)}
          </ul>
        ))}
      </div>
      {listing?.presets && <BuiltInPresets presets={listing.presets} duplicate={create} />}
      {editing !== undefined && listing !== null && <HubProfileSheet key={editing} id={editing === NEW ? null : editing} initial={initial} close={() => edit(undefined)} />}
      <ConfirmAction
        open={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null) }}
        title={deleteHubProfileTitle(removing?.name ?? "")}
        detail={DELETE_HUB_PROFILE_DETAIL}
        confirm={DELETE}
        onConfirm={() => { if (removing) void remove(removing) }}
        testId="hub-profile-delete-confirm"
      />
    </section>
  )
}
