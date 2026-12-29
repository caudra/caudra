import { useId } from "react"
import { SearchIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky, StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Switch } from "#web/components/ui/switch"
import { DialogHelpTitle } from "#web/docs/help-button"
import { HolderPicker } from "#web/library/holder-picker"
import { BulkRows, ClashChoices, RunResults, StepList } from "#web/library/wizard-parts"
import { canReplace, IMPORT_STEP_ORDER, useLibraryImport, type ImportItem, type ImportPreset, type LibraryImport } from "@/headless/use-library-import"
import { LIBRARY_KINDS } from "@/library/api"
import {
  ALL_NODES,
  ALL_NODES_DETAIL,
  ALSO_ASSIGN,
  ALSO_ASSIGN_DETAIL,
  BACK,
  CANCEL,
  CHECKING,
  clashWithLibrary,
  clashWithNode,
  clashWithOwn,
  DONE,
  FOR_EVERY_CLASH,
  IMPORT_STEPS,
  IMPORT_TITLE,
  IMPORT_WIZARD_DETAIL,
  importCount,
  IN_LIBRARY,
  KIND_TITLES,
  NEW_NAME,
  NEXT,
  NO_CLASHES,
  NO_MATCH,
  NO_OWN_ENTRIES,
  NO_TARGETS,
  READING_NODES,
  SEARCH_ENTRIES,
  selectAllOf,
  selectEntry,
  THIS_HUB,
} from "@/library/text"
import { SELF_NODE } from "@/lib/node"
import { OFFLINE, ONLINE } from "@/store"

const SHEET = "sm:max-w-2xl max-sm:h-[calc(100dvh-2rem)]"

/** A box choosing every one of `keys`, or none once all are chosen. */
function SelectAll({ flow, keys, label, testId }: { flow: LibraryImport; keys: readonly string[]; label: string; testId: string }) {
  const id = useId()
  const count = keys.filter((key) => flow.chosen.has(key)).length
  return (
    <div className="flex items-center gap-2">
      <Checkbox id={id} checked={count === 0 ? false : count === keys.length ? true : "indeterminate"} onCheckedChange={() => flow.choose(keys, count < keys.length)} data-testid={testId} />
      <Label htmlFor={id} className="sr-only">{label}</Label>
    </div>
  )
}

function Nodes({ flow }: { flow: LibraryImport }) {
  const id = useId()
  if (flow.rows.length === 0) return <p className="text-muted-foreground">{NO_TARGETS}</p>
  return (
    <ul className="flex flex-col divide-y">
      {flow.rows.map((row) => {
        const reason = flow.unavailable(row)
        return (
          <li key={row.id} className="flex items-start gap-3 py-2.5" data-testid="library-import-node" data-node={row.id}>
            <Checkbox id={`${id}-${row.id}`} checked={flow.nodes.has(row.id) && flow.ready(row)} disabled={!flow.ready(row)} onCheckedChange={(checked) => flow.chooseNode(row, checked === true)} className="mt-0.5 pointer-coarse:mt-0" />
            <div className="flex min-w-0 flex-1 flex-col gap-1">
              <div className="flex flex-wrap items-center gap-2">
                <Label htmlFor={`${id}-${row.id}`} className="font-medium break-words">{row.label}</Label>
                <StatusPill size="sm" tone={row.online ? "ok" : "muted"} label={row.online ? ONLINE : OFFLINE} />
              </div>
              {(reason ?? (flow.ready(row) ? null : CHECKING)) && <p className="text-xs text-muted-foreground">{reason ?? CHECKING}</p>}
            </div>
          </li>
        )
      })}
    </ul>
  )
}

function EntryRow({ flow, item }: { flow: LibraryImport; item: ImportItem }) {
  const id = useId()
  return (
    <li className="flex items-start gap-3 py-2" data-testid="library-import-entry" data-key={item.key}>
      <Checkbox id={id} checked={flow.chosen.has(item.key)} onCheckedChange={(checked) => flow.choose([item.key], checked === true)} aria-label={selectEntry(item.name)} className="mt-0.5 pointer-coarse:mt-0" />
      <div className="flex min-w-0 flex-1 flex-col">
        <div className="flex flex-wrap items-center gap-2">
          <Label htmlFor={id} className="font-mono text-sm break-all">{item.name}</Label>
          {flow.inLibrary(item) && <StatusPill size="sm" tone="warn" label={IN_LIBRARY} data-testid="library-import-in-library" />}
        </div>
        {item.description && <span className="text-xs text-muted-foreground">{item.description}</span>}
      </div>
    </li>
  )
}

