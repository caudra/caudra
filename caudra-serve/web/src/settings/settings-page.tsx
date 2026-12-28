import { useEffect, useId, useRef, useState, type ReactNode } from "react"
import { Link, useBlocker, useNavigate } from "@tanstack/react-router"
import { LockIcon, MessageSquarePlusIcon, PlusIcon, RotateCcwIcon, RotateCwIcon, SaveIcon, SettingsIcon, Share2Icon, XIcon, type LucideIcon } from "lucide-react"

import type { SettingSeed } from "#web/bulk/apply-dialog"
import { BulkApply } from "#web/bulk/bulk-apply"
import { APPLY_TO_OTHERS, applyKeyLabel } from "@/bulk/words"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { Sticky, StickyStack, useStickyTop } from "#web/components/surfaces/sticky"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Card, CardContent, CardDescription, CardTitle } from "#web/components/ui/card"
import { Checkbox } from "#web/components/ui/checkbox"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Switch } from "#web/components/ui/switch"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { HelpButton } from "#web/docs/help-button"
import { DISCARD, RELOAD, SAVE, unsaved } from "#web/settings/save-words"
import { useNodeSettings, type SettingsForm } from "@/headless/use-settings"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { NodeInstance } from "@/nodes/api"
import { LOADING_SETTINGS } from "@/nodes/fleet"
import type { Applies, Envelope, SettingField, SettingsSection, SettingsTable, Stored } from "@/settings/api"
import {
  APPLIES_LABELS,
  APPLIES_TEXT,
  codeSpans,
  compactControl,
  copyable,
  fieldLabel,
  GLOBAL_ONLY,
  GLOBAL_ONLY_DETAIL,
  ignoredNote,
  initialInput,
  lockedBy,
  NO_PROJECT,
  overrideNote,
  secretState,
  segmented,
  shownDefault,
  SOURCE_DETAIL,
  SOURCE_LABELS,
  storedText,
  summaryOf,
  tableTitle,
  USES_REFERENCE,
  usesReference,
  type Draft,
  type Input as DraftInput,
} from "@/settings/form"
import { listedNodes, useApp } from "@/store"
import { projectsOf } from "@/store/projects"

export const SETTINGS_UNSUPPORTED = "This node's Caudra does not serve its settings to the hub. Update Caudra on the node to change them here."
export const NO_SUCH_SECTION = "This node has no settings page with that name."
export const RESET = "Reset to default"
export const REPLACE = "Replace"
export const CLEAR = "Clear"
export const UNDO = "Undo"
export const RESETS_ON_SAVE = "Resets to the default when you save."
export const SETTINGS_DETAIL = "Save writes changes from all sections to this node's global caudra.toml."
export const READING_PROJECT = "Reading the project's settings…"
export const SECTIONS = "Settings sections"
export const PROJECT = "Project"
export const CHANGED = "Changed"
export const DEFAULT_IS = "Default"
export const MORE = "More"
export const LESS = "Less"
/** What the project picker holds while no project is chosen, which no project root can be. */
const NO_PROJECT_VALUE = "none"
const APPLIES_ICONS: Record<Exclude<Applies, "now">, LucideIcon> = { new_session: MessageSquarePlusIcon, restart: RotateCwIcon }
const SECTION_LINK =
  "flex min-h-8 items-center rounded-md px-2.5 text-sm text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11 aria-[current=page]:bg-accent aria-[current=page]:font-medium aria-[current=page]:text-foreground"
const NOTE = "text-xs text-amber-700 dark:text-amber-400"

