import { useId, useRef, useState, type DragEvent } from "react"
import { FolderUpIcon, UploadIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Switch } from "#web/components/ui/switch"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { DialogHelpTitle } from "#web/docs/help-button"
import { HolderPicker } from "#web/library/holder-picker"
import { BulkRows, RunResults, StepList } from "#web/library/wizard-parts"
import { fromDrop, fromFiles } from "#web/workbench/uploads/items"
import { useLibraryUpload, type Draft, type LibraryUpload, type UploadStep } from "@/headless/use-library-upload"
import type { LibraryKind } from "@/library/api"
import {
  ALL_NODES,
  ALL_NODES_DETAIL,
  ASSIGN_AFTER_DETAIL,
  ASSIGN_TO,
  BACK,
  CANCEL,
  CHOOSE_FILES,
  CHOOSE_FOLDER,
  clashWithOwn,
  DONE,
  DROP_HERE,
  GUESSED,
  HUB_LIBRARY_TARGET,
  includeEntry,
  KIND_LABEL,
  KIND_NOUNS,
  NAME,
  nodeTarget,
  NOTHING_UNPACKED,
  REPLACE_IT,
  SAVE_TO,
  saveCount,
  skippedFiles,
  THIS_HUB,
  UNPACKING,
  UPLOAD_DETAIL,
  UPLOAD_STEPS,
  UPLOAD_TITLE,
} from "@/library/text"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { listedNodes, useApp } from "@/store"

const SHEET = "sm:max-w-2xl max-sm:h-[calc(100dvh-2rem)]"
const STEPS: readonly UploadStep[] = ["pick", "review", "results"]
const SINGLE_FILE_KINDS: readonly LibraryKind[] = ["profiles", "commands"]
const HUB_TARGET = "hub"
const NODE_TARGET = "node"

const carriesFiles = (event: DragEvent) => event.dataTransfer.types.includes("Files")

/** Where to drop or pick files, a folder or a zip. */
function Pick({ flow }: { flow: LibraryUpload }) {
  const files = useRef<HTMLInputElement>(null)
  const folder = useRef<HTMLInputElement | null>(null)
  const [over, setOver] = useState(false)
  const picked = (input: HTMLInputElement) => {
    const chosen = fromFiles("", input.files ?? []).files
    input.value = ""
    void flow.pick(chosen)
  }
  return (
    <div
      className="flex flex-col items-center gap-3 rounded-xl border-2 border-dashed p-6 text-center data-[over=true]:border-primary data-[over=true]:bg-primary/5"
      data-over={over}
      onDragOver={(event) => { if (carriesFiles(event)) { event.preventDefault(); setOver(true) } }}
      onDragLeave={() => setOver(false)}
      onDrop={(event) => {
        if (!carriesFiles(event)) return
        event.preventDefault()
        setOver(false)
        void fromDrop("", event.dataTransfer).then((set) => flow.pick(set.files))
      }}
      data-testid="library-upload-drop"
    >
      <p className="text-sm text-muted-foreground">{DROP_HERE}</p>
      <div className="flex flex-wrap justify-center gap-2">
        <Button variant="outline" disabled={flow.unpacking} onClick={() => files.current?.click()} className="pointer-coarse:min-h-11" data-testid="library-upload-files"><UploadIcon />{CHOOSE_FILES}</Button>
        <Button variant="outline" disabled={flow.unpacking} onClick={() => folder.current?.click()} className="pointer-coarse:min-h-11" data-testid="library-upload-folder"><FolderUpIcon />{CHOOSE_FOLDER}</Button>
      </div>
      <input ref={files} type="file" multiple hidden aria-label={CHOOSE_FILES} onChange={(event) => picked(event.currentTarget)} data-testid="library-upload-files-input" />
      <input ref={(input) => { folder.current = input; input?.setAttribute("webkitdirectory", "") }} type="file" hidden aria-label={CHOOSE_FOLDER} onChange={(event) => picked(event.currentTarget)} data-testid="library-upload-folder-input" />
      {flow.unpacking && <p role="status" className="text-sm text-muted-foreground">{UNPACKING}</p>}
    </div>
  )
}