/** Every chosen node's own entries, node by node and kind by kind, under one search. */
function Entries({ flow }: { flow: LibraryImport }) {
  if (flow.libraries === null) return <p role="status" className="text-muted-foreground">{READING_NODES}</p>
  const shown = flow.items.filter(flow.matches)
  const nodes = flow.rows.filter((row) => flow.libraries?.has(row.id))
  return (
    <StickyStack
      className="-mx-4 flex flex-col gap-2 px-4 pb-2"
      header={
        <div className="relative">
          <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
          <Input type="search" aria-label={SEARCH_ENTRIES} placeholder={SEARCH_ENTRIES} value={flow.query} onChange={(event) => flow.setQuery(event.target.value)} className="pl-8 pointer-coarse:min-h-11" data-testid="library-import-search" />
        </div>
      }
    >
      {shown.length === 0 && flow.items.length > 0 && <p className="text-muted-foreground">{NO_MATCH}</p>}
      {nodes.map((row) => {
        const read = flow.libraries?.get(row.id)
        const ofNode = shown.filter((item) => item.node === row.id)
        return (
          <section key={row.id} aria-label={row.label} className="flex flex-col gap-1" data-testid="library-import-group" data-node={row.id}>
            <StickyStack
              className="-mx-4 -mt-1 -mb-1.25 flex items-center gap-2 px-4 py-1"
              header={
                <>
                  {ofNode.length > 0 && <SelectAll flow={flow} keys={ofNode.map((item) => item.key)} label={selectAllOf(row.label)} testId="library-import-all-node" />}
                  <h4 className="font-medium">{row.label}</h4>
                </>
              }
            >
              {typeof read === "string" && <Notice tone="danger">{read}</Notice>}
              {typeof read !== "string" && flow.items.every((item) => item.node !== row.id) && <p className="text-sm text-muted-foreground">{NO_OWN_ENTRIES}</p>}
              {LIBRARY_KINDS.map((kind) => {
                const ofKind = ofNode.filter((item) => item.kind === kind)
                if (ofKind.length === 0) return null
                return (
                  <div key={kind} className="flex flex-col pl-6" data-testid="library-import-kind" data-kind={kind}>
                    <Sticky className="-mr-4 -mb-1.25 -ml-10 flex items-center gap-2 pt-1 pr-4 pb-1 pl-10">
                      <SelectAll flow={flow} keys={ofKind.map((item) => item.key)} label={selectAllOf(`${row.label} ${KIND_TITLES[kind]}`)} testId="library-import-all-kind" />
                      <span className="text-sm text-muted-foreground">{KIND_TITLES[kind]}</span>
                    </Sticky>
                    <ul className="flex flex-col divide-y">
                      {ofKind.map((item) => <EntryRow key={item.key} flow={flow} item={item} />)}
                    </ul>
                  </div>
                )
              })}
            </StickyStack>
          </section>
        )
      })}
    </StickyStack>
  )
}

/** What one chosen entry clashes with, in words. */
function clashText(flow: LibraryImport, item: ImportItem): string[] {
  const clash = flow.clashes.get(item.key)
  if (clash === undefined) return []
  return [
    ...(clash.existing ? [clash.existing.own ? clashWithOwn(clash.existing.name) : clashWithLibrary(clash.existing.name)] : []),
    ...(clash.node ? [clashWithNode(clash.node, item.name)] : []),
  ]
}

/** Each chosen entry whose name another holds, or whose plan cannot save, with Skip, Replace or Rename. */
function Clashes({ flow }: { flow: LibraryImport }) {
  const id = useId()
  const listed = flow.selected.filter((item) => flow.clashes.has(item.key) || flow.problems.has(item.key))
  if (listed.length === 0) return <p className="text-muted-foreground" data-testid="library-import-no-clashes">{NO_CLASHES}</p>
  return (
    <>
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-sm font-medium">{FOR_EVERY_CLASH}</span>
        <ClashChoices value={flow.forAll} onChange={flow.setForAll} replaceable label={FOR_EVERY_CLASH} testId="library-import-for-all" />
      </div>
      <ul className="flex flex-col divide-y">
        {listed.map((item) => {
          const clash = flow.clashes.get(item.key)
          const resolution = flow.resolutions.get(item.key)
          const problem = flow.problems.get(item.key)
          return (
            <li key={item.key} className="flex flex-col gap-1.5 py-2.5" data-testid="library-import-clash" data-key={item.key}>
              <div className="flex flex-wrap items-center gap-2">
                <span className="font-mono text-sm break-all">{item.name}</span>
                <span className="text-xs text-muted-foreground">{item.label}</span>
              </div>
              {clashText(flow, item).map((text) => <p key={text} className="text-xs text-muted-foreground">{text}</p>)}
              {clash && resolution && (
                <ClashChoices value={resolution.choice} onChange={(choice) => flow.resolve(item.key, { ...resolution, choice })} replaceable={canReplace(item, clash)} label={item.name} testId="library-import-choice" />
              )}
              {resolution?.choice === "rename" && (
                <div className="flex flex-col gap-1">
                  <Label htmlFor={`${id}-${item.key}`} className="text-xs">{NEW_NAME}</Label>
                  <Input id={`${id}-${item.key}`} autoComplete="off" spellCheck={false} value={resolution.rename} onChange={(event) => flow.resolve(item.key, { ...resolution, rename: event.target.value })} aria-invalid={problem !== undefined} className="font-mono pointer-coarse:min-h-11" data-testid="library-import-rename" />
                </div>
              )}
              {problem && <p className="text-xs text-destructive" data-testid="library-import-problem">{problem}</p>}
            </li>
          )
        })}
      </ul>
    </>
  )
}

