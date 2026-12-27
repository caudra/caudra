import { useId, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react"
import { cn } from "cn"
import { CheckIcon, ChevronDownIcon, GlobeIcon, LoaderCircleIcon, PlusIcon, ShieldBanIcon, ShieldCheckIcon, WifiOffIcon, XIcon, type LucideIcon } from "lucide-react"

import type { ComputerRefusal } from "@/computers/api"
import {
  ACCESS,
  ADD,
  ADDING,
  ADVANCED,
  ALLOWED,
  ALLOWED_DESTINATIONS,
  BLOCKED,
  BLOCKED_WEBSITES,
  BLOCKED_WEBSITES_DETAIL,
  CHECK,
  CHECK_HINT,
  CHECK_LABEL,
  CHECK_PORT,
  CHECK_PORT_PROBLEM,
  CHECK_TITLE,
  CHECKING,
  coveredText,
  decisionText,
  deniedText,
  DESTINATION,
  DESTINATION_PLACEHOLDER,
  destinationText,
  draftRule,
  effectiveText,
  EMPTY_RULE,
  FIREWALL_MODES,
  keepDenied,
  LIMITS,
  LIMITS_TITLE,
  MAX_RULES,
  MODE_DETAIL,
  MODE_LABEL,
  NAME_RESOLVES_LATER,
  NO_DESTINATIONS,
  parsePorts,
  policyOf,
  PORTS,
  PORTS_HINT,
  PROTOCOL,
  removeRuleLabel,
  SERVICE,
  SERVICE_PORTS,
  serviceLabel,
  SERVICES,
  BUILT_IN_PRESETS,
  combinePresets,
  DESTINATION_LIMIT,
  OFFLINE_POLICY,
  selectedPresets,
  widens,
  type FirewallPreset,
  type FirewallView,
  type PresetRef,
  SUBDOMAINS,
  TOO_MANY_RULES,
  type FirewallDecision,
  type FirewallMode,
  type FirewallPolicy,
  type FirewallProtocol,
  type FirewallRule,
  type RuleDraft,
  type ServiceName,
} from "@/computers/firewall"
import { UNREACHABLE_CONSENT } from "@/computers/hub-firewall"
import type { NodeId } from "@/lib/node"
import { nodeFirewalls, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Field } from "#web/env/env-sections"
import { sentence } from "./parts"

export const MODE_ICON: Record<FirewallMode, LucideIcon> = { offline: WifiOffIcon, restricted: ShieldCheckIcon, internet: GlobeIcon }

const refusalText = (error: unknown) => sentence(error instanceof Error ? error.message : String(error))

/** Runs `submit` on Enter without submitting a form around the field, as these groups sit inside other sheets' forms. */
function onEnter(submit: () => Promise<void>) {
  return (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key !== "Enter" || event.nativeEvent.isComposing) return
    event.preventDefault()
    void submit()
  }
}

/** Offline, Restricted or Internet, as radio cards that say what each lets through. */
function ModeChoice({ mode, choose, disabled }: { mode: FirewallMode; choose: (mode: FirewallMode) => void; disabled: boolean }) {
  const id = useId()
  return (
    <div className="flex flex-col gap-1 text-sm">
      <span id={`${id}-label`} className="font-medium">{ACCESS}</span>
      <div role="radiogroup" aria-labelledby={`${id}-label`} className="flex flex-col gap-1.5" data-testid="firewall-mode">
        {FIREWALL_MODES.map((value) => {
          const Icon = MODE_ICON[value]
          return (
            <label key={value} className={cn("flex min-h-11 cursor-pointer items-start gap-2 rounded-lg border p-2.5 has-checked:border-primary has-checked:bg-primary/5 has-focus-visible:ring-2 has-focus-visible:ring-ring", disabled && "cursor-not-allowed opacity-60")}>
              <input type="radio" name={id} value={value} checked={mode === value} disabled={disabled} onChange={() => choose(value)} aria-describedby={`${id}-${value}`} className="mt-0.5 size-4 shrink-0 accent-primary" data-testid={`firewall-mode-${value}`} />
              <span className="flex min-w-0 flex-col gap-0.5">
                <span className="flex items-center gap-1.5 font-medium"><Icon aria-hidden className="size-4" />{MODE_LABEL[value]}</span>
                <span id={`${id}-${value}`} className="text-xs text-muted-foreground">{MODE_DETAIL[value]}</span>
              </span>
            </label>
          )
        })}
      </div>
    </div>
  )
}

