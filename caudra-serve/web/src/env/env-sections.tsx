import { useId, useState, type ComponentProps, type FormEvent, type ReactNode } from "react"
import { Link } from "@tanstack/react-router"
import { PlusIcon, SearchIcon, XIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Sticky, StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Switch } from "#web/components/ui/switch"
import { useNow } from "#web/lib/countdown"
import { ItemPlace, useHeld, useItemMenu, useNewHome } from "#web/spaces/page-scope"
import { LoadFailed } from "#web/spaces/parts"
import type { EnvReply, HostRow, LentRow, LentStatus, SecretScope, SetRow } from "@/env/api"
import {
  ACTIONS_FOR,
  ADD_PATTERN,
  ADD_SECRET,
  ADD_VARIABLE,
  ALL_SESSIONS,
  DELETE,
  DELETE_SECRET_DETAIL,
  DELETE_VARIABLE_DETAIL,
  EDIT,
  EDIT_VARIABLE,
  ENV_UNSUPPORTED,
  EXPIRED,
  FILTER_HOST,
  FOREIGN_ENTRY,
  FORWARDED_DETAIL,
  FORWARDED_SECTION,
  HIDE,
  HOST_GROUPS,
  KIND_LABELS,
  LEND_ONLY,
  LENT_DETAIL,
  LENT_SECTION,
  LOADING_ENV,
  MASKED,
  MOVE,
  NAME,
  NO_HOST,
  NO_LENT,
  NO_SECRETS,
  NO_VARIABLES,
  PATTERN,
  PATTERN_HINT,
  READ_ONLY,
  REMOVE_PATTERN,
  RENEW,
  REPLACE,
  REPLACE_SECRET,
  REVEAL,
  SAVE,
  SAVING,
  SECRETS_DETAIL,
  SECRETS_SECTION,
  SECRET_SPACE_HINT,
  SECRET_VALUE_HINT,
  SOURCE_LABELS,
  STATUS_LABELS,
  VALUE,
  VALUE_HINT,
  VALUE_REQUIRED,
  VARIABLES_DETAIL,
  VARIABLES_SECTION,
  VIEW_ON_HUB,
  deleteSecretTitle,
  deleteVariableTitle,
  forwardLabel,
  forwardingDetail,
  hubUseText,
  inSpace,
  lentStatusText,
  nameProblem,
  passMatches,
  patternProblem,
  sessionScope,
  timeLeft,
} from "@/env/text"
import { hostGroup, hostGroups, switchable, type NodeEnv } from "@/headless/use-node-env"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { GENERAL, type SpaceId } from "@/spaces/api"
import { divided, spaceOf } from "@/spaces/model"
import { scopedName } from "@/spaces/names"
import { sharingSpace } from "@/spaces/place"
import { sessionSpace } from "@/spaces/scope"
import { spaceLabel } from "@/spaces/text"
import { useApp, type AppState } from "@/store"

const STATUS_TONES: Record<LentStatus["state"], PillTone> = { active: "ok", overridden: "warn", unavailable: "muted", refused: "error" }
const ROW = "flex flex-wrap items-center gap-x-3 gap-y-1 py-2.5"
const NAME_TEXT = "font-mono text-sm break-all"

/** One section of the page, its title sticking while its rows scroll under it. */
export function Section({ title, detail, actions, testId, children, ...props }: { title: string; detail?: string; actions?: ReactNode; testId: string; children: ReactNode } & ComponentProps<"section">) {
  return (
    <section id={testId} aria-label={title} className="flex scroll-mt-4 flex-col gap-1 outline-none" data-testid={testId} {...props}>
      <StickyStack header={<><h2 className="flex-1 font-medium">{title}</h2>{actions}</>} className="-mx-4 flex flex-wrap items-center gap-2 px-4 py-1.5">
        {detail && <p className="text-xs text-muted-foreground">{detail}</p>}
        {children}
      </StickyStack>
    </section>
  )
}

