import { useId } from "react"

import { BUILT_IN_PRESETS, DUPLICATE_PRESET, effectiveText, PRESETS_DETAIL, type FirewallPolicy, type FirewallPreset } from "@/computers/firewall"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { RuleList } from "./firewall-rules"

/** Caudra's own presets, each opening to its rules, which `duplicate` starts a new profile from. */
export function BuiltInPresets({ presets, duplicate }: { presets: FirewallPreset[]; duplicate: (policy: FirewallPolicy) => void }) {
  const id = useId()
  return (
    <section className="flex flex-col gap-2" aria-labelledby={id} data-testid="built-in-presets">
      <Sticky className="-mx-4 -mt-1 -mb-1.25 px-4 py-1 max-sm:static max-sm:data-stuck:border-transparent">
        <h3 id={id} className="text-sm font-medium">{BUILT_IN_PRESETS}</h3>
        <p className="text-xs text-muted-foreground">{PRESETS_DETAIL}</p>
      </Sticky>
      <div className="divide-y rounded-lg border">
        {presets.map((preset) => (
          <details key={preset.id} className="px-3 text-sm" data-testid={`preset-${preset.id}`}>
            <summary className="cursor-pointer py-3 pointer-coarse:min-h-11">{preset.name} <span className="text-muted-foreground">v{preset.version}</span></summary>
            <div className="flex flex-col items-stretch gap-2 pb-3">
              <p>{effectiveText(preset.policy)}</p>
              {preset.policy.mode === "restricted" && <RuleList rules={preset.policy.rules} disabled />}
              <Button size="sm" variant="outline" className="self-start pointer-coarse:min-h-11" onClick={() => duplicate(preset.policy)} data-testid="preset-duplicate">{DUPLICATE_PRESET}</Button>
            </div>
          </details>
        ))}
      </div>
    </section>
  )
}