/** A node's settings, one section at a time, saved together. Without `section` it opens the first. */
export function SettingsPage({ node, section, instances }: { node: NodeId; section: string | undefined; instances: readonly NodeInstance[] }) {
  const form = useNodeSettings(node, instances)
  const navigate = useNavigate()
  const { view } = form
  useBlocker({
    disabled: !form.saving && Object.keys(form.drafts).length === 0,
    shouldBlockFn: ({ next }) => {
      if (next.pathname.startsWith(`/nodes/${node}/settings/`)) return false
      return form.saving || !window.confirm("Discard unsaved changes to this node's caudra.toml?")
    },
  })
  const others = useApp((state) => node !== SELF_NODE || listedNodes(state).some((listed) => listed.kind === "remote" && listed.revoked_at === null))
  const [seed, setSeed] = useState<SettingSeed | null>(null)
  const [applying, setApplying] = useState(false)
  const opener = useRef<HTMLElement | null>(null)
  const apply = others ? (field: SettingField, envelope: Envelope, button: HTMLElement) => {
    opener.current = button
    setSeed({ source: node, field, envelope, previous: Object.hasOwn(form.previous, field.key) ? form.previous[field.key] : undefined })
    setApplying(true)
  } : undefined
  const stickyTop = useStickyTop()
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
      const { sections } = view.schema
      const shown = sections.find((candidate) => candidate.id === section)
      const project = form.project?.state === "ready" ? form.project.reply.settings : null
      return (
        <section aria-label="Settings" className="@container" data-testid="node-settings">
          <div className="flex flex-col gap-4 @2xl:flex-row @2xl:items-start @2xl:gap-6">
            <nav aria-label={SECTIONS} style={{ top: stickyTop }} className="flex flex-col gap-0.5 @max-2xl:hidden @2xl:sticky @2xl:w-40 @2xl:shrink-0">
              {sections.map((listed) => (
                <Link key={listed.id} to="/nodes/$node/settings/$section" params={{ node, section: listed.id }} className={SECTION_LINK} data-testid={`settings-section-${listed.id}`}>
                  {listed.title}
                </Link>
              ))}
            </nav>
            <div className="flex min-w-0 flex-1 flex-col gap-4">
              <StickyStack
                className="-mx-1 -my-2 flex flex-wrap items-center gap-2 px-1 py-2"
                data-testid="settings-section-bar"
                header={
                  <>
                    <SectionPicker node={node} sections={sections} current={shown?.id} />
                    <h2 className="text-base font-semibold @max-2xl:sr-only">{shown?.title}</h2>
                  </>
                }
              >
                <p className="text-sm text-muted-foreground" data-testid="settings-target">{SETTINGS_DETAIL}</p>
                <ProjectPicker node={node} form={form} />
                {form.project?.state === "failed" && <Notice tone="danger" data-testid="settings-project-failed">{form.project.message}</Notice>}
                {shown ? (
                  <SectionForm key={shown.id} section={shown} form={form} settings={view.reply.settings} project={project} apply={apply} />
                ) : (
                  section !== undefined && <p role="status" className="text-muted-foreground">{NO_SUCH_SECTION}</p>
                )}
                <SaveBar form={form} />
              </StickyStack>
            </div>
          </div>
          {seed && <BulkApply start={seed} open={applying} onOpenChange={setApplying} opener={opener} />}
        </section>
      )
    }
  }
}

/** The sections as a menu, in place of the list where the page is narrow. */
function SectionPicker({ node, sections, current }: { node: NodeId; sections: readonly SettingsSection[]; current: string | undefined }) {
  const navigate = useNavigate()
  return (
    <Select value={current} onValueChange={(section) => void navigate({ to: "/nodes/$node/settings/$section", params: { node, section } })}>
      <SelectTrigger aria-label={SECTIONS} className="min-w-40 font-medium @2xl:hidden pointer-coarse:min-h-11" data-testid="settings-section-picker">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {sections.map((listed) => <SelectItem key={listed.id} value={listed.id}>{listed.title}</SelectItem>)}
      </SelectContent>
    </Select>
  )
}

/** A project of the node whose `.caudra/caudra.toml` the page shows beside each key it sets. */
function ProjectPicker({ node, form }: { node: NodeId; form: SettingsForm }) {
  const projects = useApp((state) => projectsOf(state, node)) ?? []
  const { project } = form
  const labelId = useId()
  if (!project && projects.length === 0) return null
  return (
    <div className="flex flex-wrap items-center gap-2">
      <span className="text-sm" id={labelId}>Compare project overrides</span>
      <span className="flex items-center gap-1 text-xs text-muted-foreground"><LockIcon aria-hidden className="size-3" />Read-only</span>
      <Select value={project?.root ?? NO_PROJECT_VALUE} onValueChange={(root) => form.chooseProject(root === NO_PROJECT_VALUE ? null : root)}>
        <SelectTrigger size="sm" aria-labelledby={labelId} className="min-w-36 max-w-full pointer-coarse:min-h-11" data-testid="settings-project">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={NO_PROJECT_VALUE}>{NO_PROJECT}</SelectItem>
          {projects.map((listed) => <SelectItem key={listed.id} value={listed.root}>{listed.name}</SelectItem>)}
        </SelectContent>
      </Select>
      {project?.state === "loading" && <span role="status" className="text-xs text-muted-foreground">{READING_PROJECT}</span>}
    </div>
  )
}