export function Field({ id, label, hideLabel = false, hint, problem, children }: { id: string; label: string; hideLabel?: boolean; hint?: string; problem: string | null; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1 text-sm">
      <label htmlFor={id} className={hideLabel ? "sr-only" : "font-medium"}>{label}</label>
      {children}
      {(problem ?? hint) && <span id={`${id}-hint`} className={problem === null ? "text-xs text-muted-foreground" : "text-xs text-destructive"}>{problem ?? hint}</span>}
    </div>
  )
}

/** A value kept back until revealed, which only a literal offers. The revealed value lives in this row alone. */
export function MaskedValue({ reveal, testId }: { reveal: (() => Promise<string | null>) | null; testId: string }) {
  const [shown, setShown] = useState<string | null>(null)
  return (
    <span className="flex min-w-0 items-center gap-2">
      <span className="font-mono text-xs break-all text-muted-foreground" data-testid={testId}>{shown ?? MASKED}</span>
      {reveal && (
        <Button size="sm" variant="ghost" className="h-7 pointer-coarse:min-h-11" onClick={() => (shown === null ? void reveal().then(setShown) : setShown(null))} data-testid={`${testId}-reveal`}>
          {shown === null ? REVEAL : HIDE}
        </Button>
      )}
    </span>
  )
}

/** The variables the hub lends this node, read-only, each with how it fares and a way to its entry on the hub. */
function LentSection({ rows }: { rows: readonly LentRow[] }) {
  return (
    <Section title={LENT_SECTION} detail={LENT_DETAIL} testId="env-lent">
      {rows.length === 0 ? <p className="text-sm text-muted-foreground">{NO_LENT}</p> : (
        <ul className="flex flex-col divide-y">
          {rows.map((row) => (
            <li key={row.id} className={ROW} data-testid="env-lent-row" data-name={row.name} data-entry={row.id} data-state={row.status.state}>
              <span className={NAME_TEXT}>{row.name}</span>
              <span className="text-sm">{row.label}</span>
              <StatusPill size="sm" label={KIND_LABELS[row.kind]} />
              <StatusPill size="sm" tone={STATUS_TONES[row.status.state]} label={STATUS_LABELS[row.status.state]} data-testid="env-lent-status" />
              {row.status.state !== "active" && <span className="text-xs text-muted-foreground" data-testid="env-lent-detail">{lentStatusText(row.status)}</span>}
              <Link to="/hub/env" hash={`entry-${row.id}`} className="ml-auto text-xs text-primary underline-offset-2 hover:underline">{VIEW_ON_HUB}</Link>
            </li>
          ))}
        </ul>
      )}
    </Section>
  )
}

