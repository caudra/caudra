import { useId, useState } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Input } from "#web/components/ui/input"
import type { Provider, ProviderField, ProviderSchema, Reasoning } from "@/providers/api"
import { applicable, effective, fieldValue, keyChange, keyState, looksLikeReference, originReview, type ProviderDraft, type Value, type Values } from "@/providers/form"
import { fieldLabel, keyStatus, P, reasoningLabel, removeItem } from "@/providers/text"

const GRID = "grid gap-3 sm:grid-cols-2"
const SELECT = "h-9 w-full rounded-md border border-input bg-background px-2"
const SECTION = "space-y-3 border-t pt-4"
const structural = new Set(["purposes", "model_defaults", "models"])

function Chips({ label, values, change }: { label: string; values: string[]; change: (next: string[]) => void }) {
  const [text, setText] = useState("")
  const add = () => {
    const items = text.split(",").map((s) => s.trim()).filter(Boolean)
    if (items.length) change([...new Set([...values, ...items])])
    setText("")
  }
  return <div className="space-y-1">
    <span className="font-medium">{label}</span>
    <div className="flex flex-wrap gap-1">{values.map((v, i) => <Button key={`${i}:${v}`} size="sm" variant="secondary" aria-label={removeItem(v)} onClick={() => change(values.filter((_, n) => n !== i))}>{v} ×</Button>)}</div>
    <div className="flex gap-1"><Input aria-label={label} value={text} onChange={(e) => setText(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter" || e.key === ",") { e.preventDefault(); add() } }} onBlur={add} /><Button variant="outline" disabled={!text.trim()} onMouseDown={(e) => e.preventDefault()} onClick={add}>{P.addPrefix}</Button></div>
  </div>
}

function Ladder({ value, fallback, change }: { value?: Reasoning[]; fallback: string; change: (next?: Reasoning[]) => void }) {
  const replace = (i: number, entry: Reasoning) => change(value?.map((row, ix) => ix === i ? entry : row))
  return <div className="space-y-2">
    <span className="text-muted-foreground">{value === undefined ? fallback : !value.length && P.none}</span>
    <div className="flex flex-wrap gap-1">
      <Button size="sm" variant="outline" onClick={() => change(undefined)}>{P.inherit}</Button><Button size="sm" variant="outline" onClick={() => change([])}>{P.none}</Button>
      {(["toggle", "effort", "budget_tokens"] as const).map((type) => <Button key={type} size="sm" variant="secondary" onClick={() => change([...(value ?? []), type === "effort" ? { type, values: [] } : { type }])}>+ {P[type]}</Button>)}
    </div>
    {value?.map((row, i) => <div key={`${i}:${row.type}`} className="space-y-2 rounded-md border p-2">
      <div className="flex items-center justify-between">{P[row.type]}<Button variant="ghost" size="sm" onClick={() => change(value.filter((_, ix) => ix !== i))}>{P.remove}</Button></div>
      {row.type === "effort" && <Chips label={P.effort} values={row.values} change={(values) => replace(i, { ...row, values })} />}
      {row.type === "budget_tokens" && <div className={GRID}>{(["min", "max"] as const).map((key) => <label key={key}>{P[key]}<Input type="number" min="0" value={row[key] ?? ""} onChange={(e) => replace(i, { ...row, [key]: e.target.value === "" ? undefined : e.target.valueAsNumber })} /></label>)}</div>}
    </div>)}
  </div>
}

function shown(value: Value | undefined): string {
  if (Array.isArray(value)) return value.length ? value.map((r) => r.type === "effort" ? r.values.join(", ") || P.effort : P[r.type]).join(" · ") : P.none
  if (typeof value === "boolean") return value ? P.on : P.off
  return String(value ?? "")
}

function Field({ field, value, inherited, scope = P.defaults, change }: { field: ProviderField; value?: Value; inherited?: Value; scope?: string; change: (next?: Value) => void }) {
  const id = useId()
  const label = fieldLabel(field.name)
  const fallback = shown(inherited) || field.default || P.inherit
  const props = { id, "aria-describedby": `${id}-help` }
  const numeric = field.type === "integer" || field.type === "float"
  const help = <p id={`${id}-help`} className="text-xs text-muted-foreground">{field.description}</p>
  if (field.name === "reasoning_options") return <fieldset aria-describedby={`${id}-help`} className="space-y-1 sm:col-span-2">
    <legend className="font-medium">{reasoningLabel(scope)}</legend>
    <Ladder value={Array.isArray(value) ? value : undefined} fallback={fallback} change={change} />
    {help}
  </fieldset>
  return <div className="space-y-1">
    <label htmlFor={id} className="font-medium">{label}</label>
    {field.type === "bool" || field.choices.length ? <select {...props} className={`${SELECT} ${value == null ? "text-muted-foreground" : ""}`} value={String(value ?? "")} onChange={(e) => change(!e.target.value ? undefined : field.type === "bool" ? e.target.value === "true" : e.target.value)}>
      <option value="">{fallback}</option>{field.type === "bool" ? <><option value="true">{P.on}</option><option value="false">{P.off}</option></> : field.choices.map((choice) => <option key={choice}>{choice}</option>)}
    </select> : <Input {...props} type={numeric ? "number" : "text"} step={field.type === "float" ? "any" : undefined} min={field.min ?? undefined} max={field.max ?? undefined} placeholder={fallback} value={typeof value === "string" || typeof value === "number" ? value : ""} onChange={(e) => change(e.target.value === "" ? undefined : numeric ? e.target.valueAsNumber : e.target.value)} />}
    {help}
  </div>
}

/** The key as plain text, hidden, or as a reference, shown as written. Remove key leaves the default variable, and
 * Send no key writes `api_key = ""`. */
function KeyField({ field, entry, draft, change, readOnly, newKey }: { field: ProviderField; entry: Provider; draft: ProviderDraft; change: (draft: ProviderDraft) => void; readOnly: boolean; newKey: boolean }) {
  const state = keyState(entry)
  const value = draft.key ?? ""
  const status = draft.key === null ? P.keyRemoved : draft.key === "" ? P.noKeySaved : keyStatus(state, entry.api_key_text)
  const placeholder = newKey ? P.newKey : state === "set" || state === "reference" ? P.keyHint : P.keyFormats
  /** An older node, which answers no `api_key_text`, reads a blank key as removing it. */
  const takesNoKey = state !== "none" && entry.api_key_text !== undefined
  return <div className="space-y-1">
    <label>{fieldLabel(field.name)}<Input type={looksLikeReference(value) ? "text" : "password"} autoComplete="new-password" spellCheck={false} disabled={draft.key === null || draft.key === ""} value={value} placeholder={placeholder} onChange={(e) => change({ ...draft, key: keyChange(e.target.value) })} /></label>
    <p className="text-xs text-muted-foreground">{field.description}</p><span>{status}</span>
    {!readOnly && <div className="flex flex-wrap gap-1">{draft.key === null || draft.key === ""
      ? <Button size="sm" variant="ghost" onClick={() => change({ ...draft, key: undefined })}>{P.keepKey}</Button>
      : <>{state !== "unset" && <Button size="sm" variant="ghost" onClick={() => change({ ...draft, key: null })}>{P.removeKey}</Button>}{takesNoKey && <Button size="sm" variant="ghost" onClick={() => change({ ...draft, key: "" })}>{P.noKey}</Button>}</>}</div>}
  </div>
}

export function ProviderForm({ entry, schema, draft, change, readOnly }: { entry: Provider; schema: ProviderSchema; draft: ProviderDraft; change: (draft: ProviderDraft) => void; readOnly: boolean }) {
  const [selected, select] = useState<number | null>(null)
  const modelFields = applicable(schema.model, entry.kind)
  const row = selected === null ? undefined : draft.models[selected]
  const review = originReview(entry, draft)
  const setRow = (values: Values) => change({ ...draft, models: draft.models.map((m, i) => i === selected ? { ...m, ...values } : m) })
  return <div className="space-y-5">
    <fieldset disabled={readOnly} className={GRID}><legend className="mb-2 font-semibold">{P.provider}</legend>
      {applicable(schema.provider, entry.kind).filter((f) => !structural.has(f.name)).map((field) => field.name === "api_key" ? <KeyField key={field.name} field={field} entry={entry} draft={draft} change={change} readOnly={readOnly} newKey={review.key} /> : <Field key={field.name} field={field} value={fieldValue(draft.fields, field.name)} change={(v) => change({ ...draft, fields: { ...draft.fields, [field.name]: v } })} />)}
      {(review.key || review.credentials) && <div className="sm:col-span-2"><Notice tone="warning" role="status">
        {review.key && <p>{P.originKey}</p>}
        {review.credentials && <><p>{P.originCredentials}</p><label className="flex items-center gap-2"><Checkbox checked={review.confirmed} onCheckedChange={(on) => change({ ...draft, credentialsOrigin: on === true ? review.address ?? undefined : undefined })} />{P.keepCredentials}</label></>}
      </Notice></div>}
    </fieldset>
    <fieldset disabled={readOnly} className={`${GRID} ${SECTION}`}><legend className="font-semibold">{P.purposes}</legend>{applicable(schema.purposes, entry.kind).map((field) => <div key={field.name}><Chips label={fieldLabel(field.name)} values={draft.purposes[field.name] ?? []} change={(values) => change({ ...draft, purposes: { ...draft.purposes, [field.name]: values } })} /><p className="text-xs text-muted-foreground">{field.description}</p></div>)}</fieldset>
    <fieldset disabled={readOnly} className={`${GRID} ${SECTION}`}><legend className="font-semibold">{P.defaults}</legend>{modelFields.map((f) => <Field key={f.name} field={f} value={fieldValue(draft.defaults, f.name)} change={(v) => change({ ...draft, defaults: { ...draft.defaults, [f.name]: v } })} />)}</fieldset>
    <section className={SECTION}><div className="flex items-center justify-between"><h3 className="font-semibold">{P.models}</h3>{!readOnly && <Button variant="outline" size="sm" onClick={() => { select(draft.models.length); change({ ...draft, models: [...draft.models, { id: "" }] }) }}>{P.addModel}</Button>}</div>
      {draft.models.length > 0 && <div className="overflow-x-auto"><table className="w-full text-left text-xs"><thead><tr>{[P.modelId, P.modelValues, ...modelFields.map((f) => fieldLabel(f.name))].map((s) => <th key={s} className="p-2">{s}</th>)}</tr></thead><tbody>{draft.models.map((m, i) => <tr key={i} className="border-t"><th className="p-2 font-mono">{m.id}</th><td><Button size="sm" variant="ghost" onClick={() => select(i)}>{readOnly ? P.view : P.edit}</Button>{!readOnly && <Button size="sm" variant="ghost" onClick={() => { select(null); change({ ...draft, models: draft.models.filter((_, n) => n !== i) }) }}>{P.remove}</Button>}</td>
        {modelFields.map((f) => <td key={f.name} className={`p-2 ${m[f.name] === undefined ? "text-muted-foreground" : ""}`}>{shown(effective(m, draft.defaults, f.name)) || f.default || P.inherit}</td>)}
      </tr>)}</tbody></table></div>}
      {row && <fieldset disabled={readOnly} className={`${GRID} rounded-md border p-3`}><legend>{row.id || P.modelId}</legend>{applicable(schema.model_entry, entry.kind).map((f) => <Field key={f.name} field={f} value={fieldValue(row, f.name)} change={(v) => setRow({ [f.name]: v ?? "" })} />)}{modelFields.map((f) => <Field key={f.name} field={f} scope={row.id || P.modelValues} value={fieldValue(row, f.name)} inherited={fieldValue(draft.defaults, f.name)} change={(v) => setRow({ [f.name]: v })} />)}</fieldset>}
    </section>
  </div>
}