/** The changes waiting to be saved and what the last save did, held at the bottom of the page while there are any. */
function SaveBar({ form }: { form: SettingsForm }) {
  const changed = Object.keys(form.drafts).length
  if (changed === 0 && !form.failure && !form.notice) return null
  return (
    <div className="sticky bottom-0 z-10 -mx-1 flex flex-col gap-2 bg-background/95 px-1 pt-2 pb-[max(0.5rem,env(safe-area-inset-bottom))] backdrop-blur supports-backdrop-filter:bg-background/80" data-testid="settings-save-bar">
      {form.failure &&
        (form.failure.kind === "stale" ? (
          <Notice tone="warning" data-testid="settings-conflict" action={<Button size="sm" variant="outline" onClick={form.reload} data-testid="settings-reload">{RELOAD}</Button>}>
            {form.failure.message}
          </Notice>
        ) : (
          <Notice tone="danger" data-testid="settings-error">{form.failure.message}</Notice>
        ))}
      {form.notice && <Notice tone="info" data-testid="settings-saved">{form.notice}</Notice>}
      {changed > 0 && (
        <div className="flex flex-wrap items-center gap-2 rounded-xl border bg-card p-2 pl-3 shadow-sm">
          <span className="text-sm font-medium" role="status">{form.saving ? "Saving caudra.toml…" : `${unsaved(changed)} in caudra.toml`}</span>
          <Button size="sm" variant="ghost" disabled={form.saving} onClick={form.reload} className="ml-auto pointer-coarse:min-h-11" data-testid="settings-discard">
            <RotateCcwIcon />{DISCARD}
          </Button>
          <Button size="sm" disabled={form.saving || form.failure?.kind === "stale"} onClick={() => void form.save()} className="pointer-coarse:min-h-11" data-testid="settings-save">
            <SaveIcon />{SAVE}
            <Badge variant="secondary">{changed}</Badge>
          </Button>
        </div>
      )}
    </div>
  )
}

interface SectionProps {
  section: SettingsSection
  form: SettingsForm
  settings: Record<string, Envelope>
  /** The chosen project's reply, null without one. */
  project: Record<string, Envelope> | null
  /** Opens the dialog that copies a key to other nodes, from `button`. Undefined while there is no other node. */
  apply?: (field: SettingField, envelope: Envelope, button: HTMLElement) => void
}

function SectionForm({ section, form, settings, project, apply }: SectionProps) {
  return (
    <div className="flex flex-col gap-4">
      {section.tables.map((table) => (
        <TableCard key={table.path.join(".")} table={table} form={form} settings={settings} project={project} apply={apply} />
      ))}
    </div>
  )
}

/** One table of caudra.toml: its name, what it holds, its docs, and a row for each key. */
function TableCard({ table, form, settings, project, apply }: Omit<SectionProps, "section"> & { table: SettingsTable }) {
  const title = tableTitle(table)
  const path = table.path.length > 0 ? `[${table.path.join(".")}]` : null
  return (
    <Card size="sm" aria-label={title} role="group" className="overflow-clip [--sticky-surface:var(--card)]" data-testid={`settings-table-${table.path.join(".") || "top"}`}>
      <Sticky className="-mt-2 -mb-3 flex items-start gap-1 px-3 pt-2 pb-0.75 data-stuck:overflow-clip">
        <CardTitle className="flex flex-1 flex-wrap items-baseline gap-x-2">
          {title}
          {path && <code className="text-xs font-normal text-muted-foreground">{path}</code>}
        </CardTitle>
        {table.docs && <HelpButton address={table.docs} label={title} className="-mb-2.25 pointer-coarse:-my-3.25 pointer-coarse:size-11" />}
      </Sticky>
      <CardDescription className="border-b px-3 pb-3">{table.summary}</CardDescription>
      <CardContent className="flex flex-col divide-y">
        {table.fields.map((field) => (
          <FieldRow
            key={field.key}
            field={field}
            envelope={settings[field.key]}
            projectSets={project?.[field.key]?.project}
            projectChosen={project !== null}
            draft={form.drafts[field.key]}
            problem={form.problems[field.key]}
            edit={(draft) => form.edit(field.key, draft)}
            apply={apply && form.drafts[field.key] === undefined && copyable(field, settings[field.key]) ? (button) => apply(field, settings[field.key]!, button) : undefined}
            uncopyable={apply !== undefined && usesReference(field, settings[field.key])}
          />
        ))}
      </CardContent>
    </Card>
  )
}