/** The destinations Restricted allows, each with a button that stops allowing it. */
export function RuleList({ rules, remove, disabled }: { rules: FirewallRule[]; remove?: (index: number) => void; disabled: boolean }) {
  if (rules.length === 0) return <p className="rounded-lg border border-dashed p-3 text-xs text-muted-foreground" data-testid="firewall-no-rules">{NO_DESTINATIONS}</p>
  return (
    <ul aria-label={ALLOWED_DESTINATIONS} className="flex flex-col divide-y rounded-lg border" data-testid="firewall-rules">
      {rules.map((rule, index) => (
        <li key={`${rule.destination}|${rule.protocol}|${rule.port}|${rule.end_port}|${rule.subdomains}`} className="flex min-h-11 items-center gap-2 px-2.5 py-1.5 text-sm" data-testid="firewall-rule">
          <span className="min-w-0 flex-1 font-mono text-xs break-all">{destinationText(rule)}</span>
          <StatusPill size="sm" label={`${rule.protocol.toUpperCase()} ${rule.port}${rule.end_port ? `–${rule.end_port}` : ""}`} />
          {remove && (
            <Button type="button" variant="ghost" size="icon-sm" className="pointer-coarse:size-11" aria-label={removeRuleLabel(rule)} disabled={disabled} onClick={() => remove(index)} data-testid="firewall-rule-remove">
              <XIcon />
            </Button>
          )}
        </li>
      ))}
    </ul>
  )
}

/** The websites that a policy denies by name. Nothing here changes them. */
function BlockedWebsites({ hosts }: { hosts: string[] }) {
  const id = useId()
  return (
    <section aria-labelledby={id} className="flex flex-col gap-2" data-testid="firewall-blocked-websites">
      <div className="flex flex-col">
        <h3 id={id} className="text-sm font-medium">{BLOCKED_WEBSITES}</h3>
        <p className="text-xs text-muted-foreground"><ServerText message={BLOCKED_WEBSITES_DETAIL} /></p>
      </div>
      <ul aria-labelledby={id} className="flex max-h-36 flex-col gap-1 overflow-y-auto rounded-lg border px-2.5 py-2 font-mono text-xs break-all">
        {hosts.map((host) => <li key={host}>{deniedText(host)}</li>)}
      </ul>
    </section>
  )
}

type Said = { tone: "info" | "warning" | "danger"; text: string }

/** A destination and service to allow, with subdomains, protocol and ports under Advanced. The node normalizes the rule
 * and says when an earlier one already covers it. */
