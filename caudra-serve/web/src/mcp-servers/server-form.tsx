import { useId, useState, type FormEvent, type ReactNode } from "react"
import { PlusIcon, XIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Input } from "#web/components/ui/input"
import { Textarea } from "#web/components/ui/textarea"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import type { NodeMcp } from "@/headless/use-mcp-servers"
import type { Transport } from "@/mcp-servers/api"
import { asksConsent, commandSummary, draftOf, fieldsOf, hidesPart, NEW_ENTRY, problemsOf, withUrl, type EntryField, type ServerFields, type ServerTarget } from "@/mcp-servers/form"
import { STALE_FORM, STDIO_RUNS_HERE } from "@/mcp-servers/text"

export const ADD_TITLE = "Add a server"
export const editTitle = (name: string) => `Edit ${name}`
export const NAME_LABEL = "Name"
export const NAME_HINT = "How sessions name its tools, such as docs__search."
export const TRANSPORT_LABEL = "Kind"
export const TRANSPORT_CHOICES: Record<Transport, string> = { http: "Remote URL", stdio: "Command" }
export const PROGRAM_LABEL = "Program"
export const PROGRAM_HINT = "The program to run, such as npx or a full path."
export const ARGS_LABEL = "Arguments"
export const ARGS_HINT = "One per line."
export const keepCommandHint = (summary: string) => `Leave the program empty to keep the saved command: ${summary}`
export const ENVIRONMENT_LABEL = "Environment variables"
export const HEADERS_LABEL = "Headers"
export const ENTRIES_HINT = "Values go to the node and never come back here. Leave a saved one empty to keep it."
export const ADD_VARIABLE = "Add variable"
export const ADD_HEADER = "Add header"
export const ENTRY_NAME = "Name"
export const ENTRY_VALUE = "Value"
export const SAVED_VALUE = "Saved"
export const removeEntry = (name: string) => `Remove ${name || "this value"}`
export const URL_LABEL = "URL"
export const URL_HINT = "The address its MCP endpoint answers at."
export const URL_HIDDEN = "The saved address carries a user name, password or query that this page never sees. Enter the address again, or edit mcp.toml on the node."
export const PLAIN_HTTP_LABEL = "Allow plain HTTP"
export const PLAIN_HTTP_DETAIL = "Requests and their headers cross the network unencrypted. Allow it only over a network you trust."
export const OAUTH_LABEL = "Sign in with an OAuth client of my own"
export const OAUTH_DETAIL = "Most servers register a client by themselves. Give one only when the server's provider issued you a client ID."
export const CLIENT_ID_LABEL = "Client ID"
export const CLIENT_SECRET_LABEL = "Client secret"
export const CLIENT_SECRET_HINT = "Optional. Leave empty to keep a saved one."
export const REMOVE_CLIENT_SECRET = "Remove the saved secret"
export const TIMEOUT_LABEL = "Timeout in seconds"
export const TIMEOUT_HINT = "How long a call waits. Leave empty for 30."
export const SAVE = "Save"
export const SAVING = "Saving…"
export const CANCEL = "Cancel"
export const RELOAD = "Reload"
const FIELD_CLASS = "pointer-coarse:min-h-11"

function Field({ id, label, hint, problem, children }: { id: string; label: string; hint?: string; problem?: string; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1 text-sm">
      <label htmlFor={id} className="font-medium">{label}</label>
      {children}
      {(problem ?? hint) && <span id={`${id}-hint`} className={problem === undefined ? "text-xs text-muted-foreground" : "text-xs text-destructive"}>{problem ?? hint}</span>}
    </div>
  )
}

/** Name and value rows for variables or headers. A saved row keeps its name and shows its reference or that it is
 * set, never its value. */