/** `text` with the code it names set as code. */
function WithCode({ text }: { text: string }) {
  return codeSpans(text).map((span, index) => (span.code ? <code key={index} className="rounded bg-muted px-1 py-px text-[0.8125rem] text-foreground">{span.text}</code> : span.text))
}

/** A key's description: its first sentence, and the rest once asked for. */
function Description({ text }: { text: string }) {
  const [open, setOpen] = useState(false)
  const { summary, rest } = summaryOf(text)
  return (
    <p className="text-sm text-pretty text-muted-foreground @lg/field:col-span-2" data-testid="settings-description" data-dense>
      <WithCode text={open || rest === "" ? text : summary} />
      {rest !== "" && (
        <>
          {" "}
          <button type="button" aria-expanded={open} onClick={() => setOpen(!open)} className="relative rounded-sm font-medium text-foreground underline-offset-2 after:absolute after:-inset-x-2 after:-inset-y-3 hover:underline" data-testid="settings-description-more">
            {open ? LESS : MORE}
          </button>
        </>
      )}
    </p>
  )
}

/** A short mark whose meaning a tooltip gives. */
function Hint({ children, detail }: { children: ReactNode; detail: string }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <span tabIndex={0} className="inline-flex rounded-sm outline-none focus-visible:ring-2 focus-visible:ring-ring">{children}</span>
      </TooltipTrigger>
      <TooltipContent className="max-w-64">{detail}</TooltipContent>
    </Tooltip>
  )
}

/** When a change to a key applies, where that is later than at once. */
function AppliesBadge({ applies }: { applies: Exclude<Applies, "now"> }) {
  const Icon = APPLIES_ICONS[applies]
  return (
    <Hint detail={APPLIES_TEXT[applies]}>
      <Badge variant="outline" className="text-muted-foreground" data-testid="settings-applies">
        <Icon aria-hidden />
        {APPLIES_LABELS[applies]}
      </Badge>
    </Hint>
  )
}

interface FieldRowProps {
  field: SettingField
  envelope: Envelope | undefined
  /** What the chosen project's file sets for the key, undefined when it sets nothing or none is chosen. */
  projectSets: Stored | undefined
  projectChosen: boolean
  draft: Draft | undefined
  problem: string | undefined
  edit: (draft: Draft | null) => void
  /** Opens the dialog that copies this key to other nodes, undefined when it cannot be copied now. */
  apply?: (button: HTMLElement) => void
  /** Whether the key could go to other nodes but for the reference its value names. */
  uncopyable?: boolean
}

/** One key: its name, the file's spelling of it and its default, where its value in force comes from, when a change
 * applies, its control, and a reset to its default. A small control sits beside the name where the row is wide, and
 * a changed key is marked at its edge. */
