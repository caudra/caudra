import { useEffect, useId, useState, type FormEvent, type ReactNode } from "react"
import { PlusIcon } from "lucide-react"
import { cn } from "cn"

import { adminSupported } from "@/computers/admin"
import type { ComputerImage, CreateComputer, ImageArchive } from "@/computers/api"
import { policyOf } from "@/computers/firewall"
import { GIB_NUMBER, sizeValue } from "@/computers/size"
import type { NodeId } from "@/lib/node"
import type { SpaceId } from "@/spaces/api"
import { isComputerRefusal, machineLabel, nodeComputers, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { DialogBody, DialogFooter, DialogForm } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectSeparator, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Field } from "#web/env/env-sections"
import { formatBytes } from "@/lib/bytes"
import { MachineMark } from "#web/nodes/machine-mark"
import { RestrictAdminField } from "./admin-access"
import { FailedRead, MemoryNotice, sentence } from "./parts"
import { useStartingFirewall } from "./launch-network"

export const NEW_COMPUTER = "New computer"
export const NEW_COMPUTER_DETAIL = "It shows in the list right away and starts once its image is ready. Leave a size empty to use the server's default."
export const MACHINE = "Machine"
export const IMAGE = "Image"
export const OTHER_IMAGE = "Other image"
export const LOAD_ARCHIVE = "Load from archive…"
export const IMAGE_REFERENCE = "Image reference"
export const IMAGE_REFERENCE_HINT = "Any OCI image, such as docker.io/library/debian:stable."
export const ARCHIVE_PATH = "Archive path"
export const ARCHIVE_PATH_HINT = "The full path of an image archive on that machine, such as one docker save wrote."
export const CHECKING_ARCHIVE = "Reading the archive…"
export const ARCHIVE_UNNAMED = "The archive names no image. Load it with caudra computer image load <archive> --tag <name>."
export const ON_THIS_MACHINE = "On this machine"
export const DOWNLOAD = "Download"
export const NOT_AVAILABLE = "Not available"
export const NAME = "Name"
export const NAME_HINT = "Lowercase letters, digits and hyphens, starting with a letter."
export const CPUS = "CPUs"
export const MEMORY = "Memory (GiB)"
export const DISK = "Disk (GiB)"
export const DEFAULT = "Default"
export const CREATE = "Create"
export const CREATING = "Creating…"
export const CANCEL = "Cancel"
export const WHOLE_NUMBER = "Enter a whole number above zero, or leave it empty."
/** The Select values of the custom image choices, which no catalog id takes. */
const OTHER = " other"
const ARCHIVE = " archive"
const INTERNET = policyOf("internet", [])
/** How long the archive path rests before the machine reads it. */
const INSPECT_AFTER_MS = 500
const PATH_SEPARATOR = /[/\\]/

/** What the machine said of the archive at `path`. */
type Inspection = { path: string; archive: ImageArchive } | { path: string; error: string }

/** `text` as a size the server takes, undefined when empty, null when it is no whole number above zero. */
function size(text: string): number | undefined | null {
  const trimmed = text.trim()
  if (trimmed === "") return undefined
  const value = Number(trimmed)
  return Number.isInteger(value) && value > 0 ? value : null
}

export function availabilityText(image: ComputerImage): string {
  switch (image.availability) {
    case "local":
      return ON_THIS_MACHINE
    case "download":
      return image.size_bytes === null ? DOWNLOAD : `${formatBytes(image.size_bytes)} download`
    case "unavailable":
      return NOT_AVAILABLE
  }
}

/** How to use an image that has no download for the selected machine. */
export function unavailableHint(image: ComputerImage): string {
  return `${image.title ?? image.id} has no download for this machine. Choose ${LOAD_ARCHIVE} for an archive that matches its architecture, or run \`caudra computer image load <archive> --tag ${image.id}\` on that machine.`
}

/** The first image a computer can start from now, preferring one already on the machine. */
function preferred(images: ComputerImage[]): string {
  return images.find((image) => image.availability === "local")?.id ?? images.find((image) => image.availability === "download")?.id ?? ARCHIVE
}

