import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react"
import { cn } from "cn"
import { FolderOpenIcon, LoaderCircleIcon, PencilRulerIcon, PlusIcon, UploadIcon } from "lucide-react"
import { toast } from "sonner"

import { ADMIN_ACCESS, adminLabel } from "@/computers/admin"
import type { Computer, ComputerRefusal, Template, TemplateAnswer, TemplateSize } from "@/computers/api"
import { OFFLINE_POLICY } from "@/computers/firewall"
import {
  BASE,
  BASE_HINT,
  CANDIDATE_CHANGED,
  capacityText,
  CURRENT,
  DEFAULT_HOME_GIB,
  FOLLOW,
  FOLLOW_DETAIL,
  HOME_DISK,
  HOME_EXCLUDED,
  LATEST_SHOWN,
  NEW_LINKED,
  NEW_LINKED_DETAIL,
  NEW_TEMPLATE,
  NEW_TEMPLATE_DETAIL,
  NO_TEMPLATE_BASE,
  NOTES,
  NOTES_HINT,
  OFFLINE_START,
  PIN,
  PIN_DETAIL,
  PUBLISH_VERSION,
  PUBLISHING,
  publishedText,
  publishReach,
  publishTitle,
  readyText,
  SECRETS_WARNING,
  startingSize,
  templateBases,
  UPDATES,
  VERSION,
  versionsOf,
  versionText,
} from "@/computers/templates"
import { DRAFT_HOME_EXCLUDED, INITIAL_HOME, INITIAL_HOME_PUBLISH, INITIAL_HOME_SECRETS, SYSTEM, SYSTEM_PUBLISH, VIEW } from "@/computers/initial-home"
import { INDEPENDENT, INDEPENDENT_DETAIL, launchesOf } from "@/computers/launches"
import { GIB_NUMBER, sizeValue } from "@/computers/size"
import type { NodeId } from "@/lib/node"
import type { SpaceId } from "@/spaces/api"
import { isComputerRefusal, nodeComputers, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { DetailList, DetailRow } from "#web/components/surfaces/details"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Textarea } from "#web/components/ui/textarea"
import { Field } from "#web/env/env-sections"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { When } from "#web/apps/manage/parts"
import { useNewHome } from "#web/spaces/page-scope"
import { useNewComputer } from "./address"
import { CANCEL, CPUS, DISK, MachineSelect, MEMORY, NAME, NAME_HINT, NEW_COMPUTER, ON_THIS_MACHINE } from "./create-dialog"
import { FailedRead, MemoryNotice, sentence } from "./parts"
import { useStartingFirewall } from "./launch-network"

const MIB_PER_GIB = 1024
const REASON_CHANGED = "changed"
/** What a version's notes may hold: `MAX_NOTES_BYTES` in `caudra-computer/src/registry/templates/actions.rs`. */
const MAX_NOTES_BYTES = 4096
const ENCODER = new TextEncoder()
export const WHOLE = "Enter a whole number above zero."
export const NOTES_TOO_LONG = "Keep the notes under 4 KB."
export const STARTING = "Starting…"
export const CREATE_DRAFT = "Create draft"
export const CREATE_LINKED = "Create"
export const KEEPS_STARTING = "You can close this. It keeps starting and shows in the list."
export const READING_IMAGES = "Reading this machine's images…"
export const SOURCE = "Source"
export const NOT_INCLUDED = "Not included"
export const SIZE = "Capacity"
export const WHO_UPDATES = "Who updates"
export const CURRENT_STAYS = "The current version stays as it was."
export const PUBLISH_DETAIL = "Publishes the candidate you tried, exactly as it was sealed."

/** Why the node refused a template change. One refused because what it acted on changed or is in use adds that the
 * page now shows the template as it is. */
export function refusalText(refusal: ComputerRefusal): string {
  const reason = sentence(refusal.error)
  if (refusal.reason !== REASON_CHANGED) return reason
  return `${reason}${/[.!?]$/.test(reason) ? "" : "."} ${LATEST_SHOWN}`
}

export interface SizeDraft {
  cpus: string
  memory: string
  disk: string
  home: string
}

