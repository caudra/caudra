import { PanelRightIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { NewCount, usePanelToggle, withNewCount } from "#web/media/new-artifacts"

export function PanelToggle() {
  const { closed, count, toggle } = usePanelToggle()
  return (
    <Button
      className="relative min-h-9 min-w-9 pointer-coarse:min-h-11 pointer-coarse:min-w-11"
      variant="ghost"
      size="icon-sm"
      aria-label={closed ? withNewCount("Open right panel", count) : "Close right panel"}
      onClick={toggle}
    >
      <PanelRightIcon />
      <NewCount count={count} />
    </Button>
  )
}
