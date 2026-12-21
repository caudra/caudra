import { useId, useState } from "react"
import { ChevronDownIcon, SaveIcon, Trash2Icon, WifiOffIcon } from "lucide-react"

import { modeText, OFFLINE_POLICY, widerConsent, widens, type FirewallPolicy, type PresetRef } from "@/computers/firewall"
import { NETWORK, OFFLINE, OFFLINE_DETAIL } from "@/computers/launches"
import { MAX_SHORTCUT_NAME, NO_SHORTCUT, REMOVE_SHORTCUT, SAVE_SHORTCUT, SHORTCUT, SHORTCUT_FRESH, SHORTCUT_HINT, SHORTCUT_NAME, SHORTCUT_NAME_PROBLEM, type LaunchShortcut } from "@/computers/shortcuts"
import type { NodeId } from "@/lib/node"
import { useNodeFirewalls } from "@/headless/use-firewalls"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Field } from "#web/env/env-sections"
import { PolicyEditor, type EditPolicy } from "./firewall-rules"

const NONE = ""

export function useStartingFirewall(node: NodeId, initial: FirewallPolicy | null, scope: unknown[], disabled: boolean) {
  const { catalog, error } = useNodeFirewalls(node, initial !== null)
  const available = initial !== null && !error && catalog?.state === "ready" && !!catalog.presets
  const [firewall, setFirewall] = useState<FirewallPolicy | null>(null)
  const [presets, setPresets] = useState<PresetRef[]>([])
  const [confirmed, setConfirmed] = useState<string | null>(null)
  const review = JSON.stringify([node, scope, firewall, presets])
  const ready = !firewall || (available && (!widens(OFFLINE_POLICY, firewall) || confirmed === review))
  const editor = available ? (
    <LaunchNetwork
      node={node}
      firewalls
      policy={firewall ?? initial}
      presets={presets}
      choose={(next, refs) => { setFirewall(next); setPresets(refs ?? []); setConfirmed(null) }}
      consented={firewall ? confirmed === review : null}
      consent={(given) => setConfirmed(given ? review : null)}
      disabled={disabled}
    />
  ) : firewall && <Notice tone="warning">This machine cannot confirm the selected firewall. Reopen the dialog to check its network settings.</Notice>
  return { firewall, ready, editor }
}

export function LaunchNetwork({ node, policy, presets, choose, consented, consent, firewalls, disabled }: {
  node: NodeId
  policy: FirewallPolicy
  presets: PresetRef[]
  choose: EditPolicy
  consented: boolean | null
  consent: (given: boolean) => void
  firewalls: boolean
  disabled: boolean
}) {
  if (!firewalls) {
    return (
      <div className="flex flex-col gap-1 text-sm">
        <span className="font-medium">{NETWORK}</span>
        <span className="flex items-start gap-2 rounded-lg border p-2.5" data-testid="disposable-network">
          <WifiOffIcon aria-hidden className="mt-0.5 size-4 shrink-0" />
          <span className="flex min-w-0 flex-col gap-0.5">
            <span className="font-medium">{OFFLINE}</span>
            <span className="text-xs text-muted-foreground">{OFFLINE_DETAIL}</span>
          </span>
        </span>
      </div>
    )
  }
  return (
    <div className="flex flex-col gap-2">
      <Collapsible defaultOpen={consented !== null && (policy.mode !== "offline" || presets.length > 0)}>
        <CollapsibleTrigger className="group flex min-h-8 w-full items-center gap-1 rounded-md text-left text-sm focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11" data-testid="disposable-network">
          <ChevronDownIcon aria-hidden className="size-4 shrink-0 transition-transform group-data-[state=open]:rotate-180 motion-reduce:transition-none" />
          <span className="font-medium">{NETWORK}</span>
          <span className="min-w-0 truncate text-muted-foreground" data-testid="disposable-network-mode">{modeText(policy)}</span>
        </CollapsibleTrigger>
        <CollapsibleContent className="flex flex-col gap-3 pt-2">
          <PolicyEditor node={node} policy={policy} presets={presets} edit={choose} disabled={disabled} />
          {consented !== null && widens(OFFLINE_POLICY, policy) && (
            <label className="flex min-h-11 shrink-0 items-start gap-2 rounded-lg border border-amber-500/30 bg-amber-500/5 p-2.5 text-sm">
              <Checkbox className="mt-0.5" checked={consented} disabled={disabled} onCheckedChange={(checked) => consent(checked === true)} data-testid="disposable-network-consent" />
              {widerConsent(policy)}
            </label>
          )}
        </CollapsibleContent>
      </Collapsible>
    </div>
  )
}

