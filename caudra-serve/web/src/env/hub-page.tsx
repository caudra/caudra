import { useId, useState, type FormEvent } from "react"
import { useRouter } from "@tanstack/react-router"
import { PencilIcon, PlusIcon, Trash2Icon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { RefreshButton } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Field, MaskedValue, Section } from "#web/env/env-sections"
import { NodeEnvBody } from "#web/env/node-env-page"
import { PageHeader } from "#web/fleet/layout"
import { ManageNodes, ResourceActions, useNodeLabel } from "#web/hub-provider-accounts/providers-page"
import { lentKindSchema, type HubEntry, type HubName, type LentKind } from "@/env/api"
import {
  ACTIONS_FOR,
  ADD_ENTRY,
  CANCEL,
  DELETE,
  deleteEntryDetail,
  deleteEntryTitle,
  EDIT,
  EDIT_ENTRY,
  ENV_TITLE,
  entryCount,
  FROM_CONFIG,
  HUB_ENV_DETAIL,
  inUseOnHub,
  KIND,
  KIND_LABELS,
  LABEL,
  LABEL_REQUIRED,
  LENDABLE_DETAIL,
  LENDABLE_SECTION,
  NAME,
  nameProblem,
  NO_ENTRIES,
  PASS_UNLENDABLE,
  SAVE,
  SAVING,
  SECRET_VALUE_HINT,
  USE_ON_HUB,
  VALUE,
  VALUE_HINT,
  VALUE_REQUIRED,
  variableRefused,
} from "@/env/text"
import { entryGroups, inUse, siblingsOf, usesByDefault, useHubEnv, type HubEnv } from "@/headless/use-hub-env"
import { useNodeEnv } from "@/headless/use-node-env"
import { SELF_NODE } from "@/lib/node"
import { usedBy } from "@/hub-provider-accounts/text"

const CHANGE_VALUE = "Change the value"
const EMPTY_VARIABLE_HINT = `${VALUE_HINT} Leave it empty to set an empty value.`

/** Adds an entry, or changes one's name, label or value. A value is never filled in, and an edit sends one only once
 * the user chose to change it. A variable's new value may be empty. */