/** Adds a variable, or gives one a new value or name. A literal's old value is never filled in. */
function VariableDialog({ env, editing, open, onOpenChange }: { env: NodeEnv; editing: SetRow | null; open: boolean; onOpenChange: (open: boolean) => void }) {
  const id = useId()
  const [name, setName] = useState(editing?.name ?? "")
  const [value, setValue] = useState(editing?.value.kind === "reference" ? editing.value.reference : "")
  const [checked, setChecked] = useState(false)
  const [refusal, setRefusal] = useState<string | null>(null)
  const problems = { name: nameProblem(name.trim()), value: value === "" ? VALUE_REQUIRED : null }
  const shown = (problem: string | null) => (checked ? problem : null)
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setChecked(true)
    if (problems.name !== null || problems.value !== null) return
    const outcome = await env.saveVariable(name.trim(), value, editing?.name)
    if (outcome.done) onOpenChange(false)
    else setRefusal(outcome.message)
  }
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md" data-testid="env-variable-form">
        <form className="contents" onSubmit={(event) => void submit(event)} noValidate>
          <DialogHeader>
            <DialogTitle>{editing ? EDIT_VARIABLE : ADD_VARIABLE}</DialogTitle>
            <DialogDescription>{VARIABLES_DETAIL}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <Field id={`${id}-name`} label={NAME} problem={shown(problems.name)}>
              <Input id={`${id}-name`} autoComplete="off" spellCheck={false} autoCapitalize="none" value={name} onChange={(event) => setName(event.target.value)} aria-invalid={shown(problems.name) !== null} className="font-mono pointer-coarse:min-h-11" data-testid="env-variable-name" />
            </Field>
            <Field id={`${id}-value`} label={VALUE} hint={VALUE_HINT} problem={shown(problems.value)}>
              <Input id={`${id}-value`} autoComplete="off" spellCheck={false} autoCapitalize="none" value={value} onChange={(event) => setValue(event.target.value)} aria-invalid={shown(problems.value) !== null} className="font-mono pointer-coarse:min-h-11" data-testid="env-variable-value" />
            </Field>
            {refusal && <Notice tone="danger" role="alert" data-testid="env-variable-failed">{refusal}</Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="submit" disabled={env.busy} className="pointer-coarse:min-h-11" data-testid="env-variable-save">{env.busy ? SAVING : SAVE}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

/** What a hub's config entry yields to: another entry, or none, on the hub's own shell commands. */
function HubUsePill({ hub }: { hub: SetRow["hub"] }) {
  if (!hub) return null
  return <StatusPill size="sm" tone="warn" label={LEND_ONLY} title={hubUseText(hub)} data-testid="env-lend-only" />
}

function VariablesSection({ env, rows }: { env: NodeEnv; rows: readonly SetRow[] }) {
  const [editing, setEditing] = useState<SetRow | null | undefined>(undefined)
  const [deleting, setDeleting] = useState<string | null>(null)
  const actions = (row: SetRow): RowAction[] => [
    { label: EDIT, onSelect: () => setEditing(row), movesFocus: true, testId: "env-variable-edit" },
    { label: DELETE, onSelect: () => setDeleting(row.name), destructive: true, movesFocus: true, testId: "env-variable-delete" },
  ]
  return (
    <Section
      title={VARIABLES_SECTION}
      detail={VARIABLES_DETAIL}
      testId="env-variables"
      actions={env.canWrite && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setEditing(null)} data-testid="env-variable-add">
          <PlusIcon />{ADD_VARIABLE}
        </Button>
      )}
    >
      {rows.length === 0 ? <p className="text-sm text-muted-foreground">{NO_VARIABLES}</p> : (
        <ul className="flex flex-col divide-y">
          {rows.map((row) => (
            <li key={row.name} className={ROW} data-testid="env-variable" data-name={row.name}>
              <span className={NAME_TEXT}>{row.name}</span>
              {row.value.kind === "reference"
                ? <span className="font-mono text-xs break-all text-muted-foreground" data-testid="env-variable-reference">{row.value.reference}</span>
                : <MaskedValue reveal={env.canReveal && row.value.kind === "literal" ? () => env.reveal(row.name) : null} testId="env-variable-value-shown" />}
              <HubUsePill hub={row.hub} />
              {env.canWrite && <span className="ml-auto"><RowMenu label={ACTIONS_FOR(row.name)} actions={actions(row)} testId="env-variable-menu" /></span>}
            </li>
          ))}
        </ul>
      )}
      {editing !== undefined && <VariableDialog key={editing?.name ?? ""} env={env} editing={editing} open onOpenChange={(open) => { if (!open) setEditing(undefined) }} />}
      <ConfirmAction
        open={deleting !== null}
        onOpenChange={(open) => { if (!open) setDeleting(null) }}
        title={deleteVariableTitle(deleting ?? "")}
        detail={DELETE_VARIABLE_DETAIL}
        confirm={DELETE}
        onConfirm={() => { if (deleting !== null) void env.deleteVariable(deleting) }}
        testId="env-variable-delete-confirm"
      />
    </Section>
  )
}

/** A secret the dialog saves: a new one for every session, or a new value for one listed. */
interface SecretTarget {
  name: string
  scope: SecretScope
  /** The space whose sessions alone get it, where the list names one. */
  space: string | null
}

/** Saves a secret's value, which lives in this dialog's field until it closes and goes nowhere else. When a variable
 * of the name is set, the node asks first, and Replace sends it again with consent. A node with spaces of its own takes a
 * new one in its General. */