function FieldRow({ field, envelope, projectSets, projectChosen, draft, problem, edit, apply, uncopyable }: FieldRowProps) {
  const id = useId()
  const labelId = `${id}-label`
  const override = overrideNote(field, envelope)
  const ignored = ignoredNote(field, envelope)
  const input = draft?.op === "set" ? draft.input : initialInput(field, envelope)
  const set = (next: DraftInput) => edit({ op: "set", input: next })
  const resettable = draft?.op !== "unset" && (envelope?.stored !== null || draft !== undefined)
  const locked = envelope?.locked_by ?? null
  const compact = compactControl(field) && draft?.op !== "unset"
  const applies = field.applies === "now" ? null : field.applies
  const fallback = shownDefault(field)
  const control = field.secret ? (
    <SecretControl id={id} envelope={envelope} draft={draft} edit={edit} />
  ) : draft?.op === "unset" ? (
    <p className="text-sm text-muted-foreground" data-testid="settings-resets">
      {RESETS_ON_SAVE}{" "}
      <Button size="xs" variant="link" onClick={() => edit(null)}>{UNDO}</Button>
    </p>
  ) : (
    <ValueControl id={id} labelId={labelId} field={field} input={input} invalid={problem !== undefined} disabled={locked !== null} set={set} />
  )
  const reset = resettable && !field.secret && locked === null ? (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button size="icon-sm" variant="ghost" aria-label={RESET} className="shrink-0 text-muted-foreground pointer-coarse:size-11" onClick={() => edit({ op: "unset" })} data-testid="settings-reset">
          <RotateCcwIcon />
        </Button>
      </TooltipTrigger>
      <TooltipContent>{RESET}</TooltipContent>
    </Tooltip>
  ) : null
  const copy = apply ? (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button size="icon-sm" variant="ghost" aria-label={applyKeyLabel(fieldLabel(field))} className="shrink-0 text-muted-foreground pointer-coarse:size-11" onClick={(event) => apply(event.currentTarget)} data-testid="settings-apply-others">
          <Share2Icon />
        </Button>
      </TooltipTrigger>
      <TooltipContent>{APPLY_TO_OTHERS}</TooltipContent>
    </Tooltip>
  ) : null
  return (
    <div className="group/field relative @container/field flex flex-col gap-2 py-3 first:pt-1 last:pb-0" data-testid={`settings-field-${field.key}`} data-changed={draft ? "" : undefined}>
      {draft && <span aria-hidden className="absolute inset-y-3 -left-3 w-0.5 rounded-full bg-primary group-first/field:top-1 group-last/field:bottom-0" />}
      <div className="grid gap-x-6 gap-y-1.5 @lg/field:grid-cols-[minmax(0,1fr)_auto]">
        <Label id={labelId} htmlFor={id} className="min-w-0 text-sm font-medium @lg/field:self-center">
          {fieldLabel(field)}
          {draft && <span className="sr-only">({CHANGED})</span>}
        </Label>
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground @lg/field:col-span-2">
          <code>{field.key}</code>
          {fallback !== null && <span>{DEFAULT_IS}: <code>{fallback}</code></span>}
          {envelope && envelope.source !== "default" && (
            <Hint detail={SOURCE_DETAIL[envelope.source]}>
              <Badge variant="outline" data-testid="settings-source">{SOURCE_LABELS[envelope.source]}</Badge>
            </Hint>
          )}
          {applies && <AppliesBadge applies={applies} />}
          {projectChosen && field.scope === "global" && (
            <Hint detail={GLOBAL_ONLY_DETAIL}>
              <Badge variant="outline" className="text-muted-foreground">{GLOBAL_ONLY}</Badge>
            </Hint>
          )}
          {locked && (
            <Badge variant="outline" data-testid="settings-locked">
              <LockIcon aria-hidden />
              {lockedBy(locked)}
            </Badge>
          )}
        </div>
        {field.description && <Description text={field.description} />}
        {compact && (
          <div className="flex items-center gap-1 max-@lg/field:mt-1 @lg/field:col-start-2 @lg/field:row-start-1 @lg/field:justify-end">
            {control}
            {reset ?? <span aria-hidden className="size-7 shrink-0 max-@lg/field:hidden pointer-coarse:size-11" />}
            {copy}
          </div>
        )}
      </div>
      {!compact && (
        <div className="flex items-start gap-1">
          <div className="min-w-0 flex-1">{control}</div>
          {reset}
          {copy}
        </div>
      )}
      {problem && <p role="alert" className="text-xs text-destructive" data-testid="settings-problem">{problem}</p>}
      {projectSets && (
        <p className="flex flex-wrap items-center gap-1.5 text-xs" data-testid="settings-project-value">
          <Badge variant="outline">{PROJECT}</Badge>
          <code className="break-all">{storedText(projectSets)}</code>
        </p>
      )}
      {override && <p className={NOTE} data-testid="settings-override">{override}</p>}
      {ignored && <p className={NOTE} data-testid="settings-ignored">{ignored}</p>}
      {uncopyable && <p className="text-xs text-muted-foreground" data-testid="settings-uncopyable">{USES_REFERENCE}</p>}
    </div>
  )
}

interface ValueControlProps {
  id: string
  /** The key's name, which names a control made of several. */
  labelId: string
  field: SettingField
  input: DraftInput
  invalid: boolean
  disabled: boolean
  set: (input: DraftInput) => void
}

