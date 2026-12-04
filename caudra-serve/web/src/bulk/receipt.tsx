import { useEffect, useId, useState } from "react"
import { ChevronDownIcon, XIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { PagedList } from "#web/components/surfaces/pager"
import { Button } from "#web/components/ui/button"
import { NOT_SENT_DETAIL, OUTCOME_LABELS, RECEIPT_KEY, receiptText, settledOutcome, UNKNOWN_DETAIL, type Receipt } from "@/bulk/outcomes"
import { HIDE_NODES, SHOW_NODES } from "@/bulk/words"

export const LAST_APPLY = "Last apply"
export const DISMISS = "Dismiss"
export const RECEIPT_PAGES = "Pages of the last apply"
export const RECEIPT_NAMES: Record<Receipt["kind"], string> = { setting: "Settings", strategy: "Providers" }

/** The pages' receipts, told each time a run's receipt changes. */
const listeners = new Set<() => void>()

/** Keeps how a run stands in this tab, names and outcomes only, so a reload mid-run still shows how far it got. */
export function writeReceipt(receipt: Receipt) {
  try {
    sessionStorage.setItem(RECEIPT_KEY, JSON.stringify(receipt))
  } catch {
    // A tab that cannot keep it shows the results only while the dialog is open.
  }
  for (const listener of listeners) listener()
}

function readReceipt(): Receipt | null {
  try {
    const kept = sessionStorage.getItem(RECEIPT_KEY)
    return kept === null ? null : (JSON.parse(kept) as Receipt)
  } catch {
    return null
  }
}

/** The last run of this tab, as it goes on, until dismissed: a line of counts, and on request each node's outcome. */
export function BulkReceipt() {
  const [receipt, setReceipt] = useState<Receipt | null>(readReceipt)
  const [open, setOpen] = useState(false)
  const id = useId()
  useEffect(() => {
    const listener = () => setReceipt(readReceipt())
    listeners.add(listener)
    return () => void listeners.delete(listener)
  }, [])
  if (receipt === null) return null
  const nodes = receipt.nodes.map((node) => ({ label: node.label, outcome: settledOutcome(node.outcome) }))
  const notes = [nodes.some((node) => node.outcome === "not_sent") && NOT_SENT_DETAIL, nodes.some((node) => node.outcome === "unknown") && UNKNOWN_DETAIL].filter((note): note is string => note !== false)
  const dismiss = () => {
    sessionStorage.removeItem(RECEIPT_KEY)
    setReceipt(null)
  }
  return (
    <Notice tone="info" data-testid="bulk-apply-receipt" action={<Button size="icon-sm" variant="ghost" aria-label={DISMISS} onClick={dismiss} className="pointer-coarse:size-11"><XIcon /></Button>}>
      <div className="flex flex-col gap-1.5">
        <span><span className="font-medium">{LAST_APPLY}</span> · {receiptText(receipt)}</span>
        {notes.map((note) => <span key={note} className="text-xs text-muted-foreground">{note}</span>)}
        <Button size="xs" variant="link" aria-expanded={open} aria-controls={id} onClick={() => setOpen(!open)} className="self-start px-0 pointer-coarse:min-h-11" data-testid="bulk-apply-receipt-toggle">
          {open ? HIDE_NODES : SHOW_NODES}
          <ChevronDownIcon aria-hidden className={open ? "rotate-180" : undefined} />
        </Button>
        <div id={id} hidden={!open}>
          {open && (
            <p className="pb-1.5 text-xs break-words" data-testid="bulk-apply-receipt-names">
              <span className="font-medium">{RECEIPT_NAMES[receipt.kind]}:</span> {receipt.names.join(", ")}
            </p>
          )}
          {open && (
            <PagedList
              items={nodes.map((node, index) => ({ ...node, index }))}
              label={RECEIPT_PAGES}
              className="flex flex-col"
              render={(node) => (
                <li key={node.index} className="flex flex-wrap justify-between gap-x-3 py-0.5 text-xs" data-testid="bulk-apply-receipt-node" data-outcome={node.outcome}>
                  <span className="break-words">{node.label}</span>
                  <span className="text-muted-foreground">{OUTCOME_LABELS[node.outcome]}</span>
                </li>
              )}
            />
          )}
        </div>
      </div>
    </Notice>
  )
}
