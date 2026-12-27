import { useId, useState } from "react"

import { computersOf, FROM_IMAGE, NEW_LINKED_DETAIL, START_FROM, TEMPLATE, templatesOf, versionsOf } from "@/computers/templates"
import { useWatchTemplates } from "@/headless/use-computers"
import type { NodeId } from "@/lib/node"
import { nodeComputers, useApp } from "@/store"
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Select, SelectContent, SelectItem, SelectSeparator, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { useNewHome } from "#web/spaces/page-scope"
import { ImageForm, MachineSelect, NEW_COMPUTER, NEW_COMPUTER_DETAIL } from "./create-dialog"
import { LinkedForm } from "./template-dialogs"

/** The Select value of starting from an image, which no template ID takes. */
const FROM_IMAGE_VALUE = " image"

/** Creates a computer on one of `machines`, `on` or else the first unless the person picks another, then from an image or, once that
 * machine answered templates, linked to one of its published templates. */
export function CreateComputerDialog({ machines, on, close }: { machines: NodeId[]; on?: NodeId; close: () => void }) {
  const id = useId()
  const [picked, setPicked] = useState<NodeId | null>(on ?? null)
  const node = picked !== null && machines.includes(picked) ? picked : machines[0]!
  const home = useNewHome({ node })
  useWatchTemplates(node)
  const catalog = useApp((state) => nodeComputers(state, node).templates)
  const listing = useApp((state) => nodeComputers(state, node).listing)
  const templates = templatesOf(catalog).filter((template) => versionsOf(template).length > 0)
  const [source, setSource] = useState(FROM_IMAGE_VALUE)
  const template = templates.find((candidate) => candidate.id === source)
  const [name, setName] = useState("")
  const [creating, setCreating] = useState(false)
  const before = (busy: boolean) => (
    <>
      {home.field}
      <MachineSelect machines={machines} node={node} pick={(machine) => { setPicked(machine); setSource(FROM_IMAGE_VALUE) }} disabled={busy} testId="computer-create-machine" />
      {templates.length > 0 && (
        <div className="flex flex-col gap-1 text-sm">
          <span id={`${id}-source`} className="font-medium">{START_FROM}</span>
          <Select value={template ? template.id : FROM_IMAGE_VALUE} disabled={busy} onValueChange={setSource}>
            <SelectTrigger aria-labelledby={`${id}-source`} className="w-full pointer-coarse:min-h-11" data-testid="computer-create-source"><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectItem value={FROM_IMAGE_VALUE} className="pointer-coarse:min-h-11">{FROM_IMAGE}</SelectItem>
              <SelectSeparator />
              {templates.map((option) => (
                <SelectItem key={option.id} value={option.id} className="pointer-coarse:min-h-11" data-testid="computer-create-template">
                  <span className="min-w-0 truncate">{option.name}</span>
                  <span className="ml-auto pl-3 text-xs text-muted-foreground">{TEMPLATE}</span>
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      )}
    </>
  )
  return (
    <Dialog open onOpenChange={(open) => { if (!open && !creating) close() }}>
      <DialogContent className="sm:max-w-lg" data-testid="computer-create-dialog">
        <DialogHeader>
          <DialogTitle>{home.title(NEW_COMPUTER)}</DialogTitle>
          <DialogDescription>{template ? NEW_LINKED_DETAIL : NEW_COMPUTER_DETAIL}</DialogDescription>
        </DialogHeader>
        {template
          ? <LinkedForm key={`${node}/${template.id}`} node={node} template={template} draft={listing ? computersOf(template, listing).draft : undefined} name={name} setName={setName} before={before} space={home.space} leave={close} testId="computer-create-linked" />
          : <ImageForm key={node} node={node} name={name} setName={setName} busy={creating} setBusy={setCreating} before={before} space={home.space} leave={close} />}
      </DialogContent>
    </Dialog>
  )
}