function ValueControl({ id, labelId, field, input, invalid, disabled, set }: ValueControlProps) {
  switch (field.kind) {
    case "bool":
      return <Switch id={id} checked={input === true} disabled={disabled} onCheckedChange={set} />
    case "integer":
    case "float":
      return (
        <Input id={id} type="number" inputMode={field.kind === "integer" ? "numeric" : "decimal"} step={field.kind === "integer" ? 1 : "any"} min={field.min ?? undefined} max={field.max ?? undefined}
          aria-invalid={invalid} disabled={disabled} value={String(input)} onChange={(event) => set(event.target.value)} className="w-32 pointer-coarse:min-h-11" />
      )
    case "choice":
      return segmented(field) ? (
        <ToggleGroup id={id} aria-labelledby={labelId} type="single" variant="outline" size="sm" spacing={0} disabled={disabled} value={String(input)} onValueChange={(chosen) => { if (chosen) set(chosen) }} aria-invalid={invalid} className="isolate flex-wrap">
          {field.choices.map((choice) => <ToggleGroupItem key={choice} value={choice} className="px-3 text-muted-foreground data-[state=on]:bg-primary data-[state=on]:text-primary-foreground pointer-coarse:min-h-11">{choice}</ToggleGroupItem>)}
        </ToggleGroup>
      ) : (
        <Select value={String(input)} disabled={disabled} onValueChange={set}>
          <SelectTrigger id={id} size="sm" aria-invalid={invalid} className="min-w-48 pointer-coarse:min-h-11">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {field.choices.map((choice) => <SelectItem key={choice} value={choice}>{choice}</SelectItem>)}
          </SelectContent>
        </Select>
      )
    case "list":
      return <ListControl id={id} labelId={labelId} field={field} items={Array.isArray(input) ? input : []} disabled={disabled} set={set} />
    case "text":
      return <Input id={id} aria-invalid={invalid} disabled={disabled} value={String(input)} onChange={(event) => set(event.target.value)} className="max-w-md" />
  }
}

/** A list: a box for each choice when the key names its choices, else its items with a way to add and remove one. */
function ListControl({ id, labelId, field, items, disabled, set }: { id: string; labelId: string; field: SettingField; items: string[]; disabled: boolean; set: (items: string[]) => void }) {
  const [adding, setAdding] = useState("")
  if (field.choices.length > 0) {
    return (
      <div id={id} role="group" aria-labelledby={labelId} className="grid grid-cols-[repeat(auto-fill,minmax(9rem,1fr))] gap-x-4 gap-y-1">
        {field.choices.map((choice) => (
          <label key={choice} className="flex min-h-8 items-center gap-2 text-sm pointer-coarse:min-h-11">
            <Checkbox
              checked={items.includes(choice)}
              disabled={disabled}
              onCheckedChange={(checked) => set(checked === true ? field.choices.filter((listed) => listed === choice || items.includes(listed)) : items.filter((item) => item !== choice))}
            />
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
    <div className="flex max-w-md flex-col gap-1.5">
      {items.map((item, index) => (
        <div key={index} className="flex items-center gap-1.5">
          <Input aria-label={`Item ${index + 1}`} disabled={disabled} value={item} onChange={(event) => set(items.map((listed, at) => (at === index ? event.target.value : listed)))} />
          <Button size="icon-sm" variant="ghost" aria-label={`Remove item ${index + 1}`} disabled={disabled} className="pointer-coarse:size-11" onClick={() => set(items.filter((_, at) => at !== index))}>
            <XIcon />
          </Button>
        </div>
      ))}
      <div className="flex items-center gap-1.5">
        <Input id={id} placeholder="Add an item" disabled={disabled} value={adding} onChange={(event) => setAdding(event.target.value)} onKeyDown={(event) => { if (event.key === "Enter") add() }} />
        <Button size="icon-sm" variant="outline" aria-label="Add item" disabled={disabled} className="pointer-coarse:size-11" onClick={add}>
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
      <div className="flex max-w-md items-center gap-1.5">
        <Input id={id} type="password" autoComplete="off" autoFocus placeholder="New value, or {env:NAME}" value={String(draft.input)} onChange={(event) => edit({ op: "set", input: event.target.value })} data-testid="settings-secret-input" />
        <Button size="sm" variant="ghost" onClick={() => edit(null)}>Cancel</Button>
      </div>
    )
  }
  return (
    <div className="flex flex-wrap items-center gap-2">
      <code id={id} className="rounded-md bg-muted px-2 py-1 text-sm" data-testid="settings-secret-state">{draft?.op === "unset" ? RESETS_ON_SAVE : secretState(envelope)}</code>
      <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => edit({ op: "set", input: "" })} data-testid="settings-secret-replace">{REPLACE}</Button>
      {stored && draft === undefined && <Button size="sm" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => edit({ op: "unset" })} data-testid="settings-secret-clear">{CLEAR}</Button>}
      {draft?.op === "unset" && <Button size="sm" variant="ghost" onClick={() => edit(null)}>{UNDO}</Button>}
    </div>
  )
}