/** One proposed entry: whether it saves, its kind and name, why its kind was guessed, and what keeps it from saving. */
function DraftRow({ flow, draft }: { flow: LibraryUpload; draft: Draft }) {
  const id = useId()
  const clash = flow.clashOf(draft)
  const problem = flow.problems.get(draft.key)
  const single = SINGLE_FILE_KINDS.includes(draft.kind)
  return (
    <li className="flex items-start gap-3 py-2.5" data-testid="library-upload-entry" data-key={draft.key} data-name={draft.name}>
      <Checkbox checked={!draft.skip} onCheckedChange={(checked) => flow.update(draft.key, { skip: checked !== true })} aria-label={includeEntry(draft.name)} className="mt-2 pointer-coarse:mt-3" data-testid="library-upload-include" />
      <div className="flex min-w-0 flex-1 flex-col gap-1.5">
        <div className="flex flex-wrap items-end gap-2">
          <div className="flex min-w-40 flex-1 flex-col gap-1">
            <Label htmlFor={`${id}-name`} className="text-xs">{NAME}</Label>
            <Input id={`${id}-name`} autoComplete="off" spellCheck={false} value={draft.name} disabled={draft.skip} onChange={(event) => flow.update(draft.key, { name: event.target.value })} aria-invalid={problem !== undefined} className="font-mono pointer-coarse:min-h-11" data-testid="library-upload-name" />
          </div>
          {single ? (
            <ToggleGroup type="single" variant="outline" size="sm" spacing={0} value={draft.kind} disabled={draft.skip} onValueChange={(kind) => { if (kind) flow.update(draft.key, { kind: kind as LibraryKind }) }} aria-label={KIND_LABEL} data-testid="library-upload-kind">
              {SINGLE_FILE_KINDS.map((kind) => (
                <ToggleGroupItem key={kind} value={kind} className="px-3 text-muted-foreground data-[state=on]:bg-primary data-[state=on]:text-primary-foreground pointer-coarse:min-h-11" data-testid={`library-upload-kind-${kind}`}>{KIND_NOUNS[kind]}</ToggleGroupItem>
              ))}
            </ToggleGroup>
          ) : <StatusPill size="sm" label={KIND_NOUNS[draft.kind]} />}
        </div>
        <p className="text-xs text-muted-foreground">{draft.proposal.source}</p>
        {draft.proposal.guess === "guessed" && (
          <p className="text-xs text-muted-foreground" data-testid="library-upload-guess"><StatusPill size="sm" tone="warn" label={GUESSED} /> {draft.proposal.reason}</p>
        )}
        {!draft.skip && clash !== undefined && clash.kind === draft.kind && (
          <div className="flex items-center gap-2">
            <Checkbox id={`${id}-replace`} checked={flow.planned.some((plan) => plan.key === draft.key && plan.replace !== null)} onCheckedChange={(checked) => flow.confirmReplace(draft, checked === true ? clash : null)} data-testid="library-upload-replace" />
            <Label htmlFor={`${id}-replace`} className="text-xs">{clash.own && `${clashWithOwn(clash.name)} `}{REPLACE_IT}</Label>
          </div>
        )}
        {problem && <p className="text-xs text-destructive" data-testid="library-upload-problem">{problem}</p>}
      </div>
    </li>
  )
}

