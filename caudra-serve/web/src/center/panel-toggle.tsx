import { PanelRightIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { usePanel } from "#web/router"

export function PanelToggle() {
  const { panel, setPanel } = usePanel()
  return (
    <Button
      className="min-h-9 min-w-9 pointer-coarse:min-h-11 pointer-coarse:min-w-11"
      variant="ghost"
      size="icon-sm"
      aria-label={panel === "chat" ? "Open right panel" : "Close right panel"}
      onClick={() => setPanel(panel === "chat" ? "files" : "chat")}
    >
      <PanelRightIcon />
    </Button>
  )
}
