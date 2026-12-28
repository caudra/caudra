import { useId, useState, type FormEvent, type KeyboardEvent } from "react"
import { LoaderCircleIcon, MonitorIcon, PlusIcon, ReplaceIcon, ServerIcon, ShieldCheckIcon, Trash2Icon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import type { Computer, ComputerRefusal } from "@/computers/api"
import { itemKey, selectProfile } from "@/computers/bulk"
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
  LOADING_FIREWALLS,
  MAX_PROFILE_NAME,
  modeText,
  NEW_PROFILE,
  NO_CHANGES,
  NO_FIREWALL_COMPUTERS,
  NO_PROFILES,
  NOT_USED,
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
  sourceOf,
  targetOf,
  TRY_AGAIN,
  usedByText,
  outcomeOf,
  type FirewallPolicy,
  type FirewallProfile,
  type FirewallView,
} from "@/computers/firewall"
import {
  EDIT_ON_HUB,
  hubOriginOf,
  KEEP_LOCAL,
  keptText,
  MANAGED_ELSEWHERE,
  REPLACE,
  REPLACE_DETAIL,
  REPLACE_NONE,
  REPLACE_USING,
  REPLACE_WITH,
  replacedText,
  REPLACING,
  replaceTitle,
  SOURCE_DETAILS,
  SOURCE_LABELS,
} from "@/computers/hub-firewall"
import { useNodeComputers } from "@/headless/use-computers"
import { useNodeFirewalls } from "@/headless/use-firewalls"
import { useHubFirewall } from "@/headless/use-hub-firewall"
import type { NodeId } from "@/lib/node"
import { isComputerRefusal, machineLabel, nodeComputers, nodeFirewalls, nodeOffline, useApp, type AppState } from "@/store"
import { ActionCard } from "#web/components/surfaces/action-card"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky, StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Input } from "#web/components/ui/input"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { Field } from "#web/env/env-sections"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { isTextField } from "#web/lib/soft-keyboard"
import { MachineMark } from "#web/nodes/machine-mark"
import { NO_SELECTION, pick, type Selection } from "#web/workbench/selection"
import { useNewComputer } from "./address"
import { BuiltInPresets } from "./built-in-presets"
import { OFFLINE, OFFLINE_UNLISTED } from "./computer-card"
import { canCreate } from "./creatable"
import { NEW_COMPUTER } from "./create-dialog"
import { Checker, Limits, PolicyEditor, RefusalNotice, useAccessReview } from "./firewall-rules"
import { FirewallButton, Followers, ProfileSelect, ResultList } from "./firewall-sheet"
import { HubProfiles } from "./hub-profiles"
import { actionsFor, FailedRead } from "./parts"
import { ProfilesBulkBar, type ChosenProfile } from "./profile-selection"

const NEW_PROFILE_POLICY = policyOf("restricted", [])
/** With Ctrl or Command, chooses every profile the tab shows. */
const SELECT_ALL_KEY = "a"

/** Whether the bar can take a machine's profile: its own or a detached copy, never a hub's live copy. */
const selectable = (profile: FirewallProfile) => sourceOf(profile).kind !== "hub"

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

/** Switches the computers on detached profile `profile` to another of the machine's profiles, then deletes it. `create`
 * leaves it to make a profile while the machine has no other. */
