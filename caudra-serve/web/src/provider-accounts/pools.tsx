import { useId, useRef, useState, type ReactNode } from "react"
import { ArrowRightIcon, LockIcon, PencilIcon, PinIcon, RotateCcwIcon, SaveIcon, Share2Icon } from "lucide-react"
import { Link } from "@tanstack/react-router"
import { cn } from "cn"

import { STRATEGIES, type ProviderAccount, type ProviderAccounts, type ProviderAccountPool } from "@/provider-accounts/api"
import {
  ACROSS_DETAIL,
  ACROSS_OFF,
  acrossProblem,
  AUTO,
  effectiveSelection,
  FALLBACK_DETAIL,
  FALLBACK_LABEL,
  firstPin,
  fixedInOrder,
  HUB_ORDER,
  LEND_ONLY_ORDER,
  lockedText,
  NEXT_UP_DETAIL,
  nextUpText,
  partlySavedText,
  pinnable,
  PINNED,
  pinnedBy,
  pinOf,
  PREFER_LABEL,
  storedSelection,
  STRATEGY_LABELS,
  SWITCH_LABEL,
  THRESHOLDS_DETAIL,
  thresholdProblem,
  UNLISTED_ORDER,
  type PoolDraft,
  canSetLendOnly,
  NOT_SAVED_HERE,
  useOnHubLabel,
} from "@/provider-accounts/pool"
import { USE_ON_HUB } from "@/env/text"
import { HUB_PROVIDERS, RENAME_PROVIDER_ACCOUNT, renameLabel } from "@/provider-accounts/rename"
import { providerAccountName, providerAccountStates, LEND_ONLY, loginEndDate, readingAge } from "@/provider-accounts/usage"
import { strategyOperation } from "@/bulk/apply"
import { APPLY_TO_OTHERS } from "@/bulk/words"
import { useProviderAccountsEditor, type ProviderAccountsEditor } from "@/headless/use-provider-accounts-editor"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { QuotaWindowRow } from "#web/provider-accounts/quota-bar"
import { AttentionMark } from "#web/attention/context"
import { FOCUSED_RING, useQuotaFocusAccount, useQuotaFocusPool } from "#web/attention/quota-focus"
import { BulkApply } from "#web/bulk/bulk-apply"
import { ReorderList } from "#web/provider-accounts/reorder-list"
import { RenameProviderAccountDialog } from "#web/provider-accounts/rename-dialog"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from "#web/components/ui/card"
import { Checkbox } from "#web/components/ui/checkbox"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Slider } from "#web/components/ui/slider"
import { Switch } from "#web/components/ui/switch"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { HelpButton, type HelpTopic } from "#web/docs/help-button"
import { DISCARD, RELOAD, SAVE, unsaved } from "#web/settings/save-words"
import { listedNodes, useApp } from "@/store"

export const SELECTION = "Selection"
export const PINNED_PROVIDER_ACCOUNT = "Pinned account"
export const STRATEGY = "How Auto chooses"
export const THRESHOLDS = "When a conversation moves"
export const ORDER = "Order"
export const ACROSS = "Across providers"
export const ACROSS_ORDER = "Providers to move across"
export const THRESHOLD_SLIDER = "Thresholds"
export const SAVE_BEFORE_APPLYING = "Save or discard your changes first. Pins and account order stay as each node has them."
export const APPLY_STRATEGY_DETAIL = "Copies how Auto chooses and when a conversation moves. Pins and account order stay as each node has them."
const MAX_PERCENT = 100
const STATE_TONES: Record<ProviderAccount["state"], PillTone> = { healthy: "ok", low: "warn", spent: "error", signed_out: "muted", hub_unreachable: "warn" }
const SEGMENT = "px-3 text-muted-foreground data-[state=on]:bg-primary data-[state=on]:text-primary-foreground pointer-coarse:min-h-11"

/** A heading for one group of a card's choices, with a help button that opens its docs. */
function Group({ title, topic, id, children }: { title: string; topic: HelpTopic; id: string; children: ReactNode }) {
  return (
    <section aria-labelledby={id} className="flex flex-col gap-2">
      <div className="flex items-center gap-1">
        <h4 id={id} className="text-sm font-medium">{title}</h4>
        <HelpButton topic={topic} label={title} className="size-6 pointer-coarse:size-11" />
      </div>
      {children}
    </section>
  )
}

