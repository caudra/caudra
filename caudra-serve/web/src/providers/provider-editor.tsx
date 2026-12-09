import { lazy, Suspense, useState } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader } from "#web/components/ui/dialog"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { DialogHelpTitle } from "#web/docs/help-button"
import { ProviderForm } from "#web/providers/provider-form"
import type { ProviderManager } from "@/headless/use-providers"
import type { Provider } from "@/providers/api"
import { fromDefinition, originReview, rebaseDraft, toBody } from "@/providers/form"
import { definedBy, P } from "@/providers/text"

const Toml = lazy(() => import("#web/composer/paste-editor-body").then((m) => ({ default: m.PasteEditorBody })))
const textOf = (entry: Provider) => entry.toml ?? `[${entry.slug}]\n`
type Tab = "form" | "toml"

export function ProviderEditor({ manager, entry, close, saved }: { manager: ProviderManager; entry: Provider; close: () => void; saved: () => void }) {
  const broken = entry.written && !entry.definition
  const [tab, setTab] = useState<Tab>(broken ? "toml" : "form")
  const [draft, setDraft] = useState(() => fromDefinition(entry.definition))
  const [toml, setToml] = useState(() => textOf(entry))
  const [generation, resetEditor] = useState(0)
  const [reviewToml, setReviewToml] = useState(false)
  const [confirm, setConfirm] = useState<Tab | "close" | null>(null)
  const [keepCredentials, setKeepCredentials] = useState(false)
  const base = fromDefinition(entry.definition)
  const dirty = tab === "toml" ? toml !== textOf(entry) : JSON.stringify(draft) !== JSON.stringify(base)
  const readOnly = !manager.data?.writable || entry.kind === "hub_defined"
  const originBlocked = tab === "form" && originReview(entry, draft).blocked
  const reset = () => { setDraft(base); setToml(textOf(entry)); setReviewToml(false); setKeepCredentials(false); resetEditor((n) => n + 1); manager.clearError() }
  const go = (to: Tab | "close") => {
    reset(); setConfirm(null)
    if (to === "close") close()
    else setTab(to)
  }
  const request = (to: Tab | "close") => { if (!manager.busy) { if (dirty) setConfirm(to); else go(to) } }
  const save = async () => {
    if (!manager.data || readOnly || originBlocked) return
    const done = tab === "toml" ? await manager.saveToml(entry.slug, toml, keepCredentials) : await manager.save(entry.slug, toBody(draft, manager.data.schema, entry))
    if (done) saved()
  }
  const reload = async () => {
    const list = await manager.reload()
    const fresh = list?.providers.find((p) => p.slug === entry.slug)
    if (!fresh) return
    setDraft(rebaseDraft(base, draft, fromDefinition(fresh.definition)))
    if (tab !== "toml" || !dirty) { setToml(textOf(fresh)); resetEditor((n) => n + 1) }
    else setReviewToml(textOf(fresh) !== textOf(entry))
    if (!fresh.definition && fresh.written) setTab("toml")
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open) request("close") }}>
      <DialogContent className="sm:max-w-4xl" data-testid="provider-editor">
        <DialogHeader>
          <DialogHelpTitle topic="providers-editor">{entry.display_name}</DialogHelpTitle>
          <DialogDescription>{entry.kind === "hub_defined" ? definedBy(entry.hub) : entry.slug}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <Tabs value={tab} onValueChange={(v) => request(v === "form" ? "form" : "toml")} activationMode="manual">
            <TabsList>
              <TabsTrigger value="form" disabled={broken || manager.busy}>{P.form}</TabsTrigger>
              <TabsTrigger value="toml" disabled={manager.busy || (entry.kind === "hub_defined" && !entry.toml)}>{P.toml}</TabsTrigger>
            </TabsList>
            {entry.problems.map((p) => <Notice key={p} tone="warning">{p}</Notice>)}
            <TabsContent value="form">
              {manager.data && <ProviderForm key={generation} entry={entry} schema={manager.data.schema} draft={draft} change={setDraft} readOnly={readOnly || manager.busy} />}
            </TabsContent>
            <TabsContent value="toml" className="flex min-h-64 flex-col">
              {reviewToml && <Notice tone="warning">{P.reviewToml}</Notice>}
              <Suspense fallback={null}><Toml key={generation} label={P.toml} path="providers.toml" value={toml} onChange={readOnly ? undefined : (text) => { setToml(text); setKeepCredentials(false) }} /></Suspense>
              {(manager.keysElsewhere || keepCredentials) && !readOnly && <label className="mt-2 flex items-center gap-2 text-sm"><Checkbox checked={keepCredentials} onCheckedChange={(on) => setKeepCredentials(on === true)} />{P.keepCredentials}</label>}
            </TabsContent>
          </Tabs>
        </DialogBody>
        {manager.error && <Notice role="alert" tone="danger" action={manager.stale && <Button variant="outline" disabled={manager.busy} onClick={() => void reload()}>{P.reload}</Button>}>{manager.error}</Notice>}
        <DialogFooter>
          {readOnly ? <Button variant="outline" onClick={close}>{P.close}</Button> : <>
            <Button disabled={!dirty || manager.busy} variant="outline" onClick={reset}>{P.revert}</Button>
            <Button disabled={!dirty || originBlocked || manager.stale || manager.busy} onClick={() => void save()}>{P.save}</Button>
          </>}
        </DialogFooter>
        <ConfirmAction open={confirm !== null} onOpenChange={(open) => { if (!open) setConfirm(null) }} title={P.discard} detail={P.discardDetail} confirm={P.confirmDiscard} onConfirm={() => confirm && go(confirm)} />
      </DialogContent>
    </Dialog>
  )
}