/** What an archive holds, as "desktop-ubuntu.tar · 1 GB · Ubuntu desktop". */
export function archiveSummary(path: string, archive: ImageArchive, images: ComputerImage[] | null): string {
  const file = path.split(PATH_SEPARATOR).pop() || path
  const matched = images?.find((image) => image.id === archive.image_id)
  const named = matched?.title ?? archive.title ?? archive.references[0]
  return [file, formatBytes(archive.size_bytes), named].filter((part) => part !== undefined).join(" · ")
}

/** The image a create from `archive` names: the catalog image it holds, else its first reference. */
function archiveImage(archive: ImageArchive): string | undefined {
  return archive.image_id ?? archive.references[0]
}

function MachineOption({ node }: { node: NodeId }) {
  const label = useApp((state) => machineLabel(state, node))
  return <><MachineMark node={node} />{label}</>
}

/** Reads the archive at `path` on `node` once the path rests, or at once when `now` is asked, and answers what the
 * machine said of the path it holds now, null while it reads. */
function useInspection(node: NodeId, path: string, enabled: boolean) {
  const inspect = useApp((state) => state.inspectComputerArchive)
  const [asked, setAsked] = useState("")
  const [inspection, setInspection] = useState<Inspection | null>(null)
  const trimmed = path.trim()
  useEffect(() => {
    if (!enabled || trimmed === "") return
    const timer = setTimeout(() => setAsked(trimmed), INSPECT_AFTER_MS)
    return () => clearTimeout(timer)
  }, [enabled, trimmed])
  useEffect(() => {
    if (!enabled || asked === "") return
    let current = true
    void inspect(node, asked).then((outcome) => {
      if (current) setInspection(isComputerRefusal(outcome) ? { path: asked, error: sentence(outcome.error) } : { path: asked, archive: outcome })
    })
    return () => {
      current = false
    }
  }, [enabled, inspect, node, asked])
  return { inspection: inspection?.path === trimmed ? inspection : null, now: () => setAsked(trimmed) }
}

/** Where a new computer or template runs, among `machines`, shown only when there is more than one. */
export function MachineSelect({ machines, node, pick, disabled, testId }: { machines: NodeId[]; node: NodeId; pick: (node: NodeId) => void; disabled: boolean; testId: string }) {
  const id = useId()
  if (machines.length < 2) return null
  return (
    <div className="flex flex-col gap-1 text-sm">
      <span id={`${id}-machine`} className="font-medium">{MACHINE}</span>
      <Select value={node} disabled={disabled} onValueChange={(value) => { const machine = machines.find((candidate) => candidate === value); if (machine) pick(machine) }}>
        <SelectTrigger aria-labelledby={`${id}-machine`} className="w-full pointer-coarse:min-h-11" data-testid={testId}><SelectValue /></SelectTrigger>
        <SelectContent>
          {machines.map((machine) => <SelectItem key={machine} value={machine}><MachineOption node={machine} /></SelectItem>)}
        </SelectContent>
      </Select>
    </div>
  )
}

/** Creates a computer on `node` from a catalog image, an image archive on that machine, or any OCI reference, with
 * `before` above its fields. Leaves once the machine accepts the create, which goes on in the list, and stays on why the
 * machine refused it. */