/** What a provider's card shows of its definition: lines under its name, and the buttons that change it. */
export interface PoolDefinition {
  details: ReactNode
  actions: ReactNode
}

/** A provider's card, bound to the page's unsaved changes. */
export type PoolCardSlot = (provider: ProviderAccountPool, definition?: PoolDefinition) => ReactNode

/**
 * Every provider's card and the providers to move across, which the page saves together as node settings are, from
 * a bar that holds the unsaved changes. A reorder or a threshold is often tried a few times before it is right, and one
 * save sends them as one change. `children` places the cards among what else the page lists, each card once, told
 * whether the page holds unsaved changes. `renamed` hears each account the node renamed.
 */
export function ProviderAccountPools({ node, providerAccounts, reload, renamed = () => {}, children = (card) => providerAccounts?.providers.map((provider) => card(provider)) }: { node: NodeId; providerAccounts: ProviderAccounts | null; reload: () => Promise<void>; renamed?: () => void; children?: (card: PoolCardSlot, unsaved: boolean) => ReactNode }) {
  const editor = useProviderAccountsEditor(node, providerAccounts, reload)
  const card: PoolCardSlot = (provider, definition) => <PoolCard key={provider.provider} node={node} provider={provider} editor={editor} definition={definition} renamed={renamed} />
  return (
    <div className="flex flex-col gap-4" data-testid="provider-account-pools">
      <fieldset disabled={editor.saving} aria-busy={editor.saving} className="m-0 flex min-w-0 flex-col gap-4 border-0 p-0">
        {children(card, editor.changes > 0)}
        {providerAccounts && providerAccounts.providers.length > 1 && <AcrossCard providerAccounts={providerAccounts} editor={editor} />}
      </fieldset>
      <SaveBar node={node} editor={editor} />
    </div>
  )
}