function Review({ flow, node }: { flow: LibraryUpload; node?: NodeId }) {
  const id = useId()
  const label = useApp(listedNodes).find((listed) => listed.id === node)?.label ?? THIS_HUB
  return (
    <>
      {node !== undefined && (
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-sm font-medium">{SAVE_TO}</span>
          <ToggleGroup type="single" variant="outline" size="sm" spacing={0} value={flow.target.kind === "hub" ? HUB_TARGET : NODE_TARGET} onValueChange={(chosen) => { if (chosen) flow.setTarget(chosen === HUB_TARGET ? { kind: "hub" } : { kind: "node", node }) }} aria-label={SAVE_TO} data-testid="library-upload-target">
            <ToggleGroupItem value={NODE_TARGET} className="px-3 data-[state=on]:bg-primary data-[state=on]:text-primary-foreground pointer-coarse:min-h-11" data-testid="library-upload-target-node">{nodeTarget(node === SELF_NODE ? THIS_HUB : label)}</ToggleGroupItem>
            <ToggleGroupItem value={HUB_TARGET} className="px-3 data-[state=on]:bg-primary data-[state=on]:text-primary-foreground pointer-coarse:min-h-11" data-testid="library-upload-target-hub">{HUB_LIBRARY_TARGET}</ToggleGroupItem>
          </ToggleGroup>
        </div>
      )}
      {flow.drafts.length === 0 && <p className="text-muted-foreground" data-testid="library-upload-nothing">{NOTHING_UNPACKED}</p>}
      <ul className="flex flex-col divide-y">
        {flow.drafts.map((draft) => <DraftRow key={draft.key} flow={flow} draft={draft} />)}
      </ul>
      {flow.skipped.length > 0 && (
        <details className="text-sm" data-testid="library-upload-skipped">
          <summary className="cursor-pointer text-muted-foreground">{skippedFiles(flow.skipped.length)}</summary>
          <ul className="flex flex-col gap-1 pt-1">
            {flow.skipped.map((skipped) => <li key={skipped.path} className="text-xs"><span className="font-mono break-all">{skipped.path}</span>: {skipped.reason}</li>)}
          </ul>
        </details>
      )}
      {flow.target.kind === "hub" && (
        <>
          <div className="flex items-start gap-3">
            <Switch id={`${id}-all`} checked={flow.allNodes} onCheckedChange={flow.setAllNodes} className="mt-0.5" data-testid="library-upload-all-nodes" />
            <div className="flex flex-col gap-0.5">
              <Label htmlFor={`${id}-all`}>{ALL_NODES}</Label>
              <span className="text-xs text-muted-foreground">{ALL_NODES_DETAIL}</span>
            </div>
          </div>
          <section aria-label={ASSIGN_TO} className="flex flex-col gap-1">
            <h4 className="font-medium">{ASSIGN_TO}</h4>
            <p className="text-xs text-muted-foreground">{ASSIGN_AFTER_DETAIL}</p>
            <HolderPicker chosen={flow.assignTo} onChange={flow.setAssignTo} withHub testId="library-upload-assign" />
          </section>
        </>
      )}
    </>
  )
}

/** Uploads files, a folder or a zip into the hub library, or into `node`'s own entries: pick them, review what the
 * hub found in them, then read what each entry did as it lands. It stays open while it saves. */
export function UploadWizard({ open, onOpenChange, node }: { open: boolean; onOpenChange: (open: boolean) => void; node?: NodeId }) {
  const flow = useLibraryUpload(open, node)
  const { step } = flow
  const label = useApp(listedNodes)
  const holderLabel = (holder: string) => (holder === SELF_NODE ? THIS_HUB : label.find((listed) => listed.id === holder)?.label ?? holder)
  const entries = flow.drafts.map((draft) => ({ key: draft.key, label: draft.name.trim() || draft.proposal.name }))
  return (
    <Dialog open={open} onOpenChange={(next) => { if (!flow.running) onOpenChange(next) }}>
      <DialogContent className={SHEET} showCloseButton={!flow.running} data-testid="library-upload" data-step={step}>
        <DialogHeader>
          <DialogHelpTitle topic="library-import">{UPLOAD_TITLE}</DialogHelpTitle>
          <DialogDescription>{UPLOAD_DETAIL}</DialogDescription>
          <StepList steps={STEPS} current={step} labels={UPLOAD_STEPS} />
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {flow.failure && <Notice tone="danger" role="alert" data-testid="library-upload-failed">{flow.failure}</Notice>}
          {step === "pick" && <Pick flow={flow} />}
          {step === "review" && <Review flow={flow} node={node} />}
          {step === "results" && <RunResults results={flow.results} entries={entries} running={flow.running} testId="library-upload" />}
          {step === "results" && flow.assigned && <BulkRows rows={flow.assigned} label={holderLabel} testId="library-upload-assigned" title />}
        </DialogBody>
        <DialogFooter>
          {step === "pick" && <DialogClose asChild><Button variant="outline" className="pointer-coarse:min-h-11">{CANCEL}</Button></DialogClose>}
          {step === "review" && (
            <>
              <Button variant="outline" onClick={() => flow.setStep("pick")} className="pointer-coarse:min-h-11" data-testid="library-upload-back">{BACK}</Button>
              <Button disabled={flow.existing === null || flow.saving === 0 || flow.problems.size > 0} onClick={() => void flow.run()} className="pointer-coarse:min-h-11" data-testid="library-upload-run">
                {saveCount(flow.saving)}
              </Button>
            </>
          )}
          {step === "results" && <DialogClose asChild><Button disabled={flow.running} className="pointer-coarse:min-h-11" data-testid="library-upload-done">{DONE}</Button></DialogClose>}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
