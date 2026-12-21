import { useId, useState, type FormEvent } from "react"
import { LoaderCircleIcon, MonitorIcon, PlusIcon, ShieldCheckIcon, Trash2Icon } from "lucide-react"

import type { Computer, ComputerRefusal } from "@/computers/api"
import {
  applyToText,
  APPLYING,
  CANCEL,
  CHANGES,
  changeLines,
  COMPUTERS,
  CREATE_PROFILE,
  CREATING_PROFILE,
  DONE,
  editProfileTitle,
  firewallOutdated,
  followerProblem,
  followersOf,
  DESTINATION_LIMIT,
  effectiveText,
  LOADING_FIREWALLS,
  MAX_PROFILE_NAME,
  modeText,
  NEW_PROFILE,
  NO_CHANGES,
  NO_FIREWALL_COMPUTERS,
  NO_PROFILES,
  policyOf,
  PROFILE_CHANGED,
  profileReview,
  PROFILE_NAME,
  PROFILE_NAME_PROBLEM,
  PROFILES,
  PROFILES_DETAIL,
  REMOVE,
  REMOVE_PROFILE,
  REMOVE_PROFILE_DETAIL,
  removeProfileTitle,
  REVIEW,
  sharedText,
  targetOf,
  TRY_AGAIN,
  usedByText,
  outcomeOf,
  type FirewallPolicy,
  type FirewallProfile,
  type FirewallView,
} from "@/computers/firewall"
import { useNodeComputers } from "@/headless/use-computers"
import { useNodeFirewalls } from "@/headless/use-firewalls"
import type { NodeId } from "@/lib/node"
import { isComputerRefusal, machineLabel, nodeFirewalls, nodeOffline, useApp } from "@/store"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { Field } from "#web/env/env-sections"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { MachineMark } from "#web/nodes/machine-mark"
import { OFFLINE, OFFLINE_UNLISTED } from "./computer-card"
import { Checker, Limits, PolicyEditor, RefusalNotice, RuleList, useAccessReview } from "./firewall-rules"
import { FirewallButton, Followers, ResultList } from "./firewall-sheet"
import { FailedRead } from "./parts"

const NEW_PROFILE_POLICY = policyOf("restricted", [])

/** The node's profile `id` as last read. */
function useProfile(node: NodeId, id: number | null): FirewallProfile | undefined {
  return useApp((state) => {
    const { catalog } = nodeFirewalls(state, node)
    return catalog?.state === "ready" ? catalog.profiles.find((profile) => profile.id === id) : undefined
  })
}