type SizeKey = keyof SizeDraft

const SIZE_LABELS: Record<SizeKey, string> = { cpus: CPUS, memory: MEMORY, disk: DISK, home: HOME_DISK }

function amount(key: SizeKey, text: string) {
  return sizeValue(key === "memory" ? "memory_mib" : key === "cpus" ? "cpus" : "disk_gib", text)
}

export function sizeOf(draft: SizeDraft): TemplateSize | null {
  const [cpus, memory, disk, home] = [amount("cpus", draft.cpus), amount("memory", draft.memory), amount("disk", draft.disk), amount("home", draft.home)]
  if (cpus === null || memory === null || disk === null || home === null) return null
  return { size: { cpus, memory_mib: memory, disk_gib: disk }, home_gib: home }
}

export function typedSize({ size, home_gib }: TemplateSize): SizeDraft {
  return { cpus: String(size.cpus), memory: String(size.memory_mib / MIB_PER_GIB), disk: String(size.disk_gib), home: String(home_gib) }
}

/** The size of `computer` as typed, else the defaults. */
function draftOf(computer: Computer | undefined): SizeDraft {
  return typedSize(computer ? { size: computer, home_gib: computer.home_gib ?? DEFAULT_HOME_GIB } : startingSize())
}

/** The CPUs, memory, system disk and `/home` disk, each required. */
export function SizeFields({ draft, change, disabled }: { draft: SizeDraft; change: (draft: SizeDraft) => void; disabled: boolean }) {
  const id = useId()
  return (
    <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
      {(Object.keys(SIZE_LABELS) as SizeKey[]).map((key) => {
        const invalid = amount(key, draft[key]) === null
        const memory = key === "memory"
        return (
          <Field key={key} id={`${id}-${key}`} label={SIZE_LABELS[key]} problem={invalid ? (memory ? GIB_NUMBER : WHOLE) : null}>
            <Input
              id={`${id}-${key}`}
              inputMode={memory ? "decimal" : "numeric"}
              value={draft[key]}
              disabled={disabled}
              aria-invalid={invalid}
              aria-describedby={invalid ? `${id}-${key}-hint` : undefined}
              onChange={(event) => change({ ...draft, [key]: event.target.value })}
              className="tabular-nums pointer-coarse:min-h-11"
              data-testid={`template-size-${key}`}
            />
          </Field>
        )
      })}
    </div>
  )
}

/** One of `choices` as radio cards under `label`, each telling what it means. */
export function ChoiceCards<T extends string>({ label, choices, value, choose, disabled }: { label: string; choices: { value: T; label: string; detail: string }[]; value: T; choose: (value: T) => void; disabled: boolean }) {
  const id = useId()
  return (
    <div className="flex flex-col gap-1 text-sm">
      <span id={`${id}-label`} className="font-medium">{label}</span>
      <div role="radiogroup" aria-labelledby={`${id}-label`} className="grid gap-1.5 sm:grid-cols-2">
        {choices.map((choice) => (
          <label key={choice.value} className={cn("flex min-h-11 cursor-pointer items-start gap-2 rounded-lg border p-2.5 has-checked:border-primary has-checked:bg-primary/5 has-focus-visible:ring-2 has-focus-visible:ring-ring", disabled && "cursor-not-allowed opacity-60")}>
            <input
              type="radio"
              name={id}
              value={choice.value}
              checked={value === choice.value}
              disabled={disabled}
              onChange={() => choose(choice.value)}
              aria-describedby={`${id}-${choice.value}`}
              className="mt-0.5 size-4 shrink-0 accent-primary"
              data-testid={`template-choice-${choice.value}`}
            />
            <span className="flex min-w-0 flex-col gap-0.5">
              <span className="font-medium">{choice.label}</span>
              <span id={`${id}-${choice.value}`} className="text-xs text-muted-foreground">{choice.detail}</span>
            </span>
          </label>
        ))}
      </div>
    </div>
  )
}

/** Runs a template change that starts a computer, which may take a while: the dialog may close meanwhile, and a refusal
 * that comes after shows as a toast. */
