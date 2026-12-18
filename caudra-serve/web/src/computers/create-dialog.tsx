import { useId, useState, type FormEvent } from "react"
import { PlusIcon } from "lucide-react"

import type { ComputerImage, CreateComputer } from "@/computers/api"
import type { NodeId } from "@/lib/node"
import { machineLabel, nodeComputers, useApp } from "@/store"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Field } from "#web/env/env-sections"
import { formatBytes } from "#web/lib/bytes"
import { MachineMark } from "#web/nodes/machine-mark"
import { FailedRead } from "./parts"

export const NEW_COMPUTER = "New computer"
export const NEW_COMPUTER_DETAIL = "It starts as soon as it is created. Leave a size empty to use the server's default."
export const MACHINE = "Machine"
export const IMAGE = "Image"
export const OTHER_IMAGE = "Other image"
export const IMAGE_REFERENCE = "Image reference"
export const IMAGE_REFERENCE_HINT = "Any OCI image, such as docker.io/library/debian:stable."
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
/** The Select value of the custom image choice, which no catalog id takes. */
const OTHER = " other"
const MIB_PER_GIB = 1024

/** `text` as a size the server takes, undefined when empty, null when it is no whole number above zero. */
function size(text: string): number | undefined | null {
  const trimmed = text.trim()
  if (trimmed === "") return undefined
  const value = Number(trimmed)
  return Number.isInteger(value) && value > 0 ? value : null
}

function imageLabel(image: ComputerImage): string {
  const title = image.title ?? image.id
  return image.size_bytes === null ? title : `${title} · ${formatBytes(image.size_bytes)}`
}

function MachineOption({ node }: { node: NodeId }) {
  const label = useApp((state) => machineLabel(state, node))
  return <><MachineMark node={node} />{label}</>
}

/** Creates a computer on one of `machines`, the first unless the person picks another, from a catalog image or any OCI
 * reference, and stays open on why the machine refused. */
export function CreateComputerDialog({ machines, close }: { machines: NodeId[]; close: () => void }) {
  const id = useId()
  const [picked, setPicked] = useState<NodeId | null>(null)
  const node = picked !== null && machines.includes(picked) ? picked : machines[0]!
  const images = useApp((state) => nodeComputers(state, node).images)
  const imagesError = useApp((state) => nodeComputers(state, node).imagesError)
  const readImages = useApp((state) => state.readComputerImages)
  const create = useApp((state) => state.createComputer)
  const [chosen, setChosen] = useState<string | null>(null)
  const [reference, setReference] = useState("")
  const [name, setName] = useState("")
  const [cpus, setCpus] = useState("")
  const [memory, setMemory] = useState("")
  const [disk, setDisk] = useState("")
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const image = chosen ?? images?.[0]?.id ?? (images === null && imagesError === null ? "" : OTHER)
  const custom = image === OTHER
  const sizes = { cpus: size(cpus), memory: size(memory), disk: size(disk) }
  const source = custom ? reference.trim() : image
  const ready = !busy && name.trim() !== "" && source !== "" && Object.values(sizes).every((value) => value !== null)
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready) return
    const request: CreateComputer = {
      name: name.trim(),
      image: source,
      ...(sizes.cpus && { cpus: sizes.cpus }),
      ...(sizes.memory && { memory_mib: sizes.memory * MIB_PER_GIB }),
      ...(sizes.disk && { disk_gib: sizes.disk }),
    }
    setBusy(true)
    setFailure(null)
    const outcome = await create(node, request)
    setBusy(false)
    if ("error" in outcome) setFailure(outcome.error)
    else close()
  }
  const sizeField = (label: string, value: string, change: (next: string) => void, field: keyof typeof sizes, testId: string) => (
    <Field id={`${id}-${field}`} label={label} problem={sizes[field] === null ? WHOLE_NUMBER : null}>
      <Input id={`${id}-${field}`} inputMode="numeric" placeholder={DEFAULT} value={value} disabled={busy} aria-invalid={sizes[field] === null} onChange={(event) => change(event.target.value)} className="pointer-coarse:min-h-11" data-testid={testId} />
    </Field>
  )
  return (
    <Dialog open onOpenChange={(open) => { if (!open && !busy) close() }}>
      <DialogContent className="sm:max-w-lg" data-testid="computer-create-dialog">
        <DialogHeader>
          <DialogTitle>{NEW_COMPUTER}</DialogTitle>
          <DialogDescription>{NEW_COMPUTER_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogForm onSubmit={(event) => void submit(event)} noValidate>
          <DialogBody className="flex flex-col gap-3">
            {machines.length > 1 && (
              <div className="flex flex-col gap-1 text-sm">
                <span id={`${id}-machine`} className="font-medium">{MACHINE}</span>
                <Select value={node} disabled={busy} onValueChange={(value) => { setPicked(machines.find((machine) => machine === value) ?? null); setChosen(null) }}>
                  <SelectTrigger aria-labelledby={`${id}-machine`} className="pointer-coarse:min-h-11" data-testid="computer-create-machine"><SelectValue /></SelectTrigger>
                  <SelectContent>
                    {machines.map((machine) => <SelectItem key={machine} value={machine}><MachineOption node={machine} /></SelectItem>)}
                  </SelectContent>
                </Select>
              </div>
            )}
            <div className="flex flex-col gap-1 text-sm">
              <span id={`${id}-image`} className="font-medium">{IMAGE}</span>
              <Select value={image} disabled={busy} onValueChange={setChosen}>
                <SelectTrigger aria-labelledby={`${id}-image`} className="pointer-coarse:min-h-11" data-testid="computer-create-image"><SelectValue /></SelectTrigger>
                <SelectContent>
                  {images?.map((listed) => <SelectItem key={listed.id} value={listed.id}>{imageLabel(listed)}</SelectItem>)}
                  <SelectItem value={OTHER}>{OTHER_IMAGE}</SelectItem>
                </SelectContent>
              </Select>
              {!custom && <span className="text-xs text-muted-foreground">{images?.find((listed) => listed.id === image)?.description}</span>}
            </div>
            {imagesError && images === null && <FailedRead refusal={imagesError} retry={() => void readImages(node)} data-testid="computer-images-failed" />}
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
            {failure && <Notice tone="danger" role="alert" data-testid="computer-create-failed">{failure}</Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" disabled={busy} onClick={close} className="pointer-coarse:min-h-11">{CANCEL}</Button>
            <Button type="submit" disabled={!ready} className="pointer-coarse:min-h-11" data-testid="computer-create-submit">
              <PlusIcon aria-hidden />
              {busy ? CREATING : CREATE}
            </Button>
          </DialogFooter>
        </DialogForm>
      </DialogContent>
    </Dialog>
  )
}