function PoolCard({ node, provider, editor, definition, renamed }: { node: NodeId; provider: ProviderAccountPool; editor: ProviderAccountsEditor; definition?: PoolDefinition; renamed: () => void }) {
  const [renaming, setRenaming] = useState<string | null>(null)
  const draft = editor.draft(provider)
  const edit = (change: Partial<PoolDraft>) => editor.edit(provider, change)
  const ids = useId()
  const thresholds = { switch_below: draft.switchBelow, prefer_below: draft.preferBelow }
  const problem = thresholdProblem(draft)
  const byName = new Map(provider.accounts.map((providerAccount) => [providerAccount.name, providerAccount]))
  const pinned = draft.selection !== AUTO
  const useHere = editor.saving ? undefined : editor.useHere
  const focus = useQuotaFocusPool(provider.provider)
  const row = (providerAccount: ProviderAccount, note?: string) => (
    <ProviderAccountRow node={node} provider={provider.provider} providerAccount={providerAccount} thresholds={thresholds} draft={draft} edit={edit} note={note}
      hub={node === SELF_NODE && providerAccount.hub_provider_account === undefined} useHere={useHere && ((on) => useHere(provider.provider, providerAccount.name, on))}
      rename={editor.rename && providerAccount.orderable === true ? () => setRenaming(providerAccount.name) : undefined} />
  )
  const nameOf = (providerAccount: string) => {
    const listed = byName.get(providerAccount)
    return listed ? providerAccountName(listed) : providerAccount
  }
  const selectionName = (selection: string) => {
    if (selection === AUTO) return "Auto"
    const providerAccount = pinnedBy(provider, selection)
    return providerAccount ? providerAccountName(providerAccount) : selection
  }
  return (
    <Card role="region" aria-label={provider.name} data-testid="provider-pool" data-provider={provider.provider} className={cn("relative gap-4 overflow-clip [--sticky-surface:var(--card)]", focus.focused && FOCUSED_RING)} {...focus.attributes}>
      <Sticky className="-mt-1 -mb-4 py-1">
        <CardHeader>
          <CardTitle className="flex flex-wrap items-center gap-2 text-base">{provider.name}<AttentionMark path={`pool:${node}:${provider.provider}`} /></CardTitle>
          <CardAction className="flex flex-wrap items-center justify-end gap-2">
            {provider.auto ? (
              <StatusPill size="sm" tone={provider.next?.exhausted ? "warn" : "busy"} icon={ArrowRightIcon} label={nextUpText(provider.next, nameOf)} data-testid="next-up" />
            ) : (
              <StatusPill size="sm" icon={PinIcon} label={`${PINNED}: ${selectionName(effectiveSelection(provider))}`} data-testid="next-up" />
            )}
            {definition?.actions}
          </CardAction>
        </CardHeader>
      </Sticky>
      <CardHeader>
        {definition && <div className="flex min-w-0 flex-col text-xs text-muted-foreground">{definition.details}</div>}
        {provider.auto && <CardDescription className="text-xs">{NEXT_UP_DETAIL}</CardDescription>}
      </CardHeader>
      <CardContent className="flex flex-col gap-5">
        {focus.note}
        {provider.locked_by && (
          <Notice tone="warning" data-testid="locked-by">
            {lockedText(provider.locked_by, selectionName(effectiveSelection(provider)), selectionName(storedSelection(provider)))}
          </Notice>
        )}
        <Group title={SELECTION} topic="provider-account-selection" id={`${ids}-selection`}>
          <div className="flex flex-wrap items-center gap-2">
            <ToggleGroup
              className="isolate" type="single" variant="outline" size="sm" spacing={0} aria-labelledby={`${ids}-selection`} value={pinned ? PINNED : AUTO}
              onValueChange={(chosen) => {
                if (chosen === AUTO) edit({ selection: AUTO })
                else if (chosen === PINNED && !pinned) edit({ selection: firstPin(provider) ?? AUTO })
              }}
            >
              <ToggleGroupItem value={AUTO} className={SEGMENT} data-testid="selection-auto">Auto</ToggleGroupItem>
              <ToggleGroupItem value={PINNED} className={SEGMENT} disabled={pinnable(provider).length === 0} data-testid="selection-pinned">{PINNED}</ToggleGroupItem>
            </ToggleGroup>
            {pinned && (
              <Select value={draft.selection} onValueChange={(selection) => edit({ selection })}>
                <SelectTrigger size="sm" aria-label={PINNED_PROVIDER_ACCOUNT} className="min-w-40 pointer-coarse:min-h-11" data-testid="pinned-provider-account">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {pinnable(provider).map((providerAccount) => <SelectItem key={providerAccount.name} value={pinOf(providerAccount)}>{providerAccountName(providerAccount)}</SelectItem>)}
                </SelectContent>
              </Select>
            )}
          </div>
        </Group>
        <Group title={STRATEGY} topic="provider-account-strategies" id={`${ids}-strategy`}>
          <div role="radiogroup" aria-labelledby={`${ids}-strategy`} className="flex flex-col gap-1" data-testid="strategy">
            {STRATEGIES.map((strategy) => (
              <label key={strategy} className="flex min-h-8 cursor-pointer items-center gap-2 rounded-md px-1 text-sm hover:bg-accent/50 pointer-coarse:min-h-11">
                <input type="radio" name={`${ids}-strategy`} value={strategy} checked={draft.strategy === strategy} onChange={() => edit({ strategy })} className="size-4 accent-primary" />
                {STRATEGY_LABELS[strategy]}
              </label>
            ))}
          </div>
        </Group>
        <Group title={THRESHOLDS} topic="provider-account-thresholds" id={`${ids}-thresholds`}>
          <p className="text-xs text-muted-foreground">{THRESHOLDS_DETAIL}</p>
          <Slider
            min={0} max={MAX_PERCENT} step={1} minStepsBetweenThumbs={1} className="my-2 pointer-coarse:my-4" data-testid="threshold-slider"
            value={[sliderValue(draft.switchBelow, 0), sliderValue(draft.preferBelow, MAX_PERCENT)]}
            thumbLabels={[SWITCH_LABEL, PREFER_LABEL]} aria-label={THRESHOLD_SLIDER}
            onValueChange={([switchBelow, preferBelow]) => edit({ switchBelow: switchBelow!, preferBelow: preferBelow! })}
          />
          <div className="flex flex-wrap gap-x-6 gap-y-2">
            <Threshold id={`${ids}-prefer`} label={PREFER_LABEL} value={draft.preferBelow} invalid={problem !== null} onChange={(preferBelow) => edit({ preferBelow })} />
            <Threshold id={`${ids}-switch`} label={SWITCH_LABEL} value={draft.switchBelow} invalid={problem !== null} onChange={(switchBelow) => edit({ switchBelow })} />
          </div>
          {problem && <p role="alert" className="text-xs text-destructive" data-testid="thresholds-problem">{problem}</p>}
        </Group>
        <Group title={ORDER} topic="provider-account-strategies" id={`${ids}-order`}>
          <ReorderList
            name={`${provider.name} ${ORDER}`}
            items={draft.order.flatMap((name) => {
              const providerAccount = byName.get(name)
              return providerAccount ? [{ id: name, label: providerAccountName(providerAccount), content: row(providerAccount) }] : []
            })}
            onReorder={(order) => edit({ order })}
          />
          {fixedInOrder(provider).length > 0 && (
            <ul className="flex flex-col gap-2" aria-label={`${provider.name} accounts after the order`}>
              {fixedInOrder(provider).map((providerAccount) => (
                <li key={providerAccount.name} className="flex items-start gap-1" data-testid="fixed-provider-account">
                  <span className="mt-2 flex size-8 shrink-0 items-center justify-center text-muted-foreground pointer-coarse:size-11"><LockIcon aria-hidden className="size-4" /></span>
                  <div className="min-w-0 flex-1">
                    {row(providerAccount, providerAccount.hub_provider_account === undefined ? UNLISTED_ORDER : HUB_ORDER[draft.strategy])}
                  </div>
                </li>
              ))}
            </ul>
          )}
        </Group>
        <ApplyToOthers node={node} provider={provider} editor={editor} />
      </CardContent>
      <RenameProviderAccountDialog provider={provider} from={renaming} editor={editor} close={() => setRenaming(null)} renamed={renamed} />
    </Card>
  )
}