function RuleForm({ node, rules, add, disabled }: { node: NodeId; rules: FirewallRule[]; add: (rules: FirewallRule[]) => void; disabled: boolean }) {
  const id = useId()
  const api = useApp((state) => state.firewallApi)
  const [draft, setDraft] = useState<RuleDraft>(EMPTY_RULE)
  const [advanced, setAdvanced] = useState(false)
  const [busy, setBusy] = useState(false)
  const [said, setSaid] = useState<Said | null>(null)
  const pending = useRef(false)
  useLayoutEffect(() => () => { pending.current = false }, [node, rules, draft, disabled])
  const other = draft.service === "other"
  const full = rules.length >= MAX_RULES
  const change = (next: Partial<RuleDraft>) => {
    setDraft({ ...draft, ...next })
    setSaid(null)
  }
  const submit = async () => {
    if (busy || disabled || full || draft.destination.trim() === "") return
    const typed = draftRule(draft)
    if ("problem" in typed) {
      setSaid({ tone: "danger", text: typed.problem })
      return
    }
    const asked = policyOf("restricted", [...rules, typed.rule])
    pending.current = true
    setBusy(true)
    try {
      const review = await api(node).review(asked)
      if (!pending.current) return
      const covered = coveredText(review, asked, rules.length)
      if (covered) {
        setSaid({ tone: "warning", text: covered })
        return
      }
      add(review.policy.rules)
      setDraft({ ...draft, destination: "" })
      setSaid(typed.note ? { tone: "info", text: typed.note } : null)
    } catch (error) {
      if (pending.current) setSaid({ tone: "danger", text: refusalText(error) })
    } finally {
      setBusy(false)
    }
  }
  return (
    <div role="group" className="flex flex-col gap-2" aria-label={ADD} data-testid="firewall-rule-form">
      <div className="grid gap-2 sm:grid-cols-[1fr_9rem_auto] sm:items-end">
        <Field id={`${id}-host`} label={DESTINATION} problem={null}>
          <Input id={`${id}-host`} value={draft.destination} disabled={disabled || full} placeholder={DESTINATION_PLACEHOLDER} autoComplete="off" autoCapitalize="none" spellCheck={false} onChange={(event) => change({ destination: event.target.value })} onKeyDown={onEnter(submit)} className="font-mono pointer-coarse:min-h-11" data-testid="firewall-destination" />
        </Field>
        <div className="flex flex-col gap-1 text-sm">
          <span id={`${id}-service`} className="font-medium">{SERVICE}</span>
          <Select value={draft.service} disabled={disabled || full} onValueChange={(service) => change({ service: service as ServiceName })}>
            <SelectTrigger aria-labelledby={`${id}-service`} className="w-full pointer-coarse:min-h-11" data-testid="firewall-service"><SelectValue /></SelectTrigger>
            <SelectContent>
              {SERVICES.map((service) => <SelectItem key={service} value={service} className="pointer-coarse:min-h-11">{serviceLabel(service)}</SelectItem>)}
            </SelectContent>
          </Select>
        </div>
        <Button type="button" variant="outline" disabled={disabled || full || busy || draft.destination.trim() === ""} aria-busy={busy} className="pointer-coarse:min-h-11" onClick={() => void submit()} data-testid="firewall-add">
          {busy ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <PlusIcon aria-hidden />}
          {busy ? ADDING : ADD}
        </Button>
      </div>
      <Collapsible open={advanced || other} onOpenChange={setAdvanced}>
        <CollapsibleTrigger className="group flex min-h-8 items-center gap-1 rounded-md text-xs text-muted-foreground hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11" data-testid="firewall-advanced">
          <ChevronDownIcon aria-hidden className="size-3.5 transition-transform group-data-[state=open]:rotate-180 motion-reduce:transition-none" />
          {ADVANCED}
        </CollapsibleTrigger>
        <CollapsibleContent className="flex flex-col gap-2 pt-1">
          <label className="flex min-h-8 items-center gap-2 text-sm pointer-coarse:min-h-11">
            <Checkbox checked={draft.subdomains} disabled={disabled} onCheckedChange={(checked) => change({ subdomains: checked === true })} data-testid="firewall-subdomains" />
            {SUBDOMAINS}
          </label>
          <div className="grid grid-cols-2 gap-2">
            <div className="flex flex-col gap-1 text-sm">
              <span id={`${id}-protocol`} className="font-medium">{PROTOCOL}</span>
              <Select value={draft.protocol} disabled={disabled || !other} onValueChange={(protocol) => change({ protocol: protocol === "udp" ? "udp" : "tcp" })}>
                <SelectTrigger aria-labelledby={`${id}-protocol`} className="w-full pointer-coarse:min-h-11"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="tcp" className="pointer-coarse:min-h-11">TCP</SelectItem>
                  <SelectItem value="udp" className="pointer-coarse:min-h-11">UDP</SelectItem>
                </SelectContent>
              </Select>
            </div>
            <Field id={`${id}-ports`} label={PORTS} hint={PORTS_HINT} problem={null}>
              <Input id={`${id}-ports`} inputMode="numeric" value={draft.ports} disabled={disabled || !other} aria-describedby={`${id}-ports-hint`} onChange={(event) => change({ ports: event.target.value })} onKeyDown={onEnter(submit)} className="pointer-coarse:min-h-11" data-testid="firewall-ports" />
            </Field>
          </div>
        </CollapsibleContent>
      </Collapsible>
      {full && <Notice tone="warning">{TOO_MANY_RULES}</Notice>}
      {said && <Notice tone={said.tone} role={said.tone === "info" ? "status" : "alert"} data-testid="firewall-form-note"><ServerText message={said.text} /></Notice>}
    </div>
  )
}