/** The shortcuts this browser keeps, one of which fills the sheet in, and the button that removes the chosen one. */
export function ShortcutPicker({ shortcuts, chosen, pick, remove, disabled }: { shortcuts: LaunchShortcut[]; chosen: string | null; pick: (shortcut: LaunchShortcut | null) => void; remove: (name: string) => void; disabled: boolean }) {
  const id = useId()
  if (shortcuts.length === 0) return null
  return (
    <div className="flex flex-col gap-1 text-sm">
      <span id={`${id}-label`} className="font-medium">{SHORTCUT}</span>
      <div className="flex items-center gap-2">
        <Select value={chosen ?? NONE} disabled={disabled} onValueChange={(name) => pick(shortcuts.find((shortcut) => shortcut.name === name) ?? null)}>
          <SelectTrigger aria-labelledby={`${id}-label`} aria-describedby={`${id}-hint`} className="min-w-0 flex-1 pointer-coarse:min-h-11" data-testid="disposable-shortcut"><SelectValue placeholder={NO_SHORTCUT} /></SelectTrigger>
          <SelectContent>
            {shortcuts.map((shortcut) => <SelectItem key={shortcut.name} value={shortcut.name} className="pointer-coarse:min-h-11">{shortcut.name}</SelectItem>)}
          </SelectContent>
        </Select>
        {chosen && (
          <Button type="button" variant="ghost" size="icon-sm" className="pointer-coarse:size-11" aria-label={REMOVE_SHORTCUT} title={REMOVE_SHORTCUT} disabled={disabled} onClick={() => remove(chosen)} data-testid="disposable-shortcut-remove">
            <Trash2Icon />
          </Button>
        )}
      </div>
      <span id={`${id}-hint`} className="text-xs text-muted-foreground">{SHORTCUT_FRESH}</span>
    </div>
  )
}

/** Names what the sheet holds now and keeps it as a shortcut in this browser. */
export function SaveShortcut({ save, disabled }: { save: (name: string) => void; disabled: boolean }) {
  const id = useId()
  const [name, setName] = useState("")
  const typed = name.trim()
  const problem = name !== "" && (typed === "" || typed.length > MAX_SHORTCUT_NAME) ? SHORTCUT_NAME_PROBLEM : null
  return (
    <Collapsible>
      <CollapsibleTrigger className="group flex min-h-8 items-center gap-1 rounded-md text-sm text-muted-foreground hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11" data-testid="disposable-save-shortcut">
        <ChevronDownIcon aria-hidden className="size-4 shrink-0 transition-transform group-data-[state=open]:rotate-180 motion-reduce:transition-none" />
        {SAVE_SHORTCUT}
      </CollapsibleTrigger>
      <CollapsibleContent className="grid gap-2 pt-2 sm:grid-cols-[1fr_auto] sm:items-start">
        <Field id={`${id}-name`} label={SHORTCUT_NAME} hint={SHORTCUT_HINT} problem={problem}>
          <Input id={`${id}-name`} value={name} autoComplete="off" disabled={disabled} aria-invalid={problem !== null} aria-describedby={`${id}-name-hint`} onChange={(event) => setName(event.target.value)} className="pointer-coarse:min-h-11" data-testid="disposable-shortcut-name" />
        </Field>
        <Button
          type="button"
          variant="outline"
          disabled={disabled || typed === "" || problem !== null}
          className="pointer-coarse:min-h-11 sm:mt-6"
          onClick={() => {
            save(typed)
            setName("")
          }}
          data-testid="disposable-shortcut-save"
        >
          <SaveIcon aria-hidden />
          {SAVE_SHORTCUT}
        </Button>
      </CollapsibleContent>
    </Collapsible>
  )
}
