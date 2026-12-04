import { lazy, Suspense, useState } from "react"

import type { BulkApplyProps } from "#web/bulk/apply-dialog"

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