function Options({ flow }: { flow: LibraryImport }) {
  const id = useId()
  return (
    <>
      <div className="flex items-start gap-3">
        <Switch id={`${id}-all`} checked={flow.allNodes} onCheckedChange={flow.setAllNodes} className="mt-0.5" data-testid="library-import-all-nodes" />
        <div className="flex flex-col gap-0.5">
          <Label htmlFor={`${id}-all`}>{ALL_NODES}</Label>
          <span className="text-xs text-muted-foreground">{ALL_NODES_DETAIL}</span>
        </div>
      </div>
      <section aria-label={ALSO_ASSIGN} className="flex flex-col gap-1">
        <h4 className="font-medium">{ALSO_ASSIGN}</h4>
        <p className="text-xs text-muted-foreground">{ALSO_ASSIGN_DETAIL}</p>
        <HolderPicker chosen={flow.assignTo} onChange={flow.setAssignTo} withHub testId="library-import-assign" />
      </section>
    </>
  )
}

/** Imports the own entries of many nodes into the hub library: choose the nodes, then their entries, settle the
 * clashes, choose the options, then read what each entry did as it lands. It stays open while it runs. */
export function ImportWizard({ open, onOpenChange, preset }: { open: boolean; onOpenChange: (open: boolean) => void; preset?: ImportPreset }) {
  const flow = useLibraryImport(open, preset)
  const { step } = flow
  const label = (holder: string) => (holder === SELF_NODE ? THIS_HUB : flow.rows.find((row) => row.id === holder)?.label ?? holder)
  const entries = flow.selected.map((item) => ({ key: item.key, label: `${item.name} (${item.label})` }))
  const back = IMPORT_STEP_ORDER[IMPORT_STEP_ORDER.indexOf(step) - 1]
  return (
    <Dialog open={open} onOpenChange={(next) => { if (!flow.running) onOpenChange(next) }}>
      <DialogContent className={SHEET} showCloseButton={!flow.running} data-testid="library-import" data-step={step}>
        <DialogHeader>
          <DialogHelpTitle topic="library-import">{IMPORT_TITLE}</DialogHelpTitle>
          <DialogDescription>{IMPORT_WIZARD_DETAIL}</DialogDescription>
          <StepList steps={IMPORT_STEP_ORDER} current={step} labels={IMPORT_STEPS} />
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {flow.failure && <Notice tone="danger" role="alert" data-testid="library-import-failed">{flow.failure}</Notice>}
          {step === "nodes" && <Nodes flow={flow} />}
          {step === "entries" && <Entries flow={flow} />}
          {step === "clashes" && <Clashes flow={flow} />}
          {step === "options" && <Options flow={flow} />}
          {step === "results" && <RunResults results={flow.results} entries={entries} running={flow.running} testId="library-import" />}
          {step === "results" && flow.assigned && <BulkRows rows={flow.assigned} label={label} testId="library-import-assigned" title />}
        </DialogBody>
        <DialogFooter>
          {step === "nodes" && <DialogClose asChild><Button variant="outline" className="pointer-coarse:min-h-11">{CANCEL}</Button></DialogClose>}
          {step !== "nodes" && step !== "results" && back && <Button variant="outline" onClick={() => flow.setStep(back)} className="pointer-coarse:min-h-11" data-testid="library-import-back">{BACK}</Button>}
          {step === "nodes" && <Button disabled={!flow.rows.some((row) => flow.nodes.has(row.id) && flow.ready(row))} onClick={() => void flow.readEntries()} className="pointer-coarse:min-h-11" data-testid="library-import-next">{NEXT}</Button>}
          {step === "entries" && <Button disabled={flow.selected.length === 0} onClick={flow.settleClashes} className="pointer-coarse:min-h-11" data-testid="library-import-next">{NEXT}</Button>}
          {step === "clashes" && <Button disabled={flow.problems.size > 0} onClick={() => flow.setStep("options")} className="pointer-coarse:min-h-11" data-testid="library-import-next">{NEXT}</Button>}
          {step === "options" && (
            <Button onClick={() => void flow.run()} className="pointer-coarse:min-h-11" data-testid="library-import-run">
              {importCount(flow.planned.filter((plan) => !plan.skip).length)}
            </Button>
          )}
          {step === "results" && <DialogClose asChild><Button disabled={flow.running} className="pointer-coarse:min-h-11" data-testid="library-import-done">{DONE}</Button></DialogClose>}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