/** Copies the provider's strategy and thresholds, as saved, to other nodes. Shown once another node is paired. */
function ApplyToOthers({ node, provider, editor }: { node: NodeId; provider: ProviderAccountPool; editor: ProviderAccountsEditor }) {
  const others = useApp((state) => node !== SELF_NODE || listedNodes(state).some((listed) => listed.kind === "remote" && listed.revoked_at === null))
  const [open, setOpen] = useState(false)
  const opener = useRef<HTMLButtonElement>(null)
  const id = useId()
  if (!others) return null
  const unsavedHere = editor.changes > 0
  return (
    <div className="flex flex-wrap items-center gap-2 border-t pt-3">
      <p id={id} className="min-w-0 flex-1 basis-48 text-xs text-muted-foreground">{unsavedHere ? SAVE_BEFORE_APPLYING : APPLY_STRATEGY_DETAIL}</p>
      <Button ref={opener} size="sm" variant="outline" disabled={unsavedHere} aria-describedby={id} onClick={() => setOpen(true)} className="pointer-coarse:min-h-11" data-testid="strategy-apply-others">
        <Share2Icon />
        {APPLY_TO_OTHERS}
      </Button>
      <BulkApply start={strategyOperation(node, provider, editor.previous[provider.provider])} open={open} onOpenChange={setOpen} opener={opener} />
    </div>
  )
}

/** Where a slider thumb sits for a threshold being typed, `fallback` while the field is empty. */
const sliderValue = (value: number, fallback: number) => (Number.isFinite(value) ? Math.min(MAX_PERCENT, Math.max(0, value)) : fallback)

function Threshold({ id, label, value, invalid, onChange }: { id: string; label: string; value: number; invalid: boolean; onChange: (value: number) => void }) {
  return (
    <div className="flex items-center gap-2">
      <Label htmlFor={id} className="text-sm font-normal">{label}</Label>
      <Input
        id={id} type="number" inputMode="numeric" min={0} max={100} step={1} aria-invalid={invalid} className="w-20 pointer-coarse:min-h-11"
        value={Number.isNaN(value) ? "" : String(value)} onChange={(event) => onChange(event.target.value === "" ? Number.NaN : Number(event.target.value))}
      />
      <span className="text-sm text-muted-foreground">% left</span>
    </div>
  )
}

/** One account: its state, plan and reading, its windows against the thresholds being edited, the switch that lets
 * a saved key take over, and `rename` for one the node can rename. */