function EntryDialog({ hub, editing, onClose }: { hub: HubEnv; editing: HubEntry | null; onClose: () => void }) {
  const id = useId()
  const [label, setLabel] = useState(editing?.label ?? "")
  const [name, setName] = useState(editing?.name ?? "")
  const [kind, setKind] = useState<LentKind>(editing?.kind ?? "variable")
  const [changesValue, setChangesValue] = useState(editing === null)
  const [value, setValue] = useState(editing?.reference ?? "")
  const [useHere, setUseHere] = useState<boolean | null>(null)
  const [checked, setChecked] = useState(false)
  const [refusal, setRefusal] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const typed = name.trim()
  const current = inUse(hub.reply?.names.find((group) => group.name === typed))
  const usedHere = useHere ?? usesByDefault(hub.reply, typed)
  const secret = kind === "secret"
  const problems = {
    label: label.trim() === "" ? LABEL_REQUIRED : null,
    name: nameProblem(typed),
    value: changesValue && value === "" && (editing === null || secret) ? VALUE_REQUIRED : null,
  }
  const shown = (problem: string | null) => (checked ? problem : null)
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setChecked(true)
    if (Object.values(problems).some((problem) => problem !== null)) return
    setSaving(true)
    const outcome = editing === null
      ? await hub.create({ name: typed, label: label.trim(), kind, value, use_on_hub: usedHere })
      : await hub.change(editing, {
          ...(typed === editing.name ? {} : { name: typed }),
          ...(label.trim() === editing.label ? {} : { label: label.trim() }),
          ...(changesValue ? { value } : {}),
        })
    setSaving(false)
    if (!outcome.done) return setRefusal(outcome.message)
    setValue("")
    onClose()
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose() }}>
      <DialogContent className="sm:max-w-md" data-testid="hub-env-form">
        <form className="contents" onSubmit={(event) => void submit(event)} noValidate>
          <DialogHeader>
            <DialogTitle>{editing ? EDIT_ENTRY : ADD_ENTRY}</DialogTitle>
            <DialogDescription>{LENDABLE_DETAIL}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <Field id={`${id}-label`} label={LABEL} problem={shown(problems.label)}>
              <Input id={`${id}-label`} autoComplete="off" value={label} onChange={(event) => setLabel(event.target.value)} aria-invalid={shown(problems.label) !== null} className="pointer-coarse:min-h-11" data-testid="hub-env-label" />
            </Field>
            <Field id={`${id}-name`} label={NAME} problem={shown(problems.name)}>
              <Input id={`${id}-name`} autoComplete="off" spellCheck={false} autoCapitalize="none" value={name} onChange={(event) => setName(event.target.value)} aria-invalid={shown(problems.name) !== null} className="font-mono pointer-coarse:min-h-11" data-testid="hub-env-name" />
            </Field>
            {editing === null && (
              <div className="flex flex-col gap-1 text-sm">
                <span id={`${id}-kind`} className="font-medium">{KIND}</span>
                <Select value={kind} onValueChange={(next) => setKind(lentKindSchema.parse(next))}>
                  <SelectTrigger aria-labelledby={`${id}-kind`} className="pointer-coarse:min-h-11" data-testid="hub-env-kind"><SelectValue /></SelectTrigger>
                  <SelectContent>
                    {lentKindSchema.options.map((option) => <SelectItem key={option} value={option}>{KIND_LABELS[option]}</SelectItem>)}
                  </SelectContent>
                </Select>
              </div>
            )}
            {editing !== null && (
              <div className="flex items-center gap-3">
                <Checkbox id={`${id}-change-value`} checked={changesValue} onCheckedChange={(next) => setChangesValue(next === true)} data-testid="hub-env-change-value" />
                <Label htmlFor={`${id}-change-value`}>{CHANGE_VALUE}</Label>
              </div>
            )}
            {changesValue && (
              <Field id={`${id}-value`} label={VALUE} hint={secret ? SECRET_VALUE_HINT : editing ? EMPTY_VARIABLE_HINT : VALUE_HINT} problem={shown(problems.value)}>
                <Input id={`${id}-value`} type={secret ? "password" : "text"} autoComplete={secret ? "new-password" : "off"} spellCheck={false} autoCapitalize="none" value={value} onChange={(event) => setValue(event.target.value)} aria-invalid={shown(problems.value) !== null} className="font-mono pointer-coarse:min-h-11" data-testid="hub-env-value" />
              </Field>
            )}
            {editing === null && (
              <div className="flex flex-col gap-1">
                <div className="flex items-center gap-3">
                  <Checkbox id={`${id}-hub`} checked={usedHere} onCheckedChange={(next) => setUseHere(next === true)} data-testid="hub-env-use-here" />
                  <Label htmlFor={`${id}-hub`}>{USE_ON_HUB}</Label>
                </div>
                {current && <p className="text-xs text-muted-foreground" data-testid="hub-env-in-use">{inUseOnHub(current.label)}</p>}
              </div>
            )}
            {refusal && <Notice tone="danger" role="alert" data-testid="hub-env-failed">{refusal}</Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose} className="pointer-coarse:min-h-11">{CANCEL}</Button>
            <Button type="submit" disabled={saving} className="pointer-coarse:min-h-11" data-testid="hub-env-save">{saving ? SAVING : SAVE}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

/** Brings the hub's own variable `name` into view, where a lendable entry made from it changes. */
function showOwnVariable(name: string) {
  const section = document.getElementById("env-variables")
  section?.scrollIntoView({ block: "start" })
  const target = section?.querySelector<HTMLElement>(`[data-name="${name}"] button`) ?? section?.querySelector<HTMLElement>("button")
  target?.focus()
}

function EntryRow({ hub, group, entry, label, onEdit }: { hub: HubEnv; group: HubName; entry: HubEntry; label: (node: string) => string; onEdit?: () => void }) {
  const [deleting, setDeleting] = useState(false)
  return (
    <li id={`entry-${entry.id}`} className="flex scroll-mt-16 flex-col gap-1 py-2.5" data-testid="hub-env-entry" data-entry={entry.id} data-name={entry.name}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <span className="min-w-0 font-medium break-words" data-testid="hub-env-entry-label">{entry.label}</span>
        <StatusPill size="sm" label={KIND_LABELS[entry.kind]} />
        {entry.config_backed && <StatusPill size="sm" label={FROM_CONFIG} data-testid="hub-env-config" />}
        {entry.reference !== undefined
          ? <span className="font-mono text-xs break-all text-muted-foreground">{entry.reference}</span>
          : <MaskedValue reveal={entry.kind === "variable" ? () => hub.reveal(entry) : null} testId="hub-env-value-shown" />}
        <ResourceActions>
          {onEdit && <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={onEdit} data-testid="hub-env-edit"><PencilIcon />{EDIT}</Button>}
          <ManageNodes
            resource={{ kind: "variable", id: entry.id }}
            name={entry.label}
            lendable
            hub={hub.hubSide(group, entry)}
            siblings={siblingsOf(group, entry)}
            onChanged={() => void hub.reload()}
            onOpened={() => undefined}
          />
          {!entry.config_backed && <RowMenu label={ACTIONS_FOR(entry.label)} testId="hub-env-menu" actions={[
            { label: DELETE, icon: Trash2Icon, destructive: true, movesFocus: true, onSelect: () => setDeleting(true), testId: "hub-env-delete" },
          ]} />}
        </ResourceActions>
      </div>
      <p className="text-xs text-muted-foreground" data-testid={entry.used_on_hub ? "hub-env-used" : "hub-env-held"}>{usedBy(entry.used_on_hub, entry.holders.map(label))}</p>
      {entry.refusals.map((refusal) => (
        <p key={refusal.node} className="text-xs text-destructive">{`${label(refusal.node)}: ${variableRefused(refusal.code)}`}</p>
      ))}
      <ConfirmAction
        open={deleting}
        onOpenChange={setDeleting}
        title={deleteEntryTitle(entry.label)}
        detail={deleteEntryDetail(entry.holders.length)}
        confirm={DELETE}
        onConfirm={() => void hub.remove(entry)}
        testId="hub-env-delete-confirm"
      />
    </li>
  )
}