function Entries({ label, add, entries, problem, onChange, testId }: { label: string; add: string; entries: EntryField[]; problem?: string; onChange: (entries: EntryField[]) => void; testId: string }) {
  const id = useId()
  const set = (index: number, changed: Partial<EntryField>) => onChange(entries.map((entry, at) => (at === index ? { ...entry, ...changed } : entry)))
  return (
    <fieldset className="flex flex-col gap-1.5 text-sm" aria-describedby={`${id}-hint`} data-testid={testId}>
      <legend className="mb-1 font-medium">{label}</legend>
      {entries.map((entry, index) => (
        <div key={index} className="flex items-center gap-2" data-testid={`${testId}-row`}>
          <Input aria-label={ENTRY_NAME} autoComplete="off" spellCheck={false} autoCapitalize="none" value={entry.name} readOnly={entry.saved} onChange={(event) => set(index, { name: event.target.value })} className={`min-w-0 flex-1 font-mono ${FIELD_CLASS}`} data-testid={`${testId}-name`} />
          <Input aria-label={ENTRY_VALUE} type="password" autoComplete="off" spellCheck={false} placeholder={entry.saved ? (entry.reference ?? SAVED_VALUE) : undefined} value={entry.value} onChange={(event) => set(index, { value: event.target.value })} className={`min-w-0 flex-1 ${FIELD_CLASS}`} data-testid={`${testId}-value`} />
          <Button type="button" variant="ghost" size="icon-sm" className="shrink-0 pointer-coarse:size-11" aria-label={removeEntry(entry.name)} onClick={() => onChange(entries.filter((_, at) => at !== index))}>
            <XIcon />
          </Button>
        </div>
      ))}
      <Button type="button" size="sm" variant="ghost" className={`self-start ${FIELD_CLASS}`} onClick={() => onChange([...entries, NEW_ENTRY])} data-testid={`${testId}-add`}>
        <PlusIcon />
        {add}
      </Button>
      <span id={`${id}-hint`} className={problem === undefined ? "text-xs text-muted-foreground" : "text-xs text-destructive"}>{problem ?? ENTRIES_HINT}</span>
    </fieldset>
  )
}

/** Adds or edits one server of the node's global mcp.toml, in place on the page. It saves against the revision it
 * opened with, and after the node refuses that as stale it saves nothing until Reload shows the latest. */