/** Makes a profile, or changes profile `profile` and every computer that uses it, after showing each of them. */
function ProfileSheet({ node, profile: id, initial, views, close }: { node: NodeId; profile: number | null; initial?: FirewallPolicy; views: FirewallView[]; close: () => void }) {
  const fieldId = useId()
  const returnFocus = useFocusReturn(true)
  const machine = useApp((state) => machineLabel(state, node)) ?? node
  const changeFirewall = useApp((state) => state.changeFirewall)
  const createProfile = useApp((state) => state.createFirewallProfile)
  const removeProfile = useApp((state) => state.removeFirewallProfile)
  const profile = useProfile(node, id)
  const [base, setBase] = useState(profile)
  const [reviewed, setReviewed] = useState(() => profile && profileReview(profile, views))
  const [name, setName] = useState("")
  const [draft, setDraft] = useState<FirewallPolicy>(profile?.policy ?? initial ?? NEW_PROFILE_POLICY)
  const [busy, setBusy] = useState(false)
  const [results, setResults] = useState<FirewallView[] | null>(null)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const [said, setSaid] = useState<string | null>(null)
  const [removing, setRemoving] = useState(false)
  const creating = id === null
  const followers = creating ? [] : followersOf(id, views)
  const conflict = !creating && (!profile || reviewed !== profileReview(profile, views))
  const lines = creating ? [] : changeLines(base?.policy ?? null, draft)
  const blocked = followers.filter((follower) => followerProblem(follower, draft) !== null)
  const failed = results?.some((result) => outcomeOf(result).tone === "error") ?? false
  const typedName = name.trim()
  const nameProblem = creating && name !== "" && (typedName === "" || [...typedName].length > MAX_PROFILE_NAME) ? PROFILE_NAME_PROBLEM : null
  const access = useAccessReview(followers, draft, reviewed ?? null, busy || conflict)
  const ready = access.ready && !busy && !conflict && (creating ? typedName !== "" && nameProblem === null : lines.length > 0 && blocked.length === 0)

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready) return
    setBusy(true)
    setSaid(null)
    if (creating) {
      const answer = await createProfile(node, typedName, draft)
      setBusy(false)
      if (isComputerRefusal(answer)) setRefusal(answer)
      else close()
      return
    }
    if (!base) return
    const targets = followers.flatMap((follower) => targetOf(follower) ?? [])
    const answer = await changeFirewall(node, { action: "update_profile", profile: base.id, revision: base.revision, targets, policy: draft })
    setBusy(false)
    if (isComputerRefusal(answer)) {
      setRefusal(answer)
      return
    }
    setRefusal(null)
    setResults(answer)
    const updated = { ...base, policy: draft, revision: base.revision + 1 }
    setBase(updated)
    setReviewed(profileReview(updated, answer))
    setSaid(sharedText(answer))
  }

  const remove = async () => {
    if (!base || busy || conflict || followers.length > 0) return
    setBusy(true)
    const refused = await removeProfile(node, base.id, base.revision)
    setBusy(false)
    if (refused) setRefusal(refused)
    else close()
  }

  if (removing && base) return (
    <Sheet open onOpenChange={(next) => { if (!next) setRemoving(false) }}>
      <SheetContent onCloseAutoFocus={returnFocus} className="pt-[env(safe-area-inset-top)]" data-testid="profile-remove-confirm">
        <SheetHeader>
          <SheetTitle>{removeProfileTitle(base.name)}</SheetTitle>
          <SheetDescription>{machine} · {conflict ? PROFILE_CHANGED : REMOVE_PROFILE_DETAIL}</SheetDescription>
        </SheetHeader>
        {refusal && <RefusalNotice refusal={refusal} testId="profile-refused" />}
        <SheetFooter>
          <Button type="button" variant="outline" autoFocus className="pointer-coarse:min-h-11" onClick={() => setRemoving(false)}>{CANCEL}</Button>
          <Button type="button" variant="destructive" disabled={busy || conflict || followers.length > 0} className="pointer-coarse:min-h-11" onClick={() => void remove()}>{REMOVE}</Button>
        </SheetFooter>
      </SheetContent>
    </Sheet>
  )

  return (
    <Sheet open onOpenChange={(next) => { if (!next) close() }}>
      <SheetContent onCloseAutoFocus={returnFocus} className="gap-0 pt-[env(safe-area-inset-top)] data-[side=right]:w-full data-[side=right]:sm:max-w-lg" data-testid="profile-sheet">
        <form onSubmit={(event) => void submit(event)} noValidate className="flex min-h-0 flex-1 flex-col">
          <SheetHeader className="border-b">
            <SheetTitle>{creating ? NEW_PROFILE : editProfileTitle(base?.name ?? "")}</SheetTitle>
            <SheetDescription>{`${machine} · ${PROFILES_DETAIL}`}</SheetDescription>
          </SheetHeader>
          <SheetBody className="flex flex-col gap-4 py-4">
            {said && <p role="status" className="text-sm" data-testid="profile-said">{said}</p>}
            {refusal && <RefusalNotice refusal={refusal} testId="profile-refused" />}
            {conflict && (
              <Notice tone="warning" role="alert" action={profile && <Button type="button" size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={() => { setBase(profile); setReviewed(profileReview(profile, views)) }} data-testid="profile-review">{REVIEW}</Button>} data-testid="profile-conflict">
                {PROFILE_CHANGED}
              </Notice>
            )}
            {creating && (
              <Field id={`${fieldId}-name`} label={PROFILE_NAME} problem={nameProblem}>
                <Input id={`${fieldId}-name`} value={name} autoComplete="off" disabled={busy} aria-invalid={nameProblem !== null} aria-describedby={nameProblem ? `${fieldId}-name-hint` : undefined} onChange={(event) => setName(event.target.value)} className="pointer-coarse:min-h-11" data-testid="profile-name" />
              </Field>
            )}
            <PolicyEditor node={node} policy={draft} edit={setDraft} disabled={busy} />
            {!creating && <Followers followers={followers} policy={draft} />}
            {access.prompt}
            {results && results.length > 0 && <ResultList results={results} label={CHANGES} />}
            <Checker node={node} policy={draft} />
            <Limits />
          </SheetBody>
          <SheetFooter className="border-t bg-muted/50 pb-[max(1rem,env(safe-area-inset-bottom))]">
            {!creating && (
              <ul aria-label={CHANGES} className="flex max-h-28 flex-col gap-0.5 overflow-auto text-xs break-words" data-testid="profile-diff">
                {lines.length === 0 ? <li className="text-muted-foreground">{NO_CHANGES}</li> : lines.map((line) => <li key={line}>{line}</li>)}
              </ul>
            )}
            <div className="grid grid-cols-2 gap-2 sm:flex sm:justify-end">
              {!creating && (
                <Button type="button" variant="ghost" disabled={busy || conflict || followers.length > 0} title={followers.length > 0 ? usedByText(followers.map((follower) => follower.name)) : undefined} className="col-span-2 text-destructive pointer-coarse:min-h-11 sm:mr-auto" onClick={() => { setRefusal(null); setRemoving(true) }} data-testid="profile-remove">
                  <Trash2Icon aria-hidden />
                  {REMOVE_PROFILE}
                </Button>
              )}
              <Button type="button" variant="outline" className="pointer-coarse:min-h-11" onClick={close}>{results ? DONE : CANCEL}</Button>
              <Button type="submit" disabled={!ready} aria-busy={busy} className="pointer-coarse:min-h-11" data-testid="profile-apply">
                {busy && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
                {busy ? (creating ? CREATING_PROFILE : APPLYING) : creating ? CREATE_PROFILE : failed ? TRY_AGAIN : applyToText(followers.length)}
              </Button>
            </div>
          </SheetFooter>
        </form>
      </SheetContent>
    </Sheet>
  )
}

