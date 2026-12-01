import { useEffect, useId, useState } from "react"
import { Link, useNavigate } from "@tanstack/react-router"
import { PlusIcon, RotateCcwIcon, SettingsIcon, XIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { useNodeSettings, type SettingsForm } from "@/headless/use-settings"
import type { NodeId } from "@/lib/node"
import type { NodeInstance } from "@/nodes/api"
import type { Envelope, SettingField, SettingsSection, Source } from "@/settings/api"
import { APPLIES_TEXT, ignoredNote, initialInput, NO_PROJECT, overrideNote, secretState, type Draft, type Input as DraftInput } from "@/settings/form"
import { useApp } from "@/store"
import { projectsOf } from "@/store/projects"

export const LOADING_SETTINGS = "Loading settings…"
export const SETTINGS_UNSUPPORTED = "This node's Caudra does not serve its settings to the hub. Update Caudra on the node to change them here."
export const NO_SUCH_SECTION = "This node has no settings page with that name."
export const SAVE = "Save"
export const DISCARD = "Discard changes"
export const RELOAD = "Reload"
export const RESET = "Reset to default"
export const REPLACE = "Replace"
export const CLEAR = "Clear"
export const RESETS_ON_SAVE = "Resets to the default when you save."
export const SETTINGS_DETAIL = "The global caudra.toml on this node, the file /settings edits in its terminal UI."
export const READING_PROJECT = "Reading the project's settings…"
/** What the project picker holds while no project is chosen, which no project root can be. */
const NO_PROJECT_VALUE = "none"
const SOURCE_LABELS: Record<Source, string> = { default: "Default", global: "Global", project: "Project", env: "Environment", cli: "Command line" }
const SECTION_LINK =
  "flex min-h-8 shrink-0 items-center rounded-md px-2.5 text-sm text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11 aria-[current=page]:bg-accent aria-[current=page]:font-medium aria-[current=page]:text-foreground"
const SWITCH =
  "relative h-5 w-9 shrink-0 cursor-pointer appearance-none rounded-full bg-input transition-colors before:absolute before:top-0.5 before:left-0.5 before:size-4 before:rounded-full before:bg-background before:shadow before:transition-transform checked:bg-primary checked:before:translate-x-4 focus-visible:outline-2 focus-visible:outline-ring motion-reduce:transition-none motion-reduce:before:transition-none"

/** A node's settings, one section at a time, saved together. Without `section` it opens the first. */
export function SettingsPage({ node, section, instances }: { node: NodeId; section: string | undefined; instances: readonly NodeInstance[] }) {
  const form = useNodeSettings(node, instances)
  const navigate = useNavigate()
  const { view } = form
  const first = view.state === "ready" ? view.schema.sections[0]?.id : undefined
  useEffect(() => {
    if (section === undefined && first !== undefined) void navigate({ to: "/nodes/$node/settings/$section", params: { node, section: first }, replace: true })
  }, [section, first, node, navigate])
  switch (view.state) {
    case "loading":
      return <p role="status" className="text-muted-foreground" data-testid="settings-status">{LOADING_SETTINGS}</p>
    case "unsupported":
      return <EmptyState icon={SettingsIcon} data-testid="settings-unsupported">{SETTINGS_UNSUPPORTED}</EmptyState>
    case "failed":
      return (
        <Notice tone="danger" data-testid="settings-failed" action={<Button size="sm" variant="outline" onClick={form.reload}>{RELOAD}</Button>}>
          {view.message}
        </Notice>
      )
    case "ready": {
      const shown = view.schema.sections.find((candidate) => candidate.id === section)
      return (
        <section aria-label="Settings" className="flex flex-col gap-4" data-testid="node-settings">
          <p className="text-sm text-muted-foreground">{SETTINGS_DETAIL}</p>
          <ProjectPicker node={node} form={form} />
          <nav aria-label="Settings sections" className="flex flex-wrap gap-1">
            {view.schema.sections.map((listed) => (
              <Link key={listed.id} to="/nodes/$node/settings/$section" params={{ node, section: listed.id }} className={SECTION_LINK} data-testid={`settings-section-${listed.id}`}>
                {listed.title}
              </Link>
            ))}
          </nav>
          <SaveBar form={form} />
          {shown ? <SectionForm key={shown.id} section={shown} form={form} settings={form.project?.state === "ready" ? form.project.reply.settings : view.reply.settings} /> : section !== undefined && <p role="status" className="text-muted-foreground">{NO_SUCH_SECTION}</p>}
        </section>
      )
    }
  }
}

/** A project of the node whose `.caudra/caudra.toml` counts when the page says where each value comes from. */
function ProjectPicker({ node, form }: { node: NodeId; form: SettingsForm }) {
  const projects = useApp((state) => projectsOf(state, node)) ?? []
  const { project } = form
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-sm text-muted-foreground" id="settings-project-label">Project</span>
        <Select value={project?.root ?? NO_PROJECT_VALUE} onValueChange={(root) => form.chooseProject(root === NO_PROJECT_VALUE ? null : root)}>
          <SelectTrigger size="sm" aria-labelledby="settings-project-label" className="min-w-48 pointer-coarse:min-h-11" data-testid="settings-project">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={NO_PROJECT_VALUE}>{NO_PROJECT}</SelectItem>
            {projects.map((listed) => <SelectItem key={listed.id} value={listed.root}>{listed.name}</SelectItem>)}
          </SelectContent>
        </Select>
        {project?.state === "loading" && <span role="status" className="text-xs text-muted-foreground">{READING_PROJECT}</span>}
      </div>
      {project?.state === "failed" && <Notice tone="danger" data-testid="settings-project-failed">{project.message}</Notice>}
    </div>
  )
}

