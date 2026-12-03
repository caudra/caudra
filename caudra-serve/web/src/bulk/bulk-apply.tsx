import { lazy, Suspense, useState } from "react"

import type { BulkApplyProps } from "#web/bulk/apply-dialog"

export const APPLY_TO_OTHERS = "Apply to other nodes…"
export const APPLY_SETTING = "Apply setting…"
export const APPLY_STRATEGY = "Apply account strategy…"
export const applyKeyLabel = (label: string) => `Apply ${label} to other nodes`
const BulkApplyDialog = lazy(() => import("#web/bulk/apply-dialog").then((module) => ({ default: module.BulkApplyDialog })))

/** The dialog that applies one value to many nodes, loaded the first time it opens. */
export function BulkApply(props: BulkApplyProps) {
  const [loaded, setLoaded] = useState(false)
  if (props.open && !loaded) setLoaded(true)
  if (!loaded) return null
  return (
    <Suspense fallback={null}>
      <BulkApplyDialog {...props} />
    </Suspense>
  )
}