function SecretDialog({ env, node, target, onClose }: { env: NodeEnv; node: NodeId; target: SecretTarget | null; onClose: () => void }) {
  const id = useId()
  const home = useNewHome({ hint: SECRET_SPACE_HINT, node })
  const scope = target?.scope ?? (home.space === undefined ? "remembered" : { space: home.space })
  const [name, setName] = useState(target?.name ?? "")
  const [value, setValue] = useState("")
  const [checked, setChecked] = useState(false)
  const [refusal, setRefusal] = useState<string | null>(null)
  const [foreign, setForeign] = useState(false)
  const problems = { name: nameProblem(name.trim()), value: value === "" ? VALUE_REQUIRED : null }
  const shown = (problem: string | null) => (checked ? problem : null)
  const save = async (replace: boolean) => {
    setChecked(true)
    if (problems.name !== null || problems.value !== null) return
    const outcome = await env.saveSecret(name.trim(), value, scope, replace)
    if (outcome.done) {
      setValue("")
      onClose()
      return
    }
    setForeign(outcome.foreign)
    setRefusal(outcome.foreign ? null : outcome.message)
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose() }}>
      <DialogContent className="sm:max-w-md" data-testid="env-secret-form">
        <form className="contents" onSubmit={(event) => { event.preventDefault(); void save(false) }} noValidate>
          <DialogHeader>
            <DialogTitle>{target ? inSpace(REPLACE_SECRET, target.space) : home.title(ADD_SECRET)}</DialogTitle>
            <DialogDescription>{SECRETS_DETAIL}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <Field id={`${id}-name`} label={NAME} problem={shown(problems.name)}>
              <Input id={`${id}-name`} autoComplete="off" spellCheck={false} autoCapitalize="none" readOnly={target !== null} value={name} onChange={(event) => setName(event.target.value)} aria-invalid={shown(problems.name) !== null} className="font-mono pointer-coarse:min-h-11" data-testid="env-secret-name" />
            </Field>
            {target === null && home.field}
            <Field id={`${id}-value`} label={VALUE} hint={SECRET_VALUE_HINT} problem={shown(problems.value)}>
              <Input id={`${id}-value`} type="password" autoComplete="new-password" spellCheck={false} value={value} onChange={(event) => setValue(event.target.value)} aria-invalid={shown(problems.value) !== null} className="pointer-coarse:min-h-11" data-testid="env-secret-value" />
            </Field>
            {foreign && (
              <Notice tone="warning" role="alert" data-testid="env-secret-foreign" action={<Button size="sm" variant="outline" type="button" onClick={() => void save(true)} data-testid="env-secret-replace">{REPLACE}</Button>}>
                {FOREIGN_ENTRY}
              </Notice>
            )}
            {refusal && <Notice tone="danger" role="alert" data-testid="env-secret-failed">{refusal}</Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="submit" disabled={env.busy || home.gone} className="pointer-coarse:min-h-11" data-testid="env-secret-save">{env.busy ? SAVING : SAVE}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

export interface SecretRow {
  name: string
  scope: SecretScope
  /** A space other than General, whose sessions get the secret. */
  space?: { id: SpaceId; path: string }
  session?: { id: string; title?: string | null; expiresAtMs: number; expired: boolean }
  hub?: SetRow["hub"]
}

/** Says whose sessions get a saved secret: all of them, or those of `space` where it names one. */
function SavedFor({ space }: { space: string | null }) {
  return <StatusPill size="sm" label={inSpace(ALL_SESSIONS, space)} className={space === null ? undefined : "h-auto max-w-full whitespace-normal wrap-anywhere"} data-testid="env-secret-scope" />
}

/** The ID a saved secret has among the things of the spaces. */
export const secretItem = ({ name, space }: SecretRow) => scopedName(space?.id ?? GENERAL, name)

/** The space of each session that has a secret among `rows`, null where the page does not know it. */
export function useSessionHomes(rows: readonly SecretRow[]): Record<string, SpaceId | null> {
  const homeOf = ({ statuses, known }: AppState, id: string) => (statuses[id] || known[id] ? sessionSpace({ statuses }, { id, space: known[id]?.space }) : null)
  return useApp(useShallow((state) => Object.fromEntries(rows.flatMap(({ session }) => (session ? [[session.id, homeOf(state, session.id)]] : [])))))
}

/** The secrets of `node`. Those of the hub are among the things of its spaces, so the page of a space lists only its own
 * and those of its sessions. */
export function SecretsSection({ env, node, rows: saved }: { env: NodeEnv; node: NodeId; rows: readonly SecretRow[] }) {
  const now = useNow()
  const held = useHeld()
  const menu = useItemMenu()
  const isHubs = node === SELF_NODE
  const homes = useSessionHomes(saved)
  const rows = [
    ...held.pick("secret", saved.filter(({ session }) => session === undefined), secretItem),
    ...saved.filter(({ session }) => session !== undefined && (held.space === null || homes[session.id] === held.space.id)),
  ]
  const [target, setTarget] = useState<SecretTarget | null | undefined>(undefined)
  const [deleting, setDeleting] = useState<SecretRow | null>(null)
  const [moving, setMoving] = useState<SecretRow | null>(null)
  const sharing = useApp(useShallow((state) => Object.fromEntries(rows.flatMap(({ session }) => (session ? [[session.id, sharingSpace(state, session.id)]] : [])))))
  const moveLabel = (session: string) => inSpace(MOVE, sharing[session] ?? null)
  const spaces = useApp((state) => state.spaces)
  /** The space whose sessions get a saved secret, once there is one besides General. */
  const savedIn = ({ session, space }: SecretRow) => (session ? null : (spaces !== null && divided(spaces) && spaceLabel(spaces, space?.id ?? GENERAL)) || space?.path || null)
  const move = async (row: SecretRow, replace: boolean) => {
    if (!row.session) return
    const outcome = await env.moveSecret(row.name, row.session.id, replace, sharing[row.session.id] ?? null)
    setMoving(!outcome.done && outcome.foreign ? row : null)
  }
  const sessionActions = (row: SecretRow, session: NonNullable<SecretRow["session"]>): RowAction[] => [
    { label: RENEW, onSelect: () => void env.renewSecret(row.name, session.id), testId: "env-secret-renew" },
    ...(session.expired ? [] : [{ label: moveLabel(session.id), onSelect: () => void move(row, false), testId: "env-secret-move" }]),
  ]
  const inSpaces = (row: SecretRow) => (isHubs ? menu.actions("secret", secretItem(row)) : [])
  const actions = (row: SecretRow): RowAction[] => row.session === undefined && held.sharedIn("secret", secretItem(row)) ? inSpaces(row) : [
    { label: REPLACE, onSelect: () => setTarget({ name: row.name, scope: row.scope, space: savedIn(row) }), movesFocus: true, testId: "env-secret-replace-open" },
    ...(row.session ? sessionActions(row, row.session) : inSpaces(row)),
    { label: DELETE, onSelect: () => setDeleting(row), destructive: true, movesFocus: true, testId: "env-secret-delete" },
  ]
  const place = (row: SecretRow) => {
    const isPlaced = isHubs && held.view !== null && spaceOf(held.view, row.space?.id ?? GENERAL) !== undefined
    return isPlaced ? <ItemPlace kind="secret" id={secretItem(row)} /> : <SavedFor space={savedIn(row)} />
  }
  return (
    <Section
      title={SECRETS_SECTION}
      detail={SECRETS_DETAIL}
      testId="env-secrets"
      tabIndex={-1}
      onFocus={menu.keepFocus}
      actions={env.canWrite && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setTarget(null)} data-testid="env-secret-add">
          <PlusIcon />{ADD_SECRET}
        </Button>
      )}
    >
      {rows.length === 0 ? <p className="text-sm text-muted-foreground">{NO_SECRETS}</p> : (
        <ul className="flex flex-col divide-y">
          {rows.map((row) => (
            <li key={`${(row.session ?? row.space)?.id ?? ""}:${row.name}`} className="flex items-center gap-x-3 py-2.5" data-testid="env-secret" data-name={row.name} data-session={row.session?.id}>
              <span className="flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-1">
                <span className={NAME_TEXT}>{row.name}</span>
                {row.session
                  ? node === SELF_NODE
                    ? <Link to="/sessions/$sessionId" params={{ sessionId: row.session.id }} className="text-xs text-primary underline-offset-2 hover:underline" data-testid="env-secret-scope">{sessionScope(row.session.title, row.session.id)}</Link>
                    : <StatusPill size="sm" label={sessionScope(row.session.title, row.session.id)} data-testid="env-secret-scope" />
                  : place(row)}
                {row.session && <StatusPill size="sm" tone={row.session.expired ? "error" : "muted"} label={row.session.expired ? EXPIRED : timeLeft(row.session.expiresAtMs, now)} data-testid="env-secret-expiry" />}
                <HubUsePill hub={row.hub} />
              </span>
              {env.canWrite && <RowMenu label={inSpace(ACTIONS_FOR(row.name), savedIn(row))} actions={actions(row)} testId="env-secret-menu" />}
            </li>
          ))}
        </ul>
      )}
      {target !== undefined && <SecretDialog env={env} node={node} target={target} onClose={() => setTarget(undefined)} />}
      <ConfirmAction
        open={deleting !== null}
        onOpenChange={(open) => { if (!open) setDeleting(null) }}
        title={deleteSecretTitle(deleting?.name ?? "", deleting && savedIn(deleting))}
        detail={DELETE_SECRET_DETAIL}
        confirm={DELETE}
        onConfirm={() => { if (deleting !== null) void env.deleteSecret(deleting.name, deleting.scope) }}
        testId="env-secret-delete-confirm"
      />
      <ConfirmAction
        open={moving !== null}
        onOpenChange={(open) => { if (!open) setMoving(null) }}
        title={moveLabel(moving?.session?.id ?? "")}
        detail={FOREIGN_ENTRY}
        confirm={REPLACE}
        onConfirm={() => { if (moving !== null) void move(moving, true) }}
        testId="env-secret-move-replace"
      />
      {menu.dialogs}
    </Section>
  )
}