/** Saving and its outcome: one write of every change, a conflict that asks to reload, and what the change needs. */
function SaveBar({ form }: { form: SettingsForm }) {
  const changed = Object.keys(form.drafts).length
  return (
    <div className="flex flex-col gap-2">
      {form.failure &&
        (form.failure.kind === "stale" ? (
          <Notice tone="warning" data-testid="settings-conflict" action={<Button size="sm" variant="outline" onClick={form.reload} data-testid="settings-reload">{RELOAD}</Button>}>
            {form.failure.message}
          </Notice>
        ) : (
          <Notice tone="danger" data-testid="settings-error">{form.failure.message}</Notice>
        ))}
      {form.notice && <Notice tone="info" data-testid="settings-saved">{form.notice}</Notice>}
      <div className="flex items-center gap-2">
        <Button size="sm" disabled={changed === 0 || form.saving} onClick={() => void form.save()} className="pointer-coarse:min-h-11" data-testid="settings-save">
          {SAVE}
          {changed > 0 && <Badge variant="secondary">{changed}</Badge>}
        </Button>
        {changed > 0 && (
          <Button size="sm" variant="ghost" disabled={form.saving} onClick={form.reload} className="pointer-coarse:min-h-11" data-testid="settings-discard">
            {DISCARD}
          </Button>
        )}
      </div>
    </div>
  )
}

function SectionForm({ section, form, settings }: { section: SettingsSection; form: SettingsForm; settings: Record<string, Envelope> }) {
  return (
    <div className="flex flex-col gap-6">
      {section.tables.map((table, index) => (
        <section key={table.path.join(".")} aria-label={index === 0 ? section.title : table.path.join(".")} className="flex flex-col gap-3">
          {index > 0 && <h2 className="font-mono text-sm font-medium">[{table.path.join(".")}]</h2>}
          {table.fields.map((field) => (
            <FieldRow key={field.key} field={field} envelope={settings[field.key]} draft={form.drafts[field.key]} problem={form.problems[field.key]} edit={(draft) => form.edit(field.key, draft)} />
          ))}
        </section>
      ))}
    </div>
  )
}

/** One key: its control, where its value in force comes from, when a change applies, and a reset to its default. */
function FieldRow({ field, envelope, draft, problem, edit }: { field: SettingField; envelope: Envelope | undefined; draft: Draft | undefined; problem: string | undefined; edit: (draft: Draft | null) => void }) {
  const id = useId()
  const override = overrideNote(field, envelope)
  const ignored = ignoredNote(field, envelope)
  const input = draft?.op === "set" ? draft.input : initialInput(field, envelope)
  const set = (next: DraftInput) => edit({ op: "set", input: next })
  const resettable = draft?.op !== "unset" && (envelope?.stored !== null || draft !== undefined)
  return (
    <div className="flex flex-col gap-1.5 border-b pb-3" data-testid={`settings-field-${field.key}`}>
      <div className="flex flex-wrap items-center gap-2">
        <label htmlFor={id} className="font-mono text-sm font-medium">{field.name}</label>
        {envelope && <Badge variant="outline" data-testid="settings-source">{SOURCE_LABELS[envelope.source]}</Badge>}
        {draft && <Badge variant="secondary">Changed</Badge>}
        {resettable && !field.secret && (
          <Button size="xs" variant="ghost" className="ml-auto pointer-coarse:min-h-11" onClick={() => edit({ op: "unset" })} data-testid="settings-reset">
            <RotateCcwIcon />
            {RESET}
          </Button>
        )}
      </div>
      {field.description && <p className="text-xs text-muted-foreground">{field.description}</p>}
      {field.secret ? (
        <SecretControl id={id} envelope={envelope} draft={draft} edit={edit} />
      ) : draft?.op === "unset" ? (
        <p className="text-sm text-muted-foreground" data-testid="settings-resets">
          {RESETS_ON_SAVE}{" "}
          <Button size="xs" variant="link" onClick={() => edit(null)}>Undo</Button>
        </p>
      ) : (
        <ValueControl id={id} field={field} input={input} invalid={problem !== undefined} set={set} />
      )}
      {problem && <p role="alert" className="text-xs text-destructive" data-testid="settings-problem">{problem}</p>}
      {override && <p className="text-xs text-amber-700 dark:text-amber-400" data-testid="settings-override">{override}</p>}
      {ignored && <p className="text-xs text-amber-700 dark:text-amber-400" data-testid="settings-ignored">{ignored}</p>}
      <p className="text-xs text-muted-foreground" data-testid="settings-applies">{APPLIES_TEXT[field.applies]}</p>
    </div>
  )
}