function useStarting(done: (answer: TemplateAnswer) => void) {
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const open = useRef(true)
  useEffect(() => {
    open.current = true
    return () => {
      open.current = false
    }
  }, [])
  const run = async (call: () => Promise<TemplateAnswer | ComputerRefusal>) => {
    setBusy(true)
    setFailure(null)
    const answer = await call()
    setBusy(false)
    if (!isComputerRefusal(answer)) done(answer)
    else if (open.current) setFailure(refusalText(answer))
    else toast.error(refusalText(answer))
  }
  return { busy, failure, run }
}

function SubmitLabel({ busy, icon, label }: { busy: boolean; icon: ReactNode; label: string }) {
  return (
    <>
      {busy ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : icon}
      {busy ? STARTING : label}
    </>
  )
}

/** Makes a template on one of `machines`, `on` or else the first unless the person picks another, from an image already there, which pins its digest, and starts its draft
 * offline. Answers the template once the draft runs. */
export function NewTemplateDialog({ machines, on, close, created }: { machines: NodeId[]; on?: NodeId; close: () => void; created: (node: NodeId, template: string) => void }) {
  const id = useId()
  const returnFocus = useFocusReturn(true)
  const newComputer = useNewComputer()
  const [picked, setPicked] = useState<NodeId | null>(on ?? null)
  const node = picked !== null && machines.includes(picked) ? picked : machines[0]!
  const images = useApp((state) => nodeComputers(state, node).images)
  const imagesError = useApp((state) => nodeComputers(state, node).imagesError)
  const readImages = useApp((state) => state.readComputerImages)
  const change = useApp((state) => state.changeTemplates)
  const [chosen, setChosen] = useState<string | null>(null)
  const [name, setName] = useState("")
  const [typed, setTyped] = useState<SizeDraft | null>(null)
  useEffect(() => void readImages(node), [readImages, node])
  const bases = templateBases(images)
  const base = bases.find((image) => image.id === chosen) ?? bases[0]
  const size = typed ?? typedSize(startingSize(base?.recommended_memory_mib))
  const asked = sizeOf(size)
  const { busy, failure, run } = useStarting((answer) => {
    if (answer.computer) created(node, answer.computer.id)
  })
  const ready = !busy && base !== undefined && name.trim() !== "" && asked !== null
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (!ready) return
    void run(() => change(node, { action: "draft", name: name.trim(), image: base.id, digest: base.local_digest, ...asked }))
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open) close() }}>
      <DialogContent onCloseAutoFocus={returnFocus} className="sm:max-w-lg" data-testid="template-new-dialog">
        <DialogHeader>
          <DialogTitle>{NEW_TEMPLATE}</DialogTitle>
          <DialogDescription>{NEW_TEMPLATE_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogForm onSubmit={submit} noValidate>
          <DialogBody className="flex flex-col gap-3">
            <MachineSelect machines={machines} node={node} pick={(machine) => { setPicked(machine); setChosen(null) }} disabled={busy} testId="template-new-machine" />
            {imagesError && images === null && <FailedRead refusal={imagesError} retry={() => void readImages(node)} />}
            {images === null && !imagesError && <p role="status" className="text-sm text-muted-foreground">{READING_IMAGES}</p>}
            {images !== null && bases.length === 0 && <Notice tone="warning" action={<Button type="button" size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => newComputer(node)} data-testid="template-no-base-create">{NEW_COMPUTER}</Button>} data-testid="template-no-base">{NO_TEMPLATE_BASE}</Notice>}
            {base && (
              <div className="flex flex-col gap-1 text-sm">
                <span id={`${id}-base`} className="font-medium">{BASE}</span>
                <Select value={base.id} disabled={busy} onValueChange={setChosen}>
                  <SelectTrigger aria-labelledby={`${id}-base`} aria-describedby={`${id}-base-hint`} className="w-full pointer-coarse:min-h-11" data-testid="template-new-base"><SelectValue /></SelectTrigger>
                  <SelectContent>
                    {bases.map((option) => (
                      <SelectItem key={option.id} value={option.id} className="pointer-coarse:min-h-11">
                        <span className="min-w-0 truncate">{option.title ?? option.id}</span>
                        <span className="ml-auto pl-3 text-xs text-muted-foreground">{ON_THIS_MACHINE}</span>
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                <span id={`${id}-base-hint`} className="text-xs text-muted-foreground">{BASE_HINT}</span>
              </div>
            )}
            <Field id={`${id}-name`} label={NAME} hint={NAME_HINT} problem={null}>
              <Input id={`${id}-name`} autoFocus value={name} disabled={busy} autoComplete="off" autoCapitalize="none" spellCheck={false} onChange={(event) => setName(event.target.value)} className="font-mono pointer-coarse:min-h-11" data-testid="template-new-name" />
            </Field>
            <SizeFields draft={size} change={setTyped} disabled={busy} />
            <MemoryNotice recommendedMib={base?.recommended_memory_mib} memoryMib={amount("memory", size.memory)} />
            <p className="text-xs text-muted-foreground">{`${OFFLINE_START} ${HOME_EXCLUDED}`}</p>
            {busy && <p role="status" className="text-xs text-muted-foreground">{KEEPS_STARTING}</p>}
            {failure && <Notice tone="danger" role="alert" data-testid="template-new-failed"><ServerText message={failure} /></Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={close} className="pointer-coarse:min-h-11">{CANCEL}</Button>
            <Button type="submit" disabled={!ready} aria-busy={busy} className="pointer-coarse:min-h-11" data-testid="template-new-submit">
              <SubmitLabel busy={busy} icon={<PencilRulerIcon aria-hidden />} label={CREATE_DRAFT} />
            </Button>
          </DialogFooter>
        </DialogForm>
      </DialogContent>
    </Dialog>
  )
}

/** The fields and buttons that start a computer linked to `template` on `node`: its name, which the caller keeps, the
 * published version, following the template or staying on that version, and its size, the draft's unless the person types
 * another. `before` renders above them, such as where it runs, told whether the computer is starting. It goes to `space`,
 * or to General without one. */
export function LinkedForm({ node, template, draft, version: initial, name, setName, before, space, leave, testId }: {
  node: NodeId
  template: Template
  draft: Computer | undefined
  version?: number
  name: string
  setName: (name: string) => void
  before: (busy: boolean) => ReactNode
  space: SpaceId | undefined
  leave: () => void
  testId: string
}) {
  const id = useId()
  const change = useApp((state) => state.changeTemplates)
  const versions = versionsOf(template)
  const [version, setVersion] = useState(initial ?? template.current ?? versions[0]?.version ?? null)
  const launch = useApp((state) => state.launchComputer)
  const launches = useApp((state) => launchesOf(nodeComputers(state, node).templates))
  const [follow, setFollow] = useState<"follow" | "pin" | "independent">(initial === undefined || initial === template.current ? "follow" : "pin")
  const [size, setSize] = useState(() => draftOf(draft))
  const asked = sizeOf(size)
  const { busy, failure, run } = useStarting((answer) => {
    if (answer.computer) toast.success(readyText(answer.computer.name))
    leave()
  })
  const network = useStartingFirewall(node, OFFLINE_POLICY, [template.id, version, follow, name], busy)
  const ready = network.ready && !busy && version !== null && name.trim() !== "" && asked !== null
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (!ready) return
    const request = { name: name.trim(), template: template.id, version, space, ...asked, ...(network.firewall && { firewall: network.firewall }) }
    if (follow === "independent") {
      void run(async () => {
        const answer = await launch(node, { action: "independent", ...request })
        return isComputerRefusal(answer) ? answer : { computer: answer ?? undefined }
      })
      return
    }
    void run(() => change(node, { action: "link", follow: follow === "follow", ...request }))
  }
  return (
    <DialogForm onSubmit={submit} noValidate>
      <DialogBody className="flex flex-col gap-3">
        {before(busy)}
        <div className="flex flex-col gap-1 text-sm">
          <span id={`${id}-version`} className="font-medium">{VERSION}</span>
          <Select value={version === null ? "" : String(version)} disabled={busy} onValueChange={(value) => setVersion(Number(value))}>
            <SelectTrigger aria-labelledby={`${id}-version`} className="w-full pointer-coarse:min-h-11" data-testid={`${testId}-version`}><SelectValue /></SelectTrigger>
            <SelectContent>
              {versions.map((option) => (
                <SelectItem key={option.id} value={String(option.version)} className="pointer-coarse:min-h-11">
                  <span>{versionText(option.version)}</span>
                  {option.version === template.current && <span className="ml-auto pl-3 text-xs text-muted-foreground">{CURRENT}</span>}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
        <ChoiceCards
          label={UPDATES}
          value={follow}
          choose={setFollow}
          disabled={busy}
          choices={[
            { value: "follow", label: FOLLOW, detail: FOLLOW_DETAIL },
            { value: "pin", label: PIN, detail: PIN_DETAIL },
            ...(launches ? [{ value: "independent" as const, label: INDEPENDENT, detail: INDEPENDENT_DETAIL }] : []),
          ]}
        />
        <Field id={`${id}-name`} label={NAME} hint={NAME_HINT} problem={null}>
          <Input id={`${id}-name`} autoFocus value={name} disabled={busy} autoComplete="off" autoCapitalize="none" spellCheck={false} onChange={(event) => setName(event.target.value)} className="font-mono pointer-coarse:min-h-11" data-testid={`${testId}-name`} />
        </Field>
        <SizeFields draft={size} change={setSize} disabled={busy} />
        <MemoryNotice recommendedMib={draft?.capabilities.recommended_memory_mib} memoryMib={amount("memory", size.memory)} />
        {network.editor ?? <p className="text-xs text-muted-foreground">{OFFLINE_START}</p>}
        {busy && <p role="status" className="text-xs text-muted-foreground">{KEEPS_STARTING}</p>}
        {failure && <Notice tone="danger" role="alert" data-testid={`${testId}-failed`}><ServerText message={failure} /></Notice>}
      </DialogBody>
      <DialogFooter>
        <Button type="button" variant="outline" onClick={leave} className="pointer-coarse:min-h-11">{CANCEL}</Button>
        <Button type="submit" disabled={!ready} aria-busy={busy} className="pointer-coarse:min-h-11" data-testid={`${testId}-submit`}>
          <SubmitLabel busy={busy} icon={<PlusIcon aria-hidden />} label={CREATE_LINKED} />
        </Button>
      </DialogFooter>
    </DialogForm>
  )
}

/** Starts a computer linked to `template` on `node`, on `version` when given. */
export function LinkedComputerDialog({ node, template, draft, version, close }: { node: NodeId; template: Template; draft: Computer | undefined; version?: number; close: () => void }) {
  const returnFocus = useFocusReturn(true)
  const home = useNewHome({ node })
  const [name, setName] = useState("")
  return (
    <Dialog open onOpenChange={(open) => { if (!open) close() }}>
      <DialogContent onCloseAutoFocus={returnFocus} className="sm:max-w-lg" data-testid="template-link-dialog">
        <DialogHeader>
          <DialogTitle>{`${NEW_LINKED} from ${template.name}`}</DialogTitle>
          <DialogDescription>{NEW_LINKED_DETAIL}</DialogDescription>
        </DialogHeader>
        <LinkedForm node={node} template={template} draft={draft} version={version} name={name} setName={setName} before={() => home.field} space={home.space} leave={close} testId="template-link" />
      </DialogContent>
    </Dialog>
  )
}

/** Publishes the tried candidate `system` as the template's next version: its notes, what goes in and what does not,
 * and who updates and who stays. Stays open on why the node refused it. */
export function PublishDialog({ node, template, system: systemId, linked, close, viewHome, summary }: { node: NodeId; template: Template; system: number; linked: Computer[]; close: () => void; viewHome?: () => void; summary?: string }) {
  const id = useId()
  const returnFocus = useFocusReturn(true)
  const change = useApp((state) => state.changeTemplates)
  const [notes, setNotes] = useState("")
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<ComputerRefusal | null>(null)
  const system = template.systems.find((candidate) => candidate.id === systemId)
  const publishable = system?.state === "tested"
  const next = Math.max(0, ...versionsOf(template).map((version) => version.version)) + 1
  const tooLong = ENCODER.encode(notes).length > MAX_NOTES_BYTES
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (busy || tooLong || !publishable) return
    setBusy(true)
    setFailure(null)
    const answer = await change(node, { action: "publish", template: template.id, revision: template.revision, system: systemId, notes: notes.trim() })
    setBusy(false)
    if (isComputerRefusal(answer)) {
      setFailure(answer)
      return
    }
    toast.success(publishedText(template.name, answer.version ?? next))
    close()
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open && !busy) close() }}>
      <DialogContent onCloseAutoFocus={returnFocus} className="sm:max-w-lg" data-testid="template-publish-dialog">
        <DialogHeader>
          <DialogTitle>{`${publishTitle(template.name)} ${versionText(next)}`}</DialogTitle>
          <DialogDescription>{PUBLISH_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogForm onSubmit={(event) => void submit(event)} noValidate>
          <DialogBody className="flex flex-col gap-3">
            {failure && (
              <Notice tone="danger" role="alert" data-testid="template-publish-failed" data-reason={failure.reason ?? undefined}>
                <ServerText message={refusalText(failure)} />
                <span>{CURRENT_STAYS}</span>
              </Notice>
            )}
            {!publishable && <Notice tone="warning" role="status" data-testid="template-publish-gone">{CANDIDATE_CHANGED}</Notice>}
            <Field id={`${id}-notes`} label={NOTES} hint={NOTES_HINT} problem={tooLong ? NOTES_TOO_LONG : null}>
              <Textarea id={`${id}-notes`} autoFocus value={notes} disabled={busy} aria-invalid={tooLong} aria-describedby={`${id}-notes-hint`} onChange={(event) => setNotes(event.target.value)} className="min-h-16" data-testid="template-publish-notes" />
            </Field>
            <DetailList>
              {system && <DetailRow name={SOURCE}><span>Sealed <When at={system.sealed_ms} /></span></DetailRow>}
              <DetailRow name={SYSTEM}>{SYSTEM_PUBLISH}</DetailRow>
              {viewHome && (
                <DetailRow name={INITIAL_HOME}>
                  <span className="flex flex-col items-start gap-1" data-testid="template-publish-initial-home">
                    <span>{INITIAL_HOME_PUBLISH}</span>
                    {summary && <span className="font-medium" data-testid="template-publish-home-summary">{summary}</span>}
                    <Button type="button" size="xs" variant="outline" disabled={busy} className="pointer-coarse:min-h-11" onClick={viewHome} data-testid="template-publish-view-home">
                      <FolderOpenIcon aria-hidden />
                      {VIEW}
                    </Button>
                  </span>
                </DetailRow>
              )}
              <DetailRow name={NOT_INCLUDED}>{viewHome ? DRAFT_HOME_EXCLUDED : HOME_EXCLUDED}</DetailRow>
              {system && <DetailRow name={SIZE}>{capacityText(system.size_bytes)}</DetailRow>}
              {system?.admin && <DetailRow name={ADMIN_ACCESS}><span data-testid="template-publish-admin">{adminLabel(system.admin)}</span></DetailRow>}
            </DetailList>
            <Notice tone="warning">{viewHome ? INITIAL_HOME_SECRETS : SECRETS_WARNING}</Notice>
            <section aria-labelledby={`${id}-who`} className="flex flex-col gap-1 text-sm">
              <h3 id={`${id}-who`} className="font-medium">{WHO_UPDATES}</h3>
              <ul className="flex list-disc flex-col gap-0.5 pl-5 text-xs" data-testid="template-publish-reach">
                {publishReach(linked, next).map((line) => <li key={line}>{line}</li>)}
              </ul>
            </section>
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" disabled={busy} onClick={close} className="pointer-coarse:min-h-11">{CANCEL}</Button>
            <Button type="submit" disabled={busy || tooLong || !publishable} aria-busy={busy} className="pointer-coarse:min-h-11" data-testid="template-publish-submit">
              {busy ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <UploadIcon aria-hidden />}
              {busy ? PUBLISHING : `${PUBLISH_VERSION} ${versionText(next)}`}
            </Button>
          </DialogFooter>
        </DialogForm>
      </DialogContent>
    </Dialog>
  )
}