function ProfileRow({ profile, views, edit }: { profile: FirewallProfile; views: FirewallView[]; edit: () => void }) {
  const users = followersOf(profile.id, views).map((view) => view.name)
  return (
    <ListCard
      icon={ShieldCheckIcon}
      title={profile.name}
      onOpen={edit}
      wholeCard
      pills={<StatusPill size="sm" label={modeText(profile.policy)} data-testid="profile-mode" />}
      meta={<span className="break-words">{usedByText(users)}</span>}
      data-testid="profile-row"
      data-profile={profile.name}
    />
  )
}

function ComputerRow({ node, computer }: { node: NodeId; computer: Computer }) {
  return (
    <ListCard icon={MonitorIcon} title={computer.name} aside={<FirewallButton node={node} computer={computer} reachable />} data-testid="firewall-computer" data-computer={computer.name} />
  )
}

/** `node`'s profiles and the firewall of each of its computers, read while it is linked, or why it shows none. */
function MachineFirewalls({ node }: { node: NodeId }) {
  const offline = useApp((state) => nodeOffline(state, node))
  const { listing, error: listingError } = useNodeComputers(node, !offline)
  const { catalog, error } = useNodeFirewalls(node, !offline)
  const refresh = useApp((state) => state.refreshFirewalls)
  const refreshComputers = useApp((state) => state.refreshComputers)
  const machine = useApp((state) => machineLabel(state, node)) ?? node
  const [editing, setEditing] = useState<number | FirewallPolicy | undefined>(undefined)
  if (offline) return <Notice tone="warning" data-testid="firewalls-offline">{OFFLINE_UNLISTED}</Notice>
  if (error) return <FailedRead refusal={error} retry={() => void refresh(node)} data-testid="firewalls-failed" />
  if (listingError) return <FailedRead refusal={listingError} retry={() => void refreshComputers(node)} data-testid="computers-failed" />
  if (catalog === null || listing === null) return <p role="status" className="text-sm text-muted-foreground">{LOADING_FIREWALLS}</p>
  if (catalog.state === "outdated") return <Notice tone="warning" data-testid="firewalls-outdated">{firewallOutdated(machine)}</Notice>
  return (
    <div className="flex flex-col gap-4">
      {catalog.presets && <section className="flex flex-col gap-2" aria-labelledby={`presets-${node}`}>
        <h3 id={`presets-${node}`} className="text-sm font-medium">Built-in presets</h3>
        <p className="text-xs text-muted-foreground">Duplicate a preset to customize it as a shared profile. {DESTINATION_LIMIT}</p>
        <div className="divide-y rounded-lg border">
          {catalog.presets.map((preset) => (
            <details key={preset.id} className="px-3 text-sm" data-testid={`preset-${preset.id}`}>
              <summary className="cursor-pointer py-3 pointer-coarse:min-h-11">{preset.name} <span className="text-muted-foreground">v{preset.version}</span></summary>
              <div className="flex flex-col items-stretch gap-2 pb-3">
                <p>{effectiveText(preset.policy)}</p>
                {preset.policy.mode === "restricted" && <RuleList rules={preset.policy.rules} disabled />}
                <Button size="sm" variant="outline" className="self-start pointer-coarse:min-h-11" onClick={() => setEditing(preset.policy)} data-testid="preset-duplicate">Duplicate as profile</Button>
              </div>
            </details>
          ))}
        </div>
      </section>}
      <section className="flex flex-col gap-2" aria-labelledby={`profiles-${node}`}>
        <div className="flex flex-wrap items-center gap-2">
          <div className="flex min-w-0 flex-1 basis-64 flex-col">
            <h3 id={`profiles-${node}`} className="text-sm font-medium">{PROFILES}</h3>
            <p className="text-xs text-muted-foreground">{PROFILES_DETAIL}</p>
          </div>
          <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setEditing(NEW_PROFILE_POLICY)} data-testid="profile-new">
            <PlusIcon aria-hidden />
            {NEW_PROFILE}
          </Button>
        </div>
        {catalog.profiles.length === 0 ? (
          <EmptyState compact icon={ShieldCheckIcon} data-testid="profiles-empty">{NO_PROFILES}</EmptyState>
        ) : (
          <ul className="flex flex-col gap-2" data-testid="profiles">
            {catalog.profiles.map((profile) => <ProfileRow key={profile.id} profile={profile} views={catalog.computers} edit={() => setEditing(profile.id)} />)}
          </ul>
        )}
      </section>
      <section className="flex flex-col gap-2" aria-labelledby={`firewall-computers-${node}`}>
        <h3 id={`firewall-computers-${node}`} className="text-sm font-medium">{COMPUTERS}</h3>
        {listing.length === 0 ? (
          <EmptyState compact icon={MonitorIcon}>{NO_FIREWALL_COMPUTERS}</EmptyState>
        ) : (
          <ul className="flex flex-col gap-2" data-testid="firewall-computers">
            {listing.filter((computer) => computer.state !== "creating").map((computer) => <ComputerRow key={computer.id} node={node} computer={computer} />)}
          </ul>
        )}
      </section>
      {editing !== undefined && <ProfileSheet node={node} profile={typeof editing === "number" ? editing : null} initial={typeof editing === "number" ? undefined : editing} views={catalog.computers} close={() => setEditing(undefined)} />}
    </div>
  )
}

function MachineSection({ node }: { node: NodeId }) {
  const label = useApp((state) => machineLabel(state, node))
  const offline = useApp((state) => nodeOffline(state, node))
  return (
    <section className="flex min-w-0 flex-col gap-2" data-testid="firewalls-machine" data-node={node}>
      <h2 className="flex items-center gap-1.5 text-sm font-medium">
        <MachineMark node={node} className="size-3.5" />
        {label}
        {offline && <StatusPill size="sm" tone="warn" label={OFFLINE} />}
      </h2>
      <MachineFirewalls node={node} />
    </section>
  )
}

/** Each machine's firewall profiles and computers, grouped by machine once any is linked. */
export function FirewallsTab({ machines }: { machines: NodeId[] }) {
  if (machines.length === 1) return <MachineFirewalls node={machines[0]!} />
  return <div className="flex flex-col gap-6">{machines.map((node) => <MachineSection key={node} node={node} />)}</div>
}