function ProviderAccountRow({ node, provider, providerAccount, thresholds, draft, edit, note, hub, useHere, rename }: { node: NodeId; provider: string; providerAccount: ProviderAccount; thresholds: { switch_below: number; prefer_below: number }; draft: PoolDraft; edit: (change: Partial<PoolDraft>) => void; note?: string; hub: boolean; useHere?: (on: boolean) => void; rename?: () => void }) {
  const name = providerAccountName(providerAccount)
  const switchId = useId()
  const focus = useQuotaFocusAccount(provider, name)
  const fallback = draft.fallback[providerAccount.name]
  const saved = canSetLendOnly(providerAccount)
  const reason = providerAccount.lend_only ? LEND_ONLY_ORDER : note
  return (
    <div className={cn("flex flex-col gap-1.5 rounded-xl border bg-card px-3 py-2", providerAccount.lend_only && "text-muted-foreground opacity-70", focus.focused && FOCUSED_RING)} data-testid="pool-provider-account" {...focus.attributes}>
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span className="font-medium break-words">{name}</span>
        <StatusPill size="sm" tone={STATE_TONES[providerAccount.state]} label={providerAccountStates[providerAccount.state]} />
        <AttentionMark path={`account:${node}:${provider}:${name}`} />
        {draft.selection === pinOf(providerAccount) && <StatusPill size="sm" icon={PinIcon} label={PINNED} />}
        {providerAccount.kind === "api_key" && <Badge variant="outline" className="text-muted-foreground">Key</Badge>}
        {providerAccount.lend_only && <StatusPill size="sm" label={LEND_ONLY} data-testid="pool-lend-only" />}
        <span className="ml-auto text-xs text-muted-foreground">{[providerAccount.plan, loginEndDate(providerAccount), readingAge(providerAccount.reading_age_secs)].filter(Boolean).join(" · ")}</span>
        {rename && (
          <Button type="button" size="icon-sm" variant="ghost" className="pointer-coarse:size-11" aria-label={renameLabel(name)} title={RENAME_PROVIDER_ACCOUNT} onClick={rename} data-testid="rename-provider-account" data-name={providerAccount.name}>
            <PencilIcon />
          </Button>
        )}
      </div>
      {reason && <p className="text-xs text-muted-foreground">{reason}</p>}
      {hub && <div className="flex flex-wrap items-center gap-2">
        <Checkbox id={`${switchId}-hub`} data-testid="pool-use-here" aria-label={useOnHubLabel(name)} checked={providerAccount.lend_only !== true} disabled={!useHere || !saved} aria-describedby={!saved ? `${switchId}-fixed` : undefined} onCheckedChange={(on) => useHere?.(on === true)} />
        <Label htmlFor={`${switchId}-hub`}>{USE_ON_HUB}</Label>
        {!saved && <span id={`${switchId}-fixed`} className="text-xs text-muted-foreground">{NOT_SAVED_HERE}</span>}
      </div>}
      {focus.note}
      {providerAccount.windows.map((window) => (
        <QuotaWindowRow key={window.label} providerAccount={name} label={window.label} used={window.used_percent} resetsAt={window.resets_at} thresholds={thresholds} ticks limiting={focus.window === window.label} />
      ))}
      {fallback !== undefined && (
        <div className="flex items-start gap-2 pt-1">
          <Switch id={switchId} checked={fallback} onCheckedChange={(on) => edit({ fallback: { ...draft.fallback, [providerAccount.name]: on } })} data-testid="fallback" />
          <div className="flex flex-col">
            <Label htmlFor={switchId} className="text-sm font-normal">{FALLBACK_LABEL}</Label>
            <span className="text-xs text-muted-foreground">{FALLBACK_DETAIL}</span>
          </div>
          <HelpButton topic="provider-account-fallback" label={FALLBACK_LABEL} className="ml-auto size-6 pointer-coarse:size-11" />
        </div>
      )}
    </div>
  )
}

