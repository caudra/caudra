import { useId, useState, type FormEvent } from "react"
import { PlusIcon, Trash2Icon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Switch } from "#web/components/ui/switch"
import { Textarea } from "#web/components/ui/textarea"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { Field } from "#web/env/env-sections"
import { PlacementReviewDialog } from "#web/memory/placement-review"
import { EMPTY_FIELDS, fieldsOf, useFieldsForm, useProjectChoices, type FieldsForm } from "@/headless/use-memory-collection"
import type { MemoryCollections } from "@/headless/use-memory-collections"
import type { MemoryCollection, MemoryOwner } from "@/memory/api"
import {
  ADD_TARGET,
  BELONGS,
  CANCEL,
  CHOOSE_PROJECT,
  collectionNameProblem,
  CREATE,
  DESCRIPTION,
  EXCLUDES,
  LOCAL_TEXT_ONLY,
  NAME,
  NAME_HINT,
  NEW_COLLECTION,
  NEW_COLLECTION_DETAIL,
  PROJECT,
  PROJECT_ID,
  REMOVE_TARGET,
  SAVING,
  SENSITIVE,
  SENSITIVE_HINT,
  SHOWN,
  SHOWN_EVERYWHERE,
  SHOWN_TARGETS,
  SUBPATH,
} from "@/memory/text"

const WHERE = { everywhere: "everywhere", targets: "targets" } as const

