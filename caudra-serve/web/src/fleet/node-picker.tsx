import { useEffect } from "react"
import { useNavigate } from "@tanstack/react-router"

import { AttentionMark } from "#web/attention/context"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { memoryList, useMemoryTab } from "#web/memory/links"
import { MachineMark } from "#web/nodes/machine-mark"
import { useSettingsSection } from "#web/router"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { THIS_HUB } from "@/library/text"
import { HUB_MEMORY } from "@/memory/api"
import type { NodeSection } from "@/nodes/fleet"
import { hubName, listedNodes, useApp } from "@/store"

export function sectionPath(section: NodeSection) {
  return `/nodes/$node/${section}` as const
}

export function useListedNodes() {
  const refresh = useApp((state) => state.refreshNodes)
  useEffect(() => {
    void refresh()
  }, [refresh])
}

export function NodePicker({ current, section }: { current: NodeId | null; section: NodeSection }) {
  const navigate = useNavigate()
  const memory = section === "memory"
  const hub = useApp(hubName)
  const paired = useApp(listedNodes).filter((node) => node.kind === "remote" && (!memory || node.revoked_at === null || node.id === current))
  const settingsSection = useSettingsSection()
  const tab = useMemoryTab(current)
  const pick = (node: string) => {
    if (memory) void navigate(memoryList(node === SELF_NODE ? HUB_MEMORY : node, tab))
    else if (section === "settings" && settingsSection !== undefined) void navigate({ to: "/nodes/$node/settings/$section", params: { node, section: settingsSection } })
    else void navigate({ to: sectionPath(section), params: { node } })
  }
  if (current === HUB_MEMORY && paired.length === 0) {
    return <span className="flex items-center gap-2 text-sm text-muted-foreground"><MachineMark node={SELF_NODE} />{THIS_HUB}</span>
  }
  return (
    <Select value={current ?? SELF_NODE} onValueChange={pick}>
      <SelectTrigger aria-label={memory ? "View memory on" : "Node"} size="sm" className="min-w-0 max-w-full pointer-coarse:min-h-11" data-testid="node-picker">
        <span className="text-muted-foreground">{memory ? "Viewing" : current === SELF_NODE ? "Server node" : "Remote node"}</span>
        <SelectValue className="min-w-0 truncate" />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value={SELF_NODE}><MachineMark node={SELF_NODE} />{memory ? THIS_HUB : hub}<AttentionMark path={`node:${SELF_NODE}`} compact /></SelectItem>
        {paired.map((node) => (
          <SelectItem key={node.id} value={node.id}>
            <MachineMark node={node.id} />
            {node.label}
            {memory && node.id !== current && (!node.online || !node.managed) && <span className="text-muted-foreground">{node.online ? "Not managed" : "Offline"}</span>}
            <AttentionMark path={`node:${node.id}`} compact />
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}