export function ImageForm({ node, name, setName, busy, setBusy, before, into, leave }: {
  node: NodeId
  name: string
  setName: (name: string) => void
  busy: boolean
  setBusy: (busy: boolean) => void
  before: (busy: boolean) => ReactNode
  /** The space it goes to, which the server does not take yet. */
  into: SpaceId
  leave: () => void
}) {
  const id = useId()
  const images = useApp((state) => nodeComputers(state, node).images)
  const network = useApp((state) => nodeComputers(state, node).runtime?.default_network)
  const imagesError = useApp((state) => nodeComputers(state, node).imagesError)
  const readImages = useApp((state) => state.readComputerImages)
  const create = useApp((state) => state.createComputer)
  const restricts = useApp((state) => adminSupported(nodeComputers(state, node).templates))
  const [restricted, setRestricted] = useState(false)
  const [chosen, setChosen] = useState<string | null>(null)
  const [reference, setReference] = useState("")
  const [archivePath, setArchivePath] = useState("")
  const [cpus, setCpus] = useState("")
  const [memory, setMemory] = useState("")
  const [disk, setDisk] = useState("")
  const [failure, setFailure] = useState<string | null>(null)
  useEffect(() => void readImages(node), [readImages, node])
  const image = chosen ?? (images !== null && images.length > 0 ? preferred(images) : images === null && imagesError === null ? "" : OTHER)
  const fromArchive = image === ARCHIVE
  const custom = image === OTHER
  const { inspection, now } = useInspection(node, archivePath, fromArchive)
  const archive = inspection !== null && "archive" in inspection ? inspection.archive : null
  const sizes = { cpus: size(cpus), memory: memory.trim() ? sizeValue("memory_mib", memory) : undefined, disk: size(disk) }
  const listed = images?.find((candidate) => candidate.id === image)
  const unavailable = listed?.availability === "unavailable"
  const source = custom ? reference.trim() : fromArchive ? (archive && archiveImage(archive)) ?? "" : image
  const recommended = fromArchive ? archive?.recommended_memory_mib : images?.find((candidate) => candidate.id === source)?.recommended_memory_mib
  const { firewall, ready: allowed, editor } = useStartingFirewall(node, network === "public" ? INTERNET : null, [source, archivePath, name], busy)
  const ready = allowed && !busy && !unavailable && name.trim() !== "" && source !== "" && Object.values(sizes).every((value) => value !== null)
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready) return
    const request: CreateComputer & { space: SpaceId } = {
      space: into,
      name: name.trim(),
      image: source,
      ...(network && { network: firewall ?? network }),
      ...(fromArchive && { archive: archivePath.trim() }),
      ...(sizes.cpus && { cpus: sizes.cpus }),
      ...(sizes.memory && { memory_mib: sizes.memory }),
      ...(sizes.disk && { disk_gib: sizes.disk }),
      ...(restricts && restricted && { admin: "restricted" as const }),
    }
    setBusy(true)
    setFailure(null)
    const outcome = await create(node, request)
    setBusy(false)
    if (isComputerRefusal(outcome)) setFailure(outcome.error)
    else leave()
  }
  const sizeField = (label: string, value: string, change: (next: string) => void, field: keyof typeof sizes, testId: string) => (
    <Field id={`${id}-${field}`} label={label} problem={sizes[field] === null ? (field === "memory" ? GIB_NUMBER : WHOLE_NUMBER) : null}>
      <Input id={`${id}-${field}`} inputMode={field === "memory" ? "decimal" : "numeric"} placeholder={DEFAULT} value={value} disabled={busy} aria-invalid={sizes[field] === null} onChange={(event) => change(event.target.value)} className="pointer-coarse:min-h-11" data-testid={testId} />
    </Field>
  )
  const archiveProblem = inspection !== null && "error" in inspection ? inspection.error : archive && archiveImage(archive) === undefined ? ARCHIVE_UNNAMED : null
  const archiveRead = archive && archiveImage(archive) !== undefined ? archiveSummary(archivePath.trim(), archive, images) : null
  const checking = fromArchive && archivePath.trim() !== "" && inspection === null
  return (
    <DialogForm onSubmit={(event) => void submit(event)} noValidate>
      <DialogBody className="flex flex-col gap-3">
        {before(busy)}
        <div className="flex flex-col gap-1 text-sm">
          <span id={`${id}-image`} className="font-medium">{IMAGE}</span>
          <Select value={image} disabled={busy} onValueChange={setChosen}>
            <SelectTrigger aria-labelledby={`${id}-image`} className="w-full pointer-coarse:min-h-11" data-testid="computer-create-image"><SelectValue /></SelectTrigger>
            <SelectContent>
              {images?.map((option) => (
                <SelectItem key={option.id} value={option.id} className="pointer-coarse:min-h-11" data-testid="computer-create-image-option" data-availability={option.availability}>
                  <span className={cn("min-w-0 truncate", option.availability === "unavailable" && "text-muted-foreground")}>{option.title ?? option.id}</span>
                  <span className="ml-auto pl-3 text-xs text-muted-foreground tabular-nums">{availabilityText(option)}</span>
                </SelectItem>
              ))}
              {images !== null && images.length > 0 && <SelectSeparator />}
              <SelectItem value={ARCHIVE} className="pointer-coarse:min-h-11">{LOAD_ARCHIVE}</SelectItem>
              <SelectItem value={OTHER} className="pointer-coarse:min-h-11">{OTHER_IMAGE}</SelectItem>
            </SelectContent>
          </Select>
          {listed && (unavailable
            ? <span className="text-xs text-muted-foreground break-words" data-testid="computer-create-unavailable"><ServerText message={unavailableHint(listed)} /></span>
            : <span className="text-xs text-muted-foreground">{listed.description}</span>)}
        </div>
        {imagesError && images === null && <FailedRead refusal={imagesError} retry={() => void readImages(node)} data-testid="computer-images-failed" />}
        {fromArchive && (
          <Field id={`${id}-archive`} label={ARCHIVE_PATH} hint={checking ? CHECKING_ARCHIVE : (archiveRead ?? ARCHIVE_PATH_HINT)} problem={archiveProblem}>
            <Input
              id={`${id}-archive`}
              value={archivePath}
              disabled={busy}
              placeholder="/path/to/image.tar"
              autoComplete="off"
              autoCapitalize="none"
              spellCheck={false}
              aria-invalid={archiveProblem !== null}
              aria-describedby={`${id}-archive-hint`}
              onChange={(event) => setArchivePath(event.target.value)}
              onBlur={now}
              className="font-mono pointer-coarse:min-h-11"
              data-testid="computer-create-archive"
            />
          </Field>
        )}
        {custom && (
          <Field id={`${id}-reference`} label={IMAGE_REFERENCE} hint={IMAGE_REFERENCE_HINT} problem={null}>
            <Input id={`${id}-reference`} value={reference} disabled={busy} autoComplete="off" autoCapitalize="none" spellCheck={false} onChange={(event) => setReference(event.target.value)} className="font-mono pointer-coarse:min-h-11" data-testid="computer-create-reference" />
          </Field>
        )}
        <Field id={`${id}-name`} label={NAME} hint={NAME_HINT} problem={null}>
          <Input id={`${id}-name`} autoFocus value={name} disabled={busy} autoComplete="off" autoCapitalize="none" spellCheck={false} onChange={(event) => setName(event.target.value)} className="font-mono pointer-coarse:min-h-11" data-testid="computer-create-name" />
        </Field>
        <div className="grid grid-cols-3 gap-2">
          {sizeField(CPUS, cpus, setCpus, "cpus", "computer-create-cpus")}
          {sizeField(MEMORY, memory, setMemory, "memory", "computer-create-memory")}
          {sizeField(DISK, disk, setDisk, "disk", "computer-create-disk")}
        </div>
        <MemoryNotice recommendedMib={recommended} memoryMib={sizes.memory} />
        {restricts && <RestrictAdminField checked={restricted} change={setRestricted} disabled={busy} testId="computer-create-restrict-admin" />}
        {editor}
        <p className="text-xs text-muted-foreground" data-testid="computer-create-summary">
          This computer keeps its system and home after a stop. {firewall ? "" : network === "public" ? "It can reach the public internet." : network === "none" ? "It has no network device." : "It uses this machine's default network settings."}
        </p>
        {failure && <Notice tone="danger" role="alert" data-testid="computer-create-failed"><ServerText message={sentence(failure)} /></Notice>}
      </DialogBody>
      <DialogFooter>
        <Button type="button" variant="outline" disabled={busy} onClick={leave} className="pointer-coarse:min-h-11">{CANCEL}</Button>
        <Button type="submit" disabled={!ready} className="pointer-coarse:min-h-11" data-testid="computer-create-submit">
          <PlusIcon aria-hidden />
          {busy ? CREATING : CREATE}
        </Button>
      </DialogFooter>
    </DialogForm>
  )
}