function AddPattern({ env }: { env: NodeEnv }) {
  const id = useId()
  const [pattern, setPattern] = useState("")
  const [problem, setProblem] = useState<string | null>(null)
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    const typed = pattern.trim()
    const invalid = patternProblem(typed)
    if (invalid !== null) return setProblem(invalid)
    const outcome = await env.addPattern(typed)
    setProblem(outcome.done ? null : outcome.message)
    if (outcome.done) setPattern("")
  }
  return (
    <form className="flex flex-wrap items-start gap-2" onSubmit={(event) => void submit(event)} noValidate>
      <div className="flex min-w-48 flex-1 flex-col gap-1">
        <Input id={`${id}-pattern`} aria-label={PATTERN} placeholder={PATTERN_HINT} autoComplete="off" spellCheck={false} autoCapitalize="none" value={pattern} onChange={(event) => setPattern(event.target.value)} aria-invalid={problem !== null} className="font-mono pointer-coarse:min-h-11" data-testid="env-pattern-input" />
        {problem && <span className="text-xs text-destructive" data-testid="env-pattern-problem">{problem}</span>}
      </div>
      <Button type="submit" size="sm" variant="outline" disabled={env.busy} className="pointer-coarse:min-h-11" data-testid="env-pattern-add">{ADD_PATTERN}</Button>
    </form>
  )
}