export function ServerForm({ target: opening, mcp, taken, done }: { target: ServerTarget; mcp: NodeMcp; taken: readonly string[]; done: () => void }) {
  const id = useId()
  const [target, setTarget] = useState(opening)
  const [opened, setOpened] = useState(mcp.revision)
  const [fields, setFields] = useState<ServerFields>(() => fieldsOf(opening))
  const [checked, setChecked] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const [stale, setStale] = useState(false)
  const [saving, setSaving] = useState(false)
  const [reloading, setReloading] = useState(false)
  const problems = problemsOf(fields, target, taken)
  const shown = (problem: string | undefined) => (checked ? problem : undefined)
  const set = (changed: Partial<ServerFields>) => setFields((current) => ({ ...current, ...changed }))
  const saved = target.kind === "edit" ? target.server : null
  const name = saved?.name ?? fields.name.trim()

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setChecked(true)
    if (Object.keys(problems).length > 0 || stale || opened === null) return
    setSaving(true)
    const outcome = await mcp.save(name, draftOf(fields, target), opened)
    setSaving(false)
    if (outcome.saved) {
      done()
      return
    }
    setStale(outcome.stale)
    setFailure(outcome.stale ? null : outcome.message)
    if (outcome.plainHttp) set({ consentAskedFor: fields.url.trim(), allowHttp: false })
  }

  /** Reads the node's servers again, then shows this one as the node holds it now and saves against that read, or
   * closes when it is gone. */
  const reload = async () => {
    setReloading(true)
    const latest = await mcp.refresh()
    setReloading(false)
    if (latest === null) return
    if (saved !== null) {
      const server = latest.servers.find((listed) => listed.name === saved.name)
      if (server === undefined) {
        done()
        return
      }
      const refreshed = { kind: "edit", server } as const
      setTarget(refreshed)
      setFields(fieldsOf(refreshed))
    }
    setOpened(latest.revision)
    setStale(false)
  }

  const invalid = (problem: string | undefined) => ({ "aria-invalid": shown(problem) !== undefined })
  const consent = asksConsent(fields)
  const savedSecret = saved?.oauth?.client_secret
  const keptCommand = saved?.transport === "stdio" ? commandSummary(saved.command) : null
  return (
    <form onSubmit={(event) => void submit(event)} noValidate className="flex flex-col gap-3 rounded-xl border bg-card p-3 text-card-foreground shadow-xs" aria-labelledby={`${id}-title`} data-testid="mcp-form">
      <h3 id={`${id}-title`} className="font-medium">{saved === null ? ADD_TITLE : editTitle(saved.name)}</h3>
      {saved === null && (
        <Field id={`${id}-name`} label={NAME_LABEL} hint={NAME_HINT} problem={shown(problems.name)}>
          <Input id={`${id}-name`} autoComplete="off" spellCheck={false} autoCapitalize="none" value={fields.name} onChange={(event) => set({ name: event.target.value })} aria-describedby={`${id}-name-hint`} {...invalid(problems.name)} className={FIELD_CLASS} data-testid="mcp-name" />
        </Field>
      )}
      <div className="flex flex-col gap-1 text-sm">
        <span id={`${id}-transport`} className="font-medium">{TRANSPORT_LABEL}</span>
        <ToggleGroup type="single" aria-labelledby={`${id}-transport`} variant="outline" size="sm" spacing={0} value={fields.transport} onValueChange={(chosen) => { if (chosen) set({ transport: chosen as Transport }) }} className="self-start">
          {(["http", "stdio"] as const).map((transport) => (
            <ToggleGroupItem key={transport} value={transport} className={FIELD_CLASS} data-testid={`mcp-transport-${transport}`}>{TRANSPORT_CHOICES[transport]}</ToggleGroupItem>
          ))}
        </ToggleGroup>
      </div>
      {fields.transport === "stdio" ? (
        <>
          <Notice tone="info" data-testid="mcp-stdio-note">{STDIO_RUNS_HERE}</Notice>
          <Field id={`${id}-program`} label={PROGRAM_LABEL} hint={keptCommand === null ? PROGRAM_HINT : keepCommandHint(keptCommand)} problem={shown(problems.program)}>
            <Input id={`${id}-program`} autoComplete="off" spellCheck={false} autoCapitalize="none" value={fields.program} onChange={(event) => set({ program: event.target.value })} aria-describedby={`${id}-program-hint`} {...invalid(problems.program)} className={`font-mono ${FIELD_CLASS}`} data-testid="mcp-program" />
          </Field>
          <Field id={`${id}-args`} label={ARGS_LABEL} hint={ARGS_HINT}>
            <Textarea id={`${id}-args`} rows={3} autoComplete="off" spellCheck={false} autoCapitalize="none" value={fields.args} onChange={(event) => set({ args: event.target.value })} aria-describedby={`${id}-args-hint`} className="font-mono" data-testid="mcp-args" />
          </Field>
          <Entries label={ENVIRONMENT_LABEL} add={ADD_VARIABLE} entries={fields.environment} problem={shown(problems.environment)} onChange={(environment) => set({ environment })} testId="mcp-environment" />
        </>
      ) : (
        <>
          <Field id={`${id}-url`} label={URL_LABEL} hint={saved?.url !== undefined && hidesPart(saved.url) && fields.url === "" ? URL_HIDDEN : URL_HINT} problem={shown(problems.url)}>
            <Input id={`${id}-url`} type="url" inputMode="url" autoComplete="off" spellCheck={false} autoCapitalize="none" value={fields.url} onChange={(event) => { const url = event.target.value; setFields((current) => withUrl(current, url)) }} aria-describedby={`${id}-url-hint`} {...invalid(problems.url)} className={`font-mono ${FIELD_CLASS}`} data-testid="mcp-url" />
          </Field>
          {consent && (
            <div className="flex items-start gap-2 rounded-lg border border-amber-500/30 bg-amber-500/5 p-2.5 text-sm" data-testid="mcp-plain-http">
              <Checkbox id={`${id}-http`} checked={fields.allowHttp} onCheckedChange={(allowHttp) => set({ allowHttp: allowHttp === true })} aria-describedby={`${id}-http-detail`} aria-invalid={shown(problems.allowHttp) !== undefined} className="mt-0.5 pointer-coarse:mt-0" data-testid="mcp-allow-http" />
              <div className="flex flex-col gap-0.5">
                <label htmlFor={`${id}-http`} className="font-medium">{PLAIN_HTTP_LABEL}</label>
                <span id={`${id}-http-detail`} className="text-xs text-muted-foreground">{PLAIN_HTTP_DETAIL}</span>
                {shown(problems.allowHttp) && <span className="text-xs text-destructive">{shown(problems.allowHttp)}</span>}
              </div>
            </div>
          )}
          <Entries label={HEADERS_LABEL} add={ADD_HEADER} entries={fields.headers} problem={shown(problems.headers)} onChange={(headers) => set({ headers })} testId="mcp-headers" />
          <div className="flex items-start gap-2 text-sm">
            <Checkbox id={`${id}-oauth`} checked={fields.oauth} onCheckedChange={(oauth) => set({ oauth: oauth === true })} aria-describedby={`${id}-oauth-detail`} className="mt-0.5 pointer-coarse:mt-0" data-testid="mcp-oauth" />
            <div className="flex flex-col gap-0.5">
              <label htmlFor={`${id}-oauth`} className="font-medium">{OAUTH_LABEL}</label>
              <span id={`${id}-oauth-detail`} className="text-xs text-muted-foreground">{OAUTH_DETAIL}</span>
            </div>
          </div>
          {fields.oauth && (
            <div className="flex flex-col gap-3 border-l-2 pl-3">
              <Field id={`${id}-client`} label={CLIENT_ID_LABEL} problem={shown(problems.clientId)}>
                <Input id={`${id}-client`} autoComplete="off" spellCheck={false} autoCapitalize="none" value={fields.clientId} onChange={(event) => set({ clientId: event.target.value })} {...invalid(problems.clientId)} className={`font-mono ${FIELD_CLASS}`} data-testid="mcp-client-id" />
              </Field>
              <Field id={`${id}-secret`} label={CLIENT_SECRET_LABEL} hint={CLIENT_SECRET_HINT} problem={shown(problems.clientSecret)}>
                <Input id={`${id}-secret`} type="password" autoComplete="off" spellCheck={false} placeholder={savedSecret && !fields.removeClientSecret ? (savedSecret.reference ?? SAVED_VALUE) : undefined} value={fields.clientSecret} disabled={fields.removeClientSecret} onChange={(event) => set({ clientSecret: event.target.value })} aria-describedby={`${id}-secret-hint`} {...invalid(problems.clientSecret)} className={FIELD_CLASS} data-testid="mcp-client-secret" />
              </Field>
              {savedSecret && (
                <div className="flex items-center gap-2 text-sm">
                  <Checkbox id={`${id}-remove-secret`} checked={fields.removeClientSecret} onCheckedChange={(remove) => set({ removeClientSecret: remove === true, clientSecret: "" })} data-testid="mcp-remove-client-secret" />
                  <label htmlFor={`${id}-remove-secret`}>{REMOVE_CLIENT_SECRET}</label>
                </div>
              )}
            </div>
          )}
        </>
      )}
      <Field id={`${id}-timeout`} label={TIMEOUT_LABEL} hint={TIMEOUT_HINT} problem={shown(problems.timeout)}>
        <Input id={`${id}-timeout`} inputMode="numeric" autoComplete="off" value={fields.timeout} onChange={(event) => set({ timeout: event.target.value })} aria-describedby={`${id}-timeout-hint`} {...invalid(problems.timeout)} className={`max-w-32 ${FIELD_CLASS}`} data-testid="mcp-timeout" />
      </Field>
      {failure && <Notice tone="danger" role="alert" data-testid="mcp-form-failed">{failure}</Notice>}
      {stale && (
        <Notice tone="warning" role="alert" data-testid="mcp-form-stale" action={<Button type="button" size="sm" variant="outline" className={FIELD_CLASS} disabled={reloading} onClick={() => void reload()} data-testid="mcp-form-reload">{RELOAD}</Button>}>
          {STALE_FORM}
        </Notice>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        <Button type="button" variant="outline" className={FIELD_CLASS} onClick={done} data-testid="mcp-form-cancel">{CANCEL}</Button>
        <Button type="submit" className={FIELD_CLASS} disabled={saving || stale} data-testid="mcp-form-save">{saving ? SAVING : SAVE}</Button>
      </div>
    </form>
  )
}
