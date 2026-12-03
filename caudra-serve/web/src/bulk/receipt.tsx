import { useEffect, useState } from "react"
import { XIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { RECEIPT_KEY, receiptText, type Receipt } from "@/bulk/outcomes"

export const LAST_APPLY = "Last apply"
export const DISMISS = "Dismiss"

/** Keeps how a run stands in this tab, names and outcomes only, so a reload mid-run still shows how far it got. */
export function writeReceipt(receipt: Receipt) {
  try {
    sessionStorage.setItem(RECEIPT_KEY, JSON.stringify(receipt))
  } catch {
    // A tab that cannot keep it shows the results only while the dialog is open.
  }
}

function readReceipt(): Receipt | null {
  try {
    const kept = sessionStorage.getItem(RECEIPT_KEY)
    return kept === null ? null : (JSON.parse(kept) as Receipt)
  } catch {
    return null
  }
}

/** The last run of this tab, read again each time `seen` changes, until dismissed. */
export function BulkReceipt({ seen }: { seen: unknown }) {
  const [receipt, setReceipt] = useState<Receipt | null>(null)
  useEffect(() => setReceipt(readReceipt()), [seen])
  if (receipt === null) return null
  const dismiss = () => {
    sessionStorage.removeItem(RECEIPT_KEY)
    setReceipt(null)
  }
  return (
    <Notice tone="info" data-testid="bulk-apply-receipt" action={<Button size="icon-sm" variant="ghost" aria-label={DISMISS} onClick={dismiss} className="pointer-coarse:size-11"><XIcon /></Button>}>
      <span><span className="font-medium">{LAST_APPLY}</span> · {receiptText(receipt)}</span>
    </Notice>
  )
}