function HostVariable({ env, row }: { env: NodeEnv; row: HostRow }) {
  const detail = forwardingDetail(row.forwarding)
  return (
    <li className={ROW} data-testid="env-host" data-name={row.name}>
      <span className={NAME_TEXT}>{row.name}</span>
      <StatusPill size="sm" label={SOURCE_LABELS[row.source]} />
      {detail && <span className="text-xs text-muted-foreground">{detail}</span>}
      <Switch className="ml-auto" checked={hostGroup(row) === "forwarded"} disabled={!env.canWrite || env.busy || !switchable(row)} onCheckedChange={(checked) => void env.forward(row.name, checked)} aria-label={forwardLabel(row.name)} data-testid="env-host-switch" />
    </li>
  )
}

function ForwardedSection({ env, report }: { env: NodeEnv; report: Pick<EnvReply, "pass" | "host"> }) {
  const [query, setQuery] = useState("")
  const groups = hostGroups(report.host, query)
  return (
    <Section title={FORWARDED_SECTION} detail={FORWARDED_DETAIL} testId="env-forwarded">
      <ul className="flex flex-wrap gap-2" aria-label={PATTERN}>
        {report.pass.map((row) => (
          <li key={row.pattern} className="flex items-center gap-1 rounded-full border px-2.5 py-0.5 text-xs" data-testid="env-pattern" data-pattern={row.pattern}>
            <span className="font-mono">{row.pattern}</span>
            <span className="text-muted-foreground">{passMatches(row)}</span>
            {env.canWrite && (
              <Button size="icon-sm" variant="ghost" className="size-5 pointer-coarse:size-11" aria-label={REMOVE_PATTERN(row.pattern)} onClick={() => void env.removePattern(row.pattern)} data-testid="env-pattern-remove">
                <XIcon />
              </Button>
            )}
          </li>
        ))}
      </ul>
      {env.canWrite && <AddPattern env={env} />}
      <StickyStack
        className="-mx-4 mt-1 -mb-1.25 px-4 py-1"
        header={
          <div className="relative">
            <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
            <Input type="search" aria-label={FILTER_HOST} placeholder={FILTER_HOST} value={query} onChange={(event) => setQuery(event.target.value)} className="pl-8 pointer-coarse:min-h-11" data-testid="env-host-filter" />
          </div>
        }
      >
        {groups.map(([group, rows]) => rows.length > 0 && (
          <div key={group} className="flex flex-col" data-testid="env-host-group" data-group={group}>
            <Sticky className="-mx-4 mt-1 -mb-1.25 px-4 py-1 max-sm:static max-sm:data-stuck:border-transparent">
              <h3 className="text-xs font-medium text-muted-foreground">{HOST_GROUPS[group]}</h3>
            </Sticky>
            <ul className="flex flex-col divide-y">{rows.map((row) => <HostVariable key={row.name} env={env} row={row} />)}</ul>
          </div>
        ))}
        {report.host.length > 0 && groups.every(([, rows]) => rows.length === 0) && <p className="text-sm text-muted-foreground">{NO_HOST}</p>}
      </StickyStack>
    </Section>
  )
}