function LendableEntries({ hub, canEditConfig }: { hub: HubEnv; canEditConfig: boolean }) {
  const label = useNodeLabel()
  const router = useRouter()
  const [editing, setEditing] = useState<HubEntry | null | undefined>(undefined)
  const groups = hub.reply === null ? [] : entryGroups(hub.reply)
  return (
    <Section
      title={LENDABLE_SECTION}
      detail={LENDABLE_DETAIL}
      testId="hub-env-entries"
      actions={
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={hub.reply === null} onClick={() => setEditing(null)} data-testid="hub-env-add">
          <PlusIcon />{ADD_ENTRY}
        </Button>
      }
    >
      {hub.reply !== null && groups.length === 0 && <p className="text-sm text-muted-foreground" data-testid="hub-env-empty">{NO_ENTRIES}</p>}
      {groups.map((group) => (
        <div key={group.name} className="flex flex-col" data-testid="hub-env-group" data-name={group.name}>
          <Sticky className="-mx-4 flex items-baseline gap-2 bg-background px-4 py-1">
            <h3 className="font-mono text-sm font-medium">{group.name}</h3>
            <span className="text-xs text-muted-foreground">{entryCount(group.entries.length)}</span>
          </Sticky>
          <ul className="flex flex-col divide-y">
            {group.entries.map((entry) => {
              const showOwn = () => (entry.kind === "secret" ? void router.navigate({ to: "/hub/secrets" }) : showOwnVariable(entry.name))
              const editConfig = canEditConfig ? showOwn : undefined
              return <EntryRow key={entry.id} hub={hub} group={group} entry={entry} label={label} onEdit={entry.config_backed ? editConfig : () => setEditing(entry)} />
            })}
          </ul>
        </div>
      ))}
      {(hub.reply?.pass ?? []).map((row) => (
        <p key={row.pattern} className="text-xs text-muted-foreground" data-testid="hub-env-pass">
          <span className="font-mono">{row.pattern}</span>: {PASS_UNLENDABLE}
        </p>
      ))}
      {editing !== undefined && <EntryDialog key={editing?.id ?? ""} hub={hub} editing={editing} onClose={() => setEditing(undefined)} />}
    </Section>
  )
}

/** The hub's own environment, then the entries it lends, each with the nodes that hold it. A change to either reads
 * the other again, as the hub's choice of entry decides what its own config's names do. */
export function HubEnvPage() {
  const hub = useHubEnv(() => env.reread())
  const env = useNodeEnv(SELF_NODE, () => void hub.reload())
  return (
    <>
      <PageHeader
        title={ENV_TITLE}
        topic="hub-env"
        description={HUB_ENV_DETAIL}
        actions={<RefreshButton refresh={() => { void hub.reload(); env.reread() }} busy={env.busy || env.view.state === "loading"} testId="hub-env-refresh" />}
      />
      {hub.notice && <p role="status" className="text-sm text-muted-foreground" data-testid="hub-env-notice">{hub.notice}</p>}
      {hub.failure && <Notice tone="danger" role="alert" data-testid="hub-env-failed-page">{hub.failure}</Notice>}
      <div className="flex flex-col gap-6">
        <NodeEnvBody env={env} node={SELF_NODE} />
        <LendableEntries hub={hub} canEditConfig={env.canWrite} />
      </div>
    </>
  )
}