function ValueControl({ id, field, input, invalid, set }: { id: string; field: SettingField; input: DraftInput; invalid: boolean; set: (input: DraftInput) => void }) {
  switch (field.kind) {
    case "bool":
      return <input id={id} type="checkbox" role="switch" className={SWITCH} checked={input === true} onChange={(event) => set(event.target.checked)} />
    case "integer":
    case "float":
      return (
        <Input id={id} type="number" inputMode={field.kind === "integer" ? "numeric" : "decimal"} step={field.kind === "integer" ? 1 : "any"} min={field.min ?? undefined} max={field.max ?? undefined}
          aria-invalid={invalid} value={String(input)} onChange={(event) => set(event.target.value)} className="max-w-48" />
      )
    case "choice":
      return (
        <Select value={String(input)} onValueChange={set}>
          <SelectTrigger id={id} size="sm" aria-invalid={invalid} className="min-w-40 pointer-coarse:min-h-11">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {field.choices.map((choice) => <SelectItem key={choice} value={choice}>{choice}</SelectItem>)}
          </SelectContent>
        </Select>
      )
    case "list":
      return <ListControl id={id} field={field} items={Array.isArray(input) ? input : []} set={set} />
    case "text":
      return <Input id={id} aria-invalid={invalid} value={String(input)} onChange={(event) => set(event.target.value)} />
  }
}

/** A list: a box for each choice when the key names its choices, else its items with a way to add and remove one. */
function ListControl({ id, field, items, set }: { id: string; field: SettingField; items: string[]; set: (items: string[]) => void }) {
  const [adding, setAdding] = useState("")
  if (field.choices.length > 0) {
    return (
      <div id={id} role="group" className="flex flex-wrap gap-x-4 gap-y-1">
        {field.choices.map((choice) => (
          <label key={choice} className="flex min-h-8 items-center gap-2 text-sm pointer-coarse:min-h-11">
            <input type="checkbox" checked={items.includes(choice)} onChange={(event) => set(event.target.checked ? field.choices.filter((listed) => listed === choice || items.includes(listed)) : items.filter((item) => item !== choice))} />
            {choice}
          </label>
        ))}
      </div>
    )
  }
  const add = () => {
    if (adding.trim() === "") return
    set([...items, adding.trim()])
    setAdding("")
  }
  return (
    <div className="flex flex-col gap-1.5">
      {items.map((item, index) => (
        <div key={index} className="flex items-center gap-1.5">
          <Input aria-label={`Item ${index + 1}`} value={item} onChange={(event) => set(items.map((listed, at) => (at === index ? event.target.value : listed)))} />
          <Button size="icon-sm" variant="ghost" aria-label={`Remove item ${index + 1}`} className="pointer-coarse:size-11" onClick={() => set(items.filter((_, at) => at !== index))}>
            <XIcon />
          </Button>
        </div>
      ))}
      <div className="flex items-center gap-1.5">
        <Input id={id} placeholder="Add an item" value={adding} onChange={(event) => setAdding(event.target.value)} onKeyDown={(event) => { if (event.key === "Enter") add() }} />
        <Button size="icon-sm" variant="outline" aria-label="Add item" className="pointer-coarse:size-11" onClick={add}>
          <PlusIcon />
        </Button>
      </div>
    </div>
  )
}

/** A secret is never shown: only its reference as written, or whether it is set. It can be replaced or cleared. */
function SecretControl({ id, envelope, draft, edit }: { id: string; envelope: Envelope | undefined; draft: Draft | undefined; edit: (draft: Draft | null) => void }) {
  const stored = envelope?.stored !== null && envelope?.stored !== undefined
  if (draft?.op === "set") {
    return (
      <div className="flex items-center gap-1.5">
        <Input id={id} type="password" autoComplete="off" autoFocus placeholder="New value, or {env:NAME}" value={String(draft.input)} onChange={(event) => edit({ op: "set", input: event.target.value })} data-testid="settings-secret-input" />
        <Button size="sm" variant="ghost" onClick={() => edit(null)}>Cancel</Button>
      </div>
    )
  }
  return (
    <div className="flex flex-wrap items-center gap-2">
      <span id={id} className="font-mono text-sm" data-testid="settings-secret-state">{draft?.op === "unset" ? RESETS_ON_SAVE : secretState(envelope)}</span>
      <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => edit({ op: "set", input: "" })} data-testid="settings-secret-replace">{REPLACE}</Button>
      {stored && draft === undefined && <Button size="sm" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => edit({ op: "unset" })} data-testid="settings-secret-clear">{CLEAR}</Button>}
      {draft?.op === "unset" && <Button size="sm" variant="ghost" onClick={() => edit(null)}>Undo</Button>}
    </div>
  )
}