/** Every saved secret of a machine, those of General first. */
export function secretRows(report: EnvReply): SecretRow[] {
  return [
    ...report.remembered.map((row): SecretRow => ({ name: row.name, scope: "remembered", hub: row.hub })),
    ...report.space_secrets.map((row): SecretRow => ({ name: row.name, scope: { space: row.space }, space: { id: row.space, path: row.path } })),
    ...report.session_secrets.map((row): SecretRow => ({
      name: row.name, scope: { session: row.session_id }, session: { id: row.session_id, title: row.title, expiresAtMs: row.expires_at_ms, expired: row.expired },
    })),
  ]
}

/** A machine's environment in sections: what the hub lends it, its variables, and what it forwards of its own. The hub's own
 * page leaves out the first, as no hub lends to itself, and its secrets, which have a page in each space. */
export function EnvSections({ env, node, report }: { env: NodeEnv; node: NodeId; report: EnvReply }) {
  return (
    <div className="flex flex-col gap-6" data-testid="env-sections">
      {node !== SELF_NODE && <LentSection rows={report.lent} />}
      <VariablesSection env={env} rows={report.set} />
      {node !== SELF_NODE && <SecretsSection env={env} node={node} rows={secretRows(report)} />}
      <ForwardedSection env={env} report={report} />
    </div>
  )
}

/** What `children` show of an environment once it is read, below the latest change, a refusal, or that the node only lets
 * the page read it. */
export function EnvState({ env, loading = LOADING_ENV, children }: { env: NodeEnv; loading?: string; children: (report: EnvReply) => ReactNode }) {
  const { view } = env
  return (
    <>
      {env.notice && <p role="status" className="text-sm text-muted-foreground" data-testid="env-notice">{env.notice}</p>}
      {env.failure && <Notice tone="danger" role="alert" data-testid="env-failed">{env.failure}</Notice>}
      {view.state === "ready" && !env.canWrite && <Notice tone="info" data-testid="env-read-only">{READ_ONLY}</Notice>}
      {view.state === "loading" && <p role="status" className="text-sm text-muted-foreground">{loading}</p>}
      {view.state === "unsupported" && <Notice tone="info" data-testid="env-unsupported">{ENV_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <LoadFailed retry={env.reread} data-testid="env-unreadable">{view.message}</LoadFailed>}
      {view.state === "ready" && children(view.reply)}
    </>
  )
}
