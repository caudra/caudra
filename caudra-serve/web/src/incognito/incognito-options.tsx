import { useEffect } from "react"

import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { DISCLOSURE } from "@/incognito"
import type { NodeId } from "@/lib/node"
import { modelsOf, useApp } from "@/store"

export const MODEL = "Model"
const DEFAULT_CHOICE = "default"

export function IncognitoOptions({ node, model, choose, disabled }: { node: NodeId; model: string | undefined; choose: (model: string | undefined) => void; disabled: boolean }) {
  const catalog = useApp((state) => modelsOf(state, { node }))
  const refreshModels = useApp((state) => state.refreshModels)
  const listed = catalog !== null
  useEffect(() => {
    if (!listed) void refreshModels({ node })
  }, [listed, node, refreshModels])
  const fallback = catalog?.models.find((entry) => entry.id === catalog.defaultModel)?.name ?? catalog?.defaultModel
  return (
    <div className="grid gap-2">
      <p className="text-xs text-muted-foreground" data-testid="incognito-disclosure">
        {DISCLOSURE}
      </p>
      {catalog !== null && (
        <Select value={model ?? DEFAULT_CHOICE} disabled={disabled} onValueChange={(value) => choose(value === DEFAULT_CHOICE ? undefined : value)}>
          <SelectTrigger className="justify-self-start" aria-label={MODEL} data-testid="incognito-model">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={DEFAULT_CHOICE}>{fallback === undefined ? "Default" : `Default (${fallback})`}</SelectItem>
            {catalog.models.map((entry) => (
              <SelectItem key={entry.id} value={entry.id}>
                {entry.name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      )}
    </div>
  )
}