type Verdict = { decision: FirewallDecision; policy: FirewallPolicy; destination: string } | { refusal: string }

export function Checker({ node, policy }: { node: NodeId; policy: FirewallPolicy }) {
  const id = useId()
  const api = useApp((state) => state.firewallApi)
  const [destination, setDestination] = useState("")
  const [protocol, setProtocol] = useState<FirewallProtocol>("tcp")
  const [port, setPort] = useState(String(SERVICE_PORTS.HTTPS))
  const [busy, setBusy] = useState(false)
  const [verdict, setVerdict] = useState<Verdict | null>(null)
  const submit = async () => {
    if (busy || destination.trim() === "") return
    const typed = parsePorts(port)
    if (!typed || typed.end_port !== undefined) {
      setVerdict({ refusal: CHECK_PORT_PROBLEM })
      return
    }
    setBusy(true)
    try {
      const decision = await api(node).check(policy, destination.trim(), protocol, typed.port)
      setVerdict({ decision, policy, destination: destination.trim() })
    } catch (error) {
      setVerdict({ refusal: refusalText(error) })
    } finally {
      setBusy(false)
    }
  }
  const current = verdict && "decision" in verdict && verdict.policy === policy ? verdict : null
  return (
    <div role="group" className="flex flex-col gap-2" aria-label={CHECK_TITLE} data-testid="firewall-checker">
      <div className="grid grid-cols-[1fr_1fr_auto] items-end gap-2">
        <div className="col-span-3">
          <Field id={`${id}-check`} label={CHECK_LABEL} hint={CHECK_HINT} problem={null}>
            <Input id={`${id}-check`} value={destination} disabled={busy} autoComplete="off" autoCapitalize="none" spellCheck={false} aria-describedby={`${id}-check-hint`} onChange={(event) => { setDestination(event.target.value); setVerdict(null) }} onKeyDown={onEnter(submit)} className="font-mono pointer-coarse:min-h-11" data-testid="firewall-check-destination" />
          </Field>
        </div>
        <Select value={protocol} disabled={busy} onValueChange={(value) => { setProtocol(value === "udp" ? "udp" : "tcp"); setVerdict(null) }}>
          <SelectTrigger aria-label={PROTOCOL} className="w-full pointer-coarse:min-h-11" data-testid="firewall-check-protocol"><SelectValue /></SelectTrigger>
          <SelectContent>
            <SelectItem value="tcp" className="pointer-coarse:min-h-11">TCP</SelectItem>
            <SelectItem value="udp" className="pointer-coarse:min-h-11">UDP</SelectItem>
          </SelectContent>
        </Select>
        <Input aria-label={CHECK_PORT} value={port} inputMode="numeric" disabled={busy} onChange={(event) => { setPort(event.target.value); setVerdict(null) }} onKeyDown={onEnter(submit)} className="pointer-coarse:min-h-11" data-testid="firewall-check-port" />
        <Button type="button" variant="outline" disabled={busy || destination.trim() === ""} aria-busy={busy} className="pointer-coarse:min-h-11" onClick={() => void submit()} data-testid="firewall-check">
          {busy && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
          {busy ? CHECKING : CHECK}
        </Button>
      </div>
      <div role="status" aria-live="polite" className="text-sm" data-testid="firewall-verdict">
        {verdict && "refusal" in verdict && <span className="text-destructive"><ServerText message={verdict.refusal} /></span>}
        {current && (
          <span className="flex flex-col gap-0.5" data-allowed={current.decision.allowed}>
            <span className="flex flex-wrap items-center gap-1.5">
              {current.decision.allowed ? <CheckIcon aria-hidden className="size-4 text-emerald-600" /> : <ShieldBanIcon aria-hidden className="size-4 text-destructive" />}
              <span className="font-medium">{`${current.decision.allowed ? ALLOWED : BLOCKED}: ${current.destination}`}</span>
              <span className="text-muted-foreground">{decisionText(current.decision, current.policy)}</span>
            </span>
            {current.decision.allowed && current.policy.mode !== "offline" && <span className="text-xs text-muted-foreground">{NAME_RESOLVES_LATER}</span>}
          </span>
        )}
      </div>
    </div>
  )
}

/** What the rules cannot do, folded away. */
export function Limits() {
  return (
    <Collapsible>
      <CollapsibleTrigger className="group flex min-h-8 items-center gap-1 rounded-md text-sm font-medium focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11" data-testid="firewall-limits">
        <ChevronDownIcon aria-hidden className="size-4 transition-transform group-data-[state=open]:rotate-180 motion-reduce:transition-none" />
        {LIMITS_TITLE}
      </CollapsibleTrigger>
      <CollapsibleContent>
        <ul className="flex list-disc flex-col gap-1 pt-1 pl-5 text-xs text-muted-foreground">
          {LIMITS.map((limit) => <li key={limit}>{limit}</li>)}
        </ul>
      </CollapsibleContent>
    </Collapsible>
  )
}

/** Asks the person to allow `policy` where it gives any of `views` more access, or applies on machines the page can't
 * reach when `unreachable`, until they change what they reviewed. */
export function useAccessReview(views: FirewallView[], policy: FirewallPolicy, source: string | null, disabled: boolean, unreachable = false) {
  const [accepted, accept] = useState<string | null>(null)
  const widened = views.some((view) => widens(view.policy ?? OFFLINE_POLICY, policy))
  const wider = widened || unreachable
  const review = JSON.stringify([views.map(({ id, boot, revision }) => [id, boot, revision]), source, policy, unreachable])
  const confirmed = accepted === review
  if (accepted !== null && (!confirmed || !wider)) accept(null)
  const consent = [widened && (views.length === 1 ? "Allow this additional access." : `Allow this access for all ${views.length} computers.`), unreachable && UNREACHABLE_CONSENT]
  const prompt = wider && (
    <label className="flex min-h-11 shrink-0 items-start gap-2 rounded-lg border border-amber-500/30 bg-amber-500/5 p-2.5 text-sm">
      <Checkbox className="mt-0.5" disabled={disabled} checked={confirmed} onCheckedChange={(checked) => accept(checked === true ? review : null)} data-testid="firewall-consent" />
      {consent.filter(Boolean).join(" ")}
    </label>
  )
  return { ready: !wider || confirmed, prompt }
}

export type EditPolicy = (policy: FirewallPolicy, presets?: PresetRef[]) => void

function PresetPicker({ catalog, policy, refs, edit, disabled }: { catalog: FirewallPreset[]; policy: FirewallPolicy; refs: PresetRef[]; edit: EditPolicy; disabled: boolean }) {
  const selected = refs.length ? selectedPresets(catalog, refs, policy) : []
  const toggle = (preset: FirewallPreset) => {
    const next = preset.policy.mode === "restricted"
      ? catalog.filter((item) => item.policy.mode === "restricted" && (item === preset ? !selected?.includes(item) : selected?.includes(item)))
      : [preset]
    edit(combinePresets(next), next.map(({ id, version }) => ({ id, version })))
  }
  return (
    <fieldset className="min-w-0 space-y-1.5" disabled={disabled}>
      <legend className="text-sm font-medium">{BUILT_IN_PRESETS}</legend>
      <p className="text-xs text-muted-foreground">Choose presets to replace the rules below with an editable copy. Offline and Internet apply alone.</p>
      {!selected && <Notice tone="warning" data-testid="firewall-preset-changed">The saved presets ({refs.map((ref) => `${ref.id} v${ref.version}`).join(", ")}) changed or are unavailable. The saved rules still apply. Select a current preset to review its rules.</Notice>}
      <div className="flex flex-wrap gap-1.5">
        {catalog.map((preset) => (
          <Button type="button" size="sm" key={preset.id} aria-pressed={selected?.includes(preset) ?? false} variant={selected?.includes(preset) ? "default" : "outline"} disabled={disabled} onClick={() => toggle(preset)} className="pointer-coarse:min-h-11" data-testid={`firewall-preset-${preset.id}`}>
            {preset.name} <span className="text-xs opacity-80">v{preset.version}</span>
          </Button>
        ))}
      </div>
    </fieldset>
  )
}

/** Edits `policy`, offering the presets `offered` lists, or else those `node` lists. */
export function PolicyEditor({ node, policy, edit, disabled, presets, offered }: { node: NodeId; policy: FirewallPolicy; edit?: EditPolicy; disabled: boolean; presets?: PresetRef[]; offered?: FirewallPreset[] }) {
  const id = useId()
  const catalog = useApp((state) => nodeFirewalls(state, node).catalog)
  const presetCatalog = offered ?? (catalog?.state === "ready" ? catalog.presets : undefined)
  const [selected, setSelected] = useState<PresetRef[]>([])
  const [rules, setRules] = useState(policy.rules)
  const change: EditPolicy = (chosen, refs = []) => {
    const next = keepDenied(policy, chosen)
    if (refs.length) setRules(next.rules)
    if (presets) edit?.(next, refs)
    else {
      setSelected(refs)
      edit?.(next)
    }
  }
  const kept = policy.mode === "restricted" ? policy.rules : rules
  const choose = (mode: FirewallMode) => {
    if (policy.mode === "restricted") setRules(policy.rules)
    change(policyOf(mode, mode === "restricted" ? kept : []))
  }
  const setAll = (next: FirewallRule[]) => change(policyOf("restricted", next))
  return (
    <>
      {edit && (presetCatalog || !!presets?.length) && <PresetPicker catalog={presetCatalog ?? []} refs={presets ?? selected} policy={policy} edit={change} disabled={disabled} />}
      <ModeChoice mode={policy.mode} choose={choose} disabled={disabled || !edit} />
      <p className="text-sm" data-testid="firewall-effective">{effectiveText(policy)}</p>
      {policy.mode !== "offline" && <p className="text-xs text-muted-foreground">{DESTINATION_LIMIT}</p>}
      {policy.mode === "restricted" && (
        <section aria-labelledby={`${id}-rules`} className="flex flex-col gap-2">
          <h3 id={`${id}-rules`} className="text-sm font-medium">{ALLOWED_DESTINATIONS}</h3>
          <RuleList rules={policy.rules} disabled={disabled} remove={edit && ((index) => setAll(policy.rules.filter((_, at) => at !== index)))} />
          {edit && <RuleForm node={node} rules={policy.rules} add={setAll} disabled={disabled} />}
        </section>
      )}
      {!!policy.denied_hosts?.length && <BlockedWebsites hosts={policy.denied_hosts} />}
    </>
  )
}

/** Why the node refused a change, with the latest shown. */
export function RefusalNotice({ refusal, testId }: { refusal: ComputerRefusal; testId: string }) {
  return <Notice tone="danger" role="alert" data-testid={testId}><ServerText message={sentence(refusal.error)} /></Notice>
}