function ReplaceSheet({ node, profile, profiles, views, create, close }: { node: NodeId; profile: FirewallProfile; profiles: FirewallProfile[]; views: FirewallView[]; create: () => void; close: () => void }) {
  const id = useId()
  const returnFocus = useFocusReturn(true)
  const machine = useApp((state) => machineLabel(state, node)) ?? node
  const changeFirewall = useApp((state) => state.changeFirewall)
  const removeProfile = useApp((state) => state.removeFirewallProfile)
  const others = profiles.filter((candidate) => candidate.id !== profile.id)
  const [chosenId, setChosenId] = useState(others[0]?.id)
  const [busy, setBusy] = useState(false)
  const [results, setResults] = useState<FirewallView[] | null>(null)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const [said, setSaid] = useState<string | null>(null)
  const chosen = others.find((candidate) => candidate.id === chosenId)
  const followers = followersOf(profile.id, views)
  const blocked = chosen ? followers.filter((follower) => followerProblem(follower, chosen.policy) !== null) : []
  const access = useAccessReview(followers, chosen?.policy ?? profile.policy, chosen ? profileReview(chosen, views) : null, busy)
  const ready = access.ready && !busy && said === null && chosen !== undefined && blocked.length === 0

  const replace = async () => {
    if (!ready || !chosen) return
    setBusy(true)
    setRefusal(null)
    const changed = new Map<string, FirewallView>()
    for (const follower of followers) {
      const target = targetOf(follower)
      if (!target) continue
      const answer = await changeFirewall(node, { action: "attach", target, profile: chosen.id, revision: chosen.revision })
      if (isComputerRefusal(answer)) {
        setRefusal(answer)
        break
      }
      for (const result of answer) changed.set(result.id, result)
    }
    const switched = [...changed.values()]
    setResults(switched)
    const moved = switched.filter((result) => outcomeOf(result).tone !== "error").length
    const refused = moved < followers.length ? undefined : await removeProfile(node, profile.id, profile.revision)
    setBusy(false)
    if (refused) setRefusal(refused)
    else if (refused === null) setSaid(replacedText(profile.name, moved))
  }

  return (
    <Sheet open onOpenChange={(next) => { if (!next) close() }}>
      <SheetContent onCloseAutoFocus={returnFocus} className="gap-0 pt-[env(safe-area-inset-top)] data-[side=right]:w-full data-[side=right]:sm:max-w-lg" data-testid="profile-replace-sheet">
        <SheetHeader className="border-b">
          <SheetTitle>{replaceTitle(profile.name)}</SheetTitle>
          <SheetDescription>{`${machine} · ${REPLACE_DETAIL}`}</SheetDescription>
        </SheetHeader>
        <SheetBody className="flex flex-col gap-4 py-4">
          {said && <p role="status" className="text-sm" data-testid="profile-replace-said">{said}</p>}
          {refusal && <RefusalNotice refusal={refusal} testId="profile-replace-refused" />}
          {others.length === 0 ? (
            <Notice tone="info" action={<Button type="button" size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={create} data-testid="profile-replace-create">{NEW_PROFILE}</Button>} data-testid="profile-replace-none">{REPLACE_NONE}</Notice>
          ) : (
            <div className="flex flex-col gap-1 text-sm">
              <span id={`${id}-using`} className="font-medium">{REPLACE_USING}</span>
              <ProfileSelect labelledBy={`${id}-using`} value={String(chosenId)} profiles={others} views={views} disabled={busy || said !== null} onChange={(value) => setChosenId(Number(value))} testId="profile-replace-with" />
            </div>
          )}
          {chosen && <PolicyEditor key={chosen.id} node={node} policy={chosen.policy} disabled={busy} />}
          {followers.length === 0 ? <p className="text-sm text-muted-foreground">{NOT_USED}</p> : chosen && !results && <Followers followers={followers} policy={chosen.policy} />}
          {access.prompt}
          {results && results.length > 0 && <ResultList results={results} label={CHANGES} />}
        </SheetBody>
        <SheetFooter className="border-t bg-muted/50 pb-[max(1rem,env(safe-area-inset-bottom))]">
          <div className="grid grid-cols-2 gap-2 sm:flex sm:justify-end">
            <Button type="button" variant="outline" className="pointer-coarse:min-h-11" onClick={close}>{results || said ? DONE : CANCEL}</Button>
            <Button type="button" disabled={!ready} aria-busy={busy} className="pointer-coarse:min-h-11" onClick={() => void replace()} data-testid="profile-replace-apply">
              {busy && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
              {busy ? REPLACING : REPLACE}
            </Button>
          </div>
        </SheetFooter>
      </SheetContent>
    </Sheet>
  )
}

/** What a profile row offers: the machine's own opens to edit, a hub's copy leads to the hub, and a detached copy can
 * become the machine's own or give way to another. */
interface ProfileActions {
  edit: () => void
  editOnHub: (id: string) => void
  keep: () => void
  replace: () => void
}

function ProfileRow({ profile, views, selected, select, actions }: { profile: FirewallProfile; views: FirewallView[]; selected: boolean | null; select: (adding: boolean) => void; actions: ProfileActions }) {
  const users = followersOf(profile.id, views).map((view) => view.name)
  const source = sourceOf(profile)
  const origin = useApp((state) => hubOriginOf(state.hubFirewall.listing, profile))
  const elsewhere = useApp((state) => source.kind === "hub" && source.hub !== state.info?.node_id)
  const toHub = source.kind === "hub" && origin ? () => actions.editOnHub(origin.profile.id) : undefined
  const open = source.kind === "local" ? actions.edit : toHub
  return (
    <ListCard
      icon={ShieldCheckIcon}
      title={profile.name}
      onOpen={open}
      wholeCard={open !== undefined}
      leading={selected !== null && (
        <Checkbox
          checked={selected}
          onClick={(event) => { event.preventDefault(); select(event.shiftKey) }}
          aria-label={selectProfile(profile.name)}
          className="mt-2 pointer-coarse:size-5"
          data-testid="profile-select"
        />
      )}
      pills={<>
        <StatusPill size="sm" label={modeText(profile.policy)} data-testid="profile-mode" />
        {source.kind !== "local" && <StatusPill size="sm" tone={source.kind === "hub" ? "busy" : "warn"} label={SOURCE_LABELS[source.kind]} title={SOURCE_DETAILS[source.kind]} data-testid="profile-source" />}
      </>}
      meta={<span className="break-words">{usedByText(users)}</span>}
      aside={toHub && (
        <Button type="button" size="sm" variant="ghost" className="pointer-coarse:min-h-11" onClick={toHub} data-testid="profile-edit-on-hub">
          <ServerIcon aria-hidden />
          <span className="max-sm:sr-only">{EDIT_ON_HUB}</span>
        </Button>
      )}
      menu={source.kind === "detached" && <RowMenu label={actionsFor(profile.name)} testId="profile-menu" actions={[
        { label: KEEP_LOCAL, icon: ShieldCheckIcon, onSelect: actions.keep, testId: "profile-keep" },
        { label: REPLACE_WITH, icon: ReplaceIcon, movesFocus: true, onSelect: actions.replace, testId: "profile-replace" },
      ]} />}
      data-testid="profile-row"
      data-profile={profile.name}
      data-source={source.kind}
    >
      {source.kind === "detached" && <p className="text-xs text-muted-foreground">{SOURCE_DETAILS.detached}</p>}
      {elsewhere && <p className="text-xs text-muted-foreground">{MANAGED_ELSEWHERE}</p>}
    </ListCard>
  )
}

function ComputerRow({ node, computer }: { node: NodeId; computer: Computer }) {
  return (
    <ListCard icon={MonitorIcon} title={computer.name} aside={<FirewallButton node={node} computer={computer} reachable />} data-testid="firewall-computer" data-computer={computer.name} />
  )
}

/** What a machine's section needs from the tab: which profiles are chosen, and the way to the hub's. */
interface Choosing {
  selection: Selection
  select: (key: string, adding: boolean) => void
  editOnHub: (id: string) => void
}

/** `node`'s profiles and the firewall of each of its computers, read while it is linked, or why it shows none. `presets` adds the built-in
 * presets, while no hub section shows them. */
function MachineFirewalls({ node, choosing, presets = false }: { node: NodeId; choosing: Choosing; presets?: boolean }) {
  const offline = useApp((state) => nodeOffline(state, node))
  const { listing, error: listingError } = useNodeComputers(node, !offline)
  const { catalog, error } = useNodeFirewalls(node, !offline)
  const refresh = useApp((state) => state.refreshFirewalls)
  const refreshComputers = useApp((state) => state.refreshComputers)
  const keepProfile = useApp((state) => state.keepFirewallProfile)
  const machine = useApp((state) => machineLabel(state, node)) ?? node
  const [editing, setEditing] = useState<number | FirewallPolicy | undefined>(undefined)
  const [replacing, setReplacing] = useState<FirewallProfile | null>(null)
  const newComputer = useNewComputer()
  const canAdd = useApp((state) => canCreate(state, node))
  const create = () => setEditing(NEW_PROFILE_POLICY)
  const [said, setSaid] = useState<string | null>(null)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const keep = async (profile: FirewallProfile) => {
    setSaid(null)
    setRefusal(null)
    const answer = await keepProfile(node, profile.id, profile.revision)
    if (isComputerRefusal(answer)) setRefusal(answer)
    else setSaid(keptText(answer.name))
  }
  if (offline) return <Notice tone="warning" data-testid="firewalls-offline">{OFFLINE_UNLISTED}</Notice>
  if (error) return <FailedRead refusal={error} retry={() => void refresh(node)} data-testid="firewalls-failed" />
  if (listingError) return <FailedRead refusal={listingError} retry={() => void refreshComputers(node)} data-testid="computers-failed" />
  if (catalog === null || listing === null) return <p role="status" className="text-sm text-muted-foreground">{LOADING_FIREWALLS}</p>
  if (catalog.state === "outdated") return <Notice tone="warning" data-testid="firewalls-outdated">{firewallOutdated(machine)}</Notice>
  return (
    <div className="flex flex-col gap-4">
      <section className="flex flex-col gap-2" aria-labelledby={`profiles-${node}`}>
        <Sticky className="-mx-4 -mt-1 -mb-1.25 flex flex-wrap items-center gap-2 px-4 py-1 max-sm:static max-sm:data-stuck:border-transparent">
          <div className="flex min-w-0 flex-1 basis-64 flex-col">
            <h3 id={`profiles-${node}`} className="text-sm font-medium">{PROFILES}</h3>
            <p className="text-xs text-muted-foreground">{PROFILES_DETAIL}</p>
          </div>
          {catalog.profiles.length > 0 && (
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={create} data-testid="profile-new">
              <PlusIcon aria-hidden />
              {NEW_PROFILE}
            </Button>
          )}
        </Sticky>
        {said && <p role="status" className="text-sm" data-testid="profile-said">{said}</p>}
        {refusal && <RefusalNotice refusal={refusal} testId="profile-refused" />}
        {catalog.profiles.length === 0 ? (
          <ActionCard title={NEW_PROFILE} detail={NO_PROFILES} onClick={create} data-testid="profile-new" />
        ) : (
          <ul className="flex flex-col gap-2" data-testid="profiles">
            {catalog.profiles.map((profile) => {
              const key = itemKey(node, profile.id)
              return (
                <ProfileRow
                  key={profile.id}
                  profile={profile}
                  views={catalog.computers}
                  selected={selectable(profile) ? choosing.selection.paths.has(key) : null}
                  select={(adding) => choosing.select(key, adding)}
                  actions={{ edit: () => setEditing(profile.id), editOnHub: choosing.editOnHub, keep: () => void keep(profile), replace: () => setReplacing(profile) }}
                />
              )
            })}
          </ul>
        )}
      </section>
      {presets && catalog.presets && <BuiltInPresets presets={catalog.presets} duplicate={setEditing} />}
      <section className="flex flex-col gap-2" aria-labelledby={`firewall-computers-${node}`}>
        <Sticky className="-mx-4 -mt-1 -mb-1.25 px-4 py-1"><h3 id={`firewall-computers-${node}`} className="text-sm font-medium">{COMPUTERS}</h3></Sticky>
        {listing.length === 0 ? (
          canAdd
            ? <ActionCard title={NEW_COMPUTER} detail={NO_FIREWALL_COMPUTERS} onClick={() => newComputer(node)} data-testid="firewall-computers-empty" />
            : <EmptyState compact icon={MonitorIcon} data-testid="firewall-computers-empty">{NO_FIREWALL_COMPUTERS}</EmptyState>
        ) : (
          <ul className="flex flex-col gap-2" data-testid="firewall-computers">
            {listing.filter((computer) => computer.state !== "creating").map((computer) => <ComputerRow key={computer.id} node={node} computer={computer} />)}
          </ul>
        )}
      </section>
      {editing !== undefined && <ProfileSheet node={node} profile={typeof editing === "number" ? editing : null} initial={typeof editing === "number" ? undefined : editing} views={catalog.computers} close={() => setEditing(undefined)} />}
      {replacing && <ReplaceSheet node={node} profile={replacing} profiles={catalog.profiles} views={catalog.computers} create={() => { setReplacing(null); create() }} close={() => setReplacing(null)} />}
    </div>
  )
}

function MachineSection({ node, choosing }: { node: NodeId; choosing: Choosing }) {
  const label = useApp((state) => machineLabel(state, node))
  const offline = useApp((state) => nodeOffline(state, node))
  return (
    <section className="flex min-w-0 flex-col gap-2" data-testid="firewalls-machine" data-node={node}>
      <StickyStack
        className="-mx-4 -mt-1.5 -mb-1.75 px-4 py-1.5"
        header={
          <h2 className="flex items-center gap-1.5 text-sm font-medium">
            <MachineMark node={node} className="size-3.5" />
            {label}
            {offline && <StatusPill size="sm" tone="warn" label={OFFLINE} />}
          </h2>
        }
      >
        <MachineFirewalls node={node} choosing={choosing} />
      </StickyStack>
    </section>
  )
}

/** Whether `node`'s section shows its profiles: it is online and the page read both its firewalls and its computers. */
function showsProfiles(state: AppState, node: NodeId): boolean {
  const computers = nodeComputers(state, node)
  return !nodeOffline(state, node) && nodeFirewalls(state, node).error === null && computers.listing !== null && computers.error === null
}

/** Each machine's own profiles the tab shows, in the order shown, which the bar can move to the hub or delete. */
function useChoosable(machines: readonly NodeId[]): ChosenProfile[] {
  const catalogs = useApp(useShallow((state) => machines.map((node) => (showsProfiles(state, node) ? nodeFirewalls(state, node).catalog : null))))
  return machines.flatMap((node, index) => {
    const catalog = catalogs[index]
    if (catalog?.state !== "ready") return []
    return catalog.profiles.filter(selectable).map((profile) => ({ key: itemKey(node, profile.id), node, profile, used: followersOf(profile.id, catalog.computers).length > 0 }))
  })
}

/** The hub's firewall profiles, then each machine's profiles and computers, grouped by machine once any is linked.
 * A server on its own shows no hub section until it keeps a hub profile. `editing` names the hub profile whose sheet the
 * address opens. */
export function FirewallsTab({ machines, editing, edit }: { machines: NodeId[]; editing: string | undefined; edit: (id: string | undefined) => void }) {
  const choosable = useChoosable(machines)
  const [selection, setSelection] = useState<Selection>(NO_SELECTION)
  const keys = choosable.map((item) => item.key)
  const shown = [...selection.paths].filter((key) => keys.includes(key))
  if (shown.length !== selection.paths.size) setSelection({ paths: new Set(shown), anchor: selection.anchor !== null && keys.includes(selection.anchor) ? selection.anchor : null })
  const chosen = choosable.filter((item) => selection.paths.has(item.key))
  const grouped = machines.length > 1
  const { listing } = useHubFirewall(true)
  const hub = grouped || (listing?.profiles.length ?? 0) > 0
  const choosing: Choosing = {
    selection,
    select: (key, adding) => setSelection((current) => pick(current, keys, key, adding ? "add" : "toggle")),
    editOnHub: edit,
  }
  const shortcuts = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.defaultPrevented || !(event.target instanceof Element) || !event.currentTarget.contains(event.target) || isTextField(event.target)) return
    if (event.key === "Escape" && chosen.length > 0) {
      event.preventDefault()
      setSelection(NO_SELECTION)
    } else if (event.key.toLowerCase() === SELECT_ALL_KEY && (event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey && keys.length > 0) {
      event.preventDefault()
      setSelection({ paths: new Set(keys), anchor: selection.anchor })
    }
  }
  return (
    <div className="flex flex-col gap-6" onKeyDown={shortcuts}>
      {hub && <HubProfiles editing={editing} edit={edit} />}
      {grouped ? machines.map((node) => <MachineSection key={node} node={node} choosing={choosing} />) : <MachineFirewalls node={machines[0]!} choosing={choosing} presets={!hub} />}
      <ProfilesBulkBar
        chosen={chosen}
        grouped={grouped}
        clear={() => setSelection(NO_SELECTION)}
        deselect={(done) => setSelection((current) => ({ paths: new Set([...current.paths].filter((key) => !done.includes(key))), anchor: current.anchor }))}
      />
    </div>
  )
}
