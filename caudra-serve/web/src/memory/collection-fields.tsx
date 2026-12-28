import { useId, useState, type FormEvent } from "react"
import { PlusIcon, Trash2Icon, XIcon } from "lucide-react"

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
import { BusyIcon } from "#web/memory/busy-icon"
import { SHEET } from "#web/memory/move-dialog"
import { useNewHome } from "#web/spaces/page-scope"
import { EMPTY_FIELDS, fieldsOf, projectChoices, useFieldsForm, type FieldsForm, type MemoryProjects } from "@/headless/use-memory-collection"
import type { MemoryCollections } from "@/headless/use-memory-collections"
import {
  ADD_TARGET,
  BELONGS,
  CANCEL,
  CHOOSE_PROJECT,
  collectionNameProblem,
  CREATE,
  DESCRIPTION,
  EXCLUDES,
  LOADING_PROJECTS,
  LOCAL_TEXT_ONLY,
  NAME,
  NAME_HINT,
  NEW_COLLECTION,
  NEW_COLLECTION_DETAIL,
  PROJECT,
  PROJECT_NAME_UNAVAILABLE,
  PROJECTS_UNAVAILABLE,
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

/** Each target names a project on the machine that owns the collection and an optional folder, picked from that
 * machine's projects by name. Until they are read, or when they cannot be, the rows stay as they are. */
function TargetRows({ projects, form, readOnly, id }: { projects: MemoryProjects; form: FieldsForm; readOnly: boolean; id: string }) {
  const choices = projects.projects === null ? null : projectChoices(projects.projects, form.draft.targets)
  const locked = readOnly || choices === null
  return (
    <div className="flex flex-col gap-2" data-testid="memory-targets">
      {projects.failed && !readOnly && <Notice tone="warning" data-testid="memory-projects-unavailable">{PROJECTS_UNAVAILABLE}</Notice>}
      {form.draft.targets.map((target, index) => (
        <div key={index} className="flex flex-col gap-1" data-testid="memory-target">
          <div className="flex flex-wrap items-end gap-2">
            <div className="flex min-w-40 flex-1 flex-col gap-1 text-sm">
              <Label htmlFor={`${id}-project-${index}`}>{PROJECT}</Label>
              <Select value={choices === null ? "" : target.project} disabled={locked} onValueChange={(project) => form.setTarget(index, { ...target, project })}>
                <SelectTrigger id={`${id}-project-${index}`} aria-invalid={form.rowProblems[index] != null} className="w-full pointer-coarse:min-h-11" data-testid="memory-target-project">
                  <SelectValue placeholder={choices !== null ? CHOOSE_PROJECT : projects.failed ? PROJECT_NAME_UNAVAILABLE : LOADING_PROJECTS} />
                </SelectTrigger>
                <SelectContent>
                  {choices?.map((choice) => (
                    <SelectItem key={choice.id} value={choice.id} disabled={!choice.known} className={choice.known ? undefined : "text-muted-foreground"} data-known={choice.known}>{choice.label}</SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
            <div className="flex min-w-40 flex-1 flex-col gap-1 text-sm">
              <Label htmlFor={`${id}-subpath-${index}`}>{SUBPATH}</Label>
              <Input id={`${id}-subpath-${index}`} value={target.subpath} readOnly={locked || choices?.some((choice) => choice.id === target.project && !choice.known)} spellCheck={false} autoComplete="off" placeholder="services/api/" onChange={(event) => form.setTarget(index, { ...target, subpath: event.target.value })} className="font-mono pointer-coarse:min-h-11" data-testid="memory-target-subpath" />
            </div>
            {!readOnly && (
              <Button type="button" size="icon-sm" variant="ghost" aria-label={REMOVE_TARGET} title={REMOVE_TARGET} onClick={() => form.removeTarget(index)} className="pointer-coarse:size-11">
                <Trash2Icon />
              </Button>
            )}
          </div>
          {form.rowProblems[index] && <span className="text-xs text-destructive" data-testid="memory-target-problem">{form.rowProblems[index]}</span>}
        </div>
      ))}
      {!readOnly && (
        <Button type="button" size="sm" variant="outline" disabled={choices === null} onClick={form.addTarget} className="self-start pointer-coarse:min-h-11" data-testid="memory-target-add">
          <PlusIcon />{ADD_TARGET}
        </Button>
      )}
    </div>
  )
}

/** What a collection says: its text, and for a shared one whether it is sensitive and where it shows. A project's own
 * memory takes text only. Each field shows the server's refusal of it under it. */
export function CollectionFields({ projects, form, local, readOnly }: { projects: MemoryProjects; form: FieldsForm; local: boolean; readOnly: boolean }) {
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
            {!draft.everywhere && <TargetRows projects={projects} form={form} readOnly={readOnly} id={id} />}
            {problems.targets && <span className="text-xs text-destructive" data-testid="memory-targets-problem">{problems.targets}</span>}
          </div>
        </>
      )}
    </div>
  )
}

/** Creates a shared collection on the hub from its name and what it says. */
export function NewCollectionDialog({ memory, projects, onClose }: { memory: MemoryCollections; projects: MemoryProjects; onClose: () => void }) {
  const id = useId()
  const form = useFieldsForm({ ...EMPTY_FIELDS, everywhere: true })
  const home = useNewHome()
  const [name, setName] = useState("")
  const [refusal, setRefusal] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const nameProblem = form.problems.name ?? null
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    const refused = collectionNameProblem(name.trim())
    if (refused !== null) return form.setProblems({ ...form.problems, name: refused })
    if (form.rowProblems.some((row) => row !== null)) return
    setSaving(true)
    setRefusal(null)
    const outcome = await memory.create({ name: name.trim(), ...fieldsOf(form.draft), space: home.space })
    setSaving(false)
    if (outcome.done) return onClose()
    if (outcome.field !== undefined) form.setProblems({ [outcome.field]: outcome.message })
    else setRefusal(outcome.message)
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose() }}>
      <DialogContent className={SHEET} data-testid="memory-new-collection">
        <form className="contents" onSubmit={(event) => void submit(event)} noValidate>
          <DialogHeader>
            <DialogTitle>{home.title(NEW_COLLECTION)}</DialogTitle>
            <DialogDescription>{NEW_COLLECTION_DETAIL}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <Field id={`${id}-name`} label={NAME} hint={NAME_HINT} problem={nameProblem}>
              <Input id={`${id}-name`} value={name} autoComplete="off" spellCheck={false} aria-invalid={nameProblem !== null} onChange={(event) => { setName(event.target.value); form.setProblems(({ name: _, ...rest }) => rest) }} className="font-mono pointer-coarse:min-h-11" data-testid="memory-new-name" />
            </Field>
            {home.field}
            <CollectionFields projects={projects} form={form} local={false} readOnly={false} />
            {refusal && <Notice tone="danger" role="alert" data-testid="memory-new-failed">{refusal}</Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose} className="pointer-coarse:min-h-11"><XIcon />{CANCEL}</Button>
            <Button type="submit" disabled={saving || home.gone} className="pointer-coarse:min-h-11" data-testid="memory-new-save"><BusyIcon busy={saving} icon={PlusIcon} />{saving ? SAVING : CREATE}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