/** Each target names a project on the machine that owns the collection and an optional folder. */
function TargetRows({ owner, form, readOnly, id }: { owner: MemoryOwner; form: FieldsForm; readOnly: boolean; id: string }) {
  const choices = useProjectChoices(owner, form.draft.targets)
  return (
    <div className="flex flex-col gap-2" data-testid="memory-targets">
      {form.draft.targets.map((target, index) => (
        <div key={index} className="flex flex-col gap-1" data-testid="memory-target">
          <div className="flex flex-wrap items-end gap-2">
            <div className="flex min-w-40 flex-1 flex-col gap-1 text-sm">
              <Label htmlFor={`${id}-project-${index}`}>{choices === null ? PROJECT_ID : PROJECT}</Label>
              {choices === null ? (
                <Input id={`${id}-project-${index}`} value={target.project} readOnly={readOnly} spellCheck={false} autoComplete="off" placeholder="prj_…" aria-invalid={form.rowProblems[index] != null} onChange={(event) => form.setTarget(index, { ...target, project: event.target.value })} className="font-mono pointer-coarse:min-h-11" data-testid="memory-target-project" />
              ) : (
                <Select value={target.project} disabled={readOnly} onValueChange={(project) => form.setTarget(index, { ...target, project })}>
                  <SelectTrigger id={`${id}-project-${index}`} aria-invalid={form.rowProblems[index] != null} className="w-full pointer-coarse:min-h-11" data-testid="memory-target-project">
                    <SelectValue placeholder={CHOOSE_PROJECT} />
                  </SelectTrigger>
                  <SelectContent>
                    {choices.map((choice) => (
                      <SelectItem key={choice.id} value={choice.id} disabled={!choice.known} className={choice.known ? undefined : "font-mono text-muted-foreground"} data-known={choice.known}>{choice.label}</SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            </div>
            <div className="flex min-w-40 flex-1 flex-col gap-1 text-sm">
              <Label htmlFor={`${id}-subpath-${index}`}>{SUBPATH}</Label>
              <Input id={`${id}-subpath-${index}`} value={target.subpath} readOnly={readOnly || choices?.some((choice) => choice.id === target.project && !choice.known)} spellCheck={false} autoComplete="off" placeholder="services/api/" onChange={(event) => form.setTarget(index, { ...target, subpath: event.target.value })} className="font-mono pointer-coarse:min-h-11" data-testid="memory-target-subpath" />
            </div>
            {!readOnly && (
              <Button type="button" size="icon-sm" variant="ghost" aria-label={REMOVE_TARGET} onClick={() => form.removeTarget(index)} className="pointer-coarse:size-11">
                <Trash2Icon />
              </Button>
            )}
          </div>
          {form.rowProblems[index] && <span className="text-xs text-destructive" data-testid="memory-target-problem">{form.rowProblems[index]}</span>}
        </div>
      ))}
      {!readOnly && (
        <Button type="button" size="sm" variant="outline" onClick={form.addTarget} className="self-start pointer-coarse:min-h-11" data-testid="memory-target-add">
          <PlusIcon />{ADD_TARGET}
        </Button>
      )}
    </div>
  )
}

/** What a collection says: its text, and for a shared one whether it is sensitive and where it shows. A project's own
 * memory takes text only. Each field shows the server's refusal of it under it. */
export function CollectionFields({ owner, form, local, readOnly }: { owner: MemoryOwner; form: FieldsForm; local: boolean; readOnly: boolean }) {
  const id = useId()
  const { draft, problems } = form
  const text = (field: "description" | "belongs" | "excludes", label: string) => (
    <Field id={`${id}-${field}`} label={label} problem={problems[field] ?? null}>
      <Textarea id={`${id}-${field}`} rows={field === "description" ? 2 : 3} value={draft[field]} readOnly={readOnly} onChange={(event) => form.set(field, event.target.value)} data-testid={`memory-field-${field}`} />
    </Field>
  )
  return (
    <div className="flex flex-col gap-3">
      {text("description", DESCRIPTION)}
      {text("belongs", BELONGS)}
      {text("excludes", EXCLUDES)}
      {local ? <p className="text-xs text-muted-foreground">{LOCAL_TEXT_ONLY}</p> : (
        <>
          <div className="flex flex-col gap-1 text-sm">
            <div className="flex items-center gap-2">
              <Switch id={`${id}-sensitive`} checked={draft.sensitive} disabled={readOnly} onCheckedChange={(on) => form.set("sensitive", on)} aria-describedby={`${id}-sensitive-hint`} data-testid="memory-field-sensitive" />
              <Label htmlFor={`${id}-sensitive`}>{SENSITIVE}</Label>
            </div>
            <span id={`${id}-sensitive-hint`} className={problems.sensitive ? "text-xs text-destructive" : "text-xs text-muted-foreground"}>{problems.sensitive ?? SENSITIVE_HINT}</span>
          </div>
          <div className="flex flex-col gap-2 text-sm">
            <span id={`${id}-where`} className="font-medium">{SHOWN}</span>
            <ToggleGroup type="single" variant="outline" size="sm" spacing={0} disabled={readOnly} value={draft.everywhere ? WHERE.everywhere : WHERE.targets} onValueChange={(chosen) => { if (chosen) form.set("everywhere", chosen === WHERE.everywhere) }} aria-labelledby={`${id}-where`} className="self-start" data-testid="memory-field-where">
              <ToggleGroupItem value={WHERE.everywhere} className="pointer-coarse:min-h-11">{SHOWN_EVERYWHERE}</ToggleGroupItem>
              <ToggleGroupItem value={WHERE.targets} className="pointer-coarse:min-h-11">{SHOWN_TARGETS}</ToggleGroupItem>
            </ToggleGroup>
            {problems.everywhere && <span className="text-xs text-destructive">{problems.everywhere}</span>}
            {!draft.everywhere && <TargetRows owner={owner} form={form} readOnly={readOnly} id={id} />}
            {problems.targets && <span className="text-xs text-destructive" data-testid="memory-targets-problem">{problems.targets}</span>}
          </div>
        </>
      )}
    </div>
  )
}

/** Creates a shared collection on the hub from its name and what it says. */
export function NewCollectionDialog({ memory, onClose }: { memory: MemoryCollections; onClose: () => void }) {
  const id = useId()
  const form = useFieldsForm({ ...EMPTY_FIELDS, everywhere: true })
  const [name, setName] = useState("")
  const [refusal, setRefusal] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [created, setCreated] = useState<MemoryCollection | null>(null)
  const nameProblem = form.problems.name ?? null
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    const refused = collectionNameProblem(name.trim())
    if (refused !== null) return form.setProblems({ ...form.problems, name: refused })
    if (form.rowProblems.some((row) => row !== null)) return
    setSaving(true)
    setRefusal(null)
    const outcome = await memory.create({ name: name.trim(), ...fieldsOf(form.draft) })
    setSaving(false)
    if (outcome.done) return setCreated(outcome.collection)
    if (outcome.field !== undefined) form.setProblems({ [outcome.field]: outcome.message })
    else setRefusal(outcome.message)
  }
  if (created) return <PlacementReviewDialog owner={memory.owner} collection={created} onClose={onClose} />
  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose() }}>
      <DialogContent className="sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]" data-testid="memory-new-collection">
        <form className="contents" onSubmit={(event) => void submit(event)} noValidate>
          <DialogHeader>
            <DialogTitle>{NEW_COLLECTION}</DialogTitle>
            <DialogDescription>{NEW_COLLECTION_DETAIL}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <Field id={`${id}-name`} label={NAME} hint={NAME_HINT} problem={nameProblem}>
              <Input id={`${id}-name`} value={name} autoComplete="off" spellCheck={false} aria-invalid={nameProblem !== null} onChange={(event) => { setName(event.target.value); form.setProblems(({ name: _, ...rest }) => rest) }} className="font-mono pointer-coarse:min-h-11" data-testid="memory-new-name" />
            </Field>
            <CollectionFields owner={memory.owner} form={form} local={false} readOnly={false} />
            {refusal && <Notice tone="danger" role="alert" data-testid="memory-new-failed">{refusal}</Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose} className="pointer-coarse:min-h-11">{CANCEL}</Button>
            <Button type="submit" disabled={saving} className="pointer-coarse:min-h-11" data-testid="memory-new-save">{saving ? SAVING : CREATE}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