/** The providers Auto moves a conversation across once one runs out, in order, and the ones it leaves alone. */
function AcrossCard({ providerAccounts, editor }: { providerAccounts: ProviderAccounts; editor: ProviderAccountsEditor }) {
  const id = useId()
  const names = new Map(providerAccounts.providers.map((provider) => [provider.provider, provider.name]))
  const nameOf = (provider: string) => names.get(provider) ?? provider
  const chosen = editor.across
  const left = providerAccounts.providers.map((provider) => provider.provider).filter((provider) => !chosen.includes(provider))
  const problem = acrossProblem(chosen)
  return (
    <Card role="region" aria-labelledby={id} data-testid="across-providers" className="relative gap-3 overflow-clip [--sticky-surface:var(--card)]">
      <Sticky className="-mt-1 -mb-1.25 py-1">
        <CardHeader>
          <CardTitle id={id} className="flex items-center gap-1 text-base">
            {ACROSS}
            <HelpButton topic="provider-account-across" label={ACROSS} className="size-6 pointer-coarse:size-11" />
          </CardTitle>
        </CardHeader>
      </Sticky>
      <CardContent className="flex flex-col gap-3">
        <p className="text-xs text-muted-foreground">{ACROSS_DETAIL}</p>
        {chosen.length === 0 && <p className="text-sm text-muted-foreground" data-testid="across-off">{ACROSS_OFF}</p>}
        <ReorderList
          name={ACROSS_ORDER}
          items={chosen.map((provider) => ({
            id: provider,
            label: nameOf(provider),
            content: <AcrossRow label={nameOf(provider)} included onChange={() => editor.editAcross(chosen.filter((kept) => kept !== provider))} />,
          }))}
          onReorder={editor.editAcross}
        />
        {left.length > 0 && (
          <ul className="flex flex-col gap-1">
            {left.map((provider) => (
              <li key={provider} className="pl-9 pointer-coarse:pl-12">
                <AcrossRow label={nameOf(provider)} included={false} onChange={() => editor.editAcross([...chosen, provider])} />
              </li>
            ))}
          </ul>
        )}
        {problem && <p role="alert" className="text-xs text-destructive" data-testid="across-problem">{problem}</p>}
      </CardContent>
    </Card>
  )
}

function AcrossRow({ label, included, onChange }: { label: string; included: boolean; onChange: () => void }) {
  const id = useId()
  return (
    <div className="flex min-h-8 items-center gap-2 rounded-xl border bg-card px-3 py-1.5 pointer-coarse:min-h-11">
      <Checkbox id={id} checked={included} onCheckedChange={onChange} className="pointer-coarse:size-5" />
      <Label htmlFor={id} className="text-sm font-normal">{label}</Label>
    </div>
  )
}

/** The unsaved changes and what the last save did, held at the bottom of the page while there are any, as on a node's
 * settings pages. */
function SaveBar({ node, editor }: { node: NodeId; editor: ProviderAccountsEditor }) {
  const { changes, failure, notice, saving } = editor
  if (changes === 0 && !failure && !notice) return null
  return (
    <div className="sticky bottom-0 z-10 -mx-1 flex flex-col gap-2 bg-background/95 px-1 pt-2 pb-[max(0.5rem,env(safe-area-inset-bottom))] backdrop-blur supports-backdrop-filter:bg-background/80" data-testid="provider-accounts-save-bar">
      {failure &&
        (failure.kind === "stale" ? (
          <Notice tone="warning" data-testid="provider-accounts-conflict" action={<Button size="sm" variant="outline" onClick={editor.reload} className="pointer-coarse:min-h-11">{RELOAD}</Button>}>
            {failure.message}
            {failure.saved && <span className="block" data-testid="provider-accounts-partly-saved">{partlySavedText(failure.saved)}</span>}
          </Notice>
        ) : failure.kind === "lending_kept" ? (
          <Notice tone="warning" data-testid="provider-accounts-lending-kept" action={node === SELF_NODE && <Button size="sm" variant="outline" asChild className="pointer-coarse:min-h-11"><Link to="/hub/providers">{HUB_PROVIDERS}</Link></Button>}>
            {failure.message}
          </Notice>
        ) : (
          <Notice tone="danger" data-testid="provider-accounts-error">
            {failure.message}
            {failure.saved && <span className="block" data-testid="provider-accounts-partly-saved">{partlySavedText(failure.saved)}</span>}
          </Notice>
        ))}
      {notice && <Notice tone="info" data-testid="provider-accounts-saved">{notice}</Notice>}
      {changes > 0 && (
        <div className="flex flex-wrap items-center gap-2 rounded-xl border bg-card p-2 pl-3 shadow-sm">
          <span className="text-sm font-medium" role="status">{unsaved(changes)}</span>
          <Button size="sm" variant="ghost" disabled={saving} onClick={editor.discard} className="ml-auto pointer-coarse:min-h-11" data-testid="provider-accounts-discard">
            <RotateCcwIcon />{DISCARD}
          </Button>
          <Button size="sm" disabled={saving || editor.invalid} onClick={() => void editor.save()} className="pointer-coarse:min-h-11" data-testid="provider-accounts-save">
            <SaveIcon />{SAVE}
            <Badge variant="secondary">{changes}</Badge>
          </Button>
        </div>
      )}
    </div>
  )
}
