import type { ComponentProps, ReactNode } from "react"
import { cn } from "cn"

import { baseName } from "@/lib/paths"
import { colorSlots } from "@/usage/colors"
import type { ProviderNames } from "@/usage/api"
import type { SeriesKey } from "@/usage/fleet"
import { formatCost, formatCount } from "@/usage/format"
import type { BreakdownKey, ChartSplit, Measure } from "@/usage/query"
import { MAIN_CHECKOUT, onNode, OTHER, providerKeyLabel, TOKEN_TYPE_LABELS, UNKNOWN_PROVIDER_ACCOUNT } from "@/usage/text"

/** Each key's colour from the usage palette in theme.css, chosen by the key's name so it holds across filters, ranges,
 * and devices. Other takes the palette's neutral. */
export const keyColors = (dimension: BreakdownKey | ChartSplit, keys: Iterable<string>) => new Map([...colorSlots(dimension, keys)].map(([key, slot]) => [key, `var(--usage-${slot + 1})`]))
export const OTHER_COLOR = "var(--usage-other)"

export const formatMeasure = (measure: Measure) => (measure === "cost" ? formatCost : formatCount)

/** A series key as a legend or a table names it: a token type in words, a provider by its name, usage with no
 * recorded account as such, and on the server page a project with its machine, as two machines may share a path. */
export function keyLabel(key: Pick<SeriesKey, "label" | "nodeLabel" | "project">, split: ChartSplit, aggregate: boolean, names: ProviderNames = {}): string {
  if (split === "token_type") return TOKEN_TYPE_LABELS[key.label] ?? key.label
  if (key.label === "") return split === "provider_account" ? UNKNOWN_PROVIDER_ACCOUNT : OTHER
  const name = split !== "worktree" ? providerKeyLabel(key.label, split, names) : key.label === key.project ? MAIN_CHECKOUT : baseName(key.label)
  return aggregate && (split === "project" || split === "worktree") && key.nodeLabel !== null ? onNode(name, key.nodeLabel) : name
}

/** A table that turns into stacked rows on a phone, each cell named by its `data-label`. */
export function StackTable({ className, ...props }: ComponentProps<"table">) {
  return <table className={cn("w-full border-collapse text-sm max-sm:block", className)} {...props} />
}

export function StackHead({ children }: { children: ReactNode }) {
  return (
    <thead className="text-xs text-muted-foreground max-sm:sr-only">
      <tr className="border-b">{children}</tr>
    </thead>
  )
}

export function StackBody(props: ComponentProps<"tbody">) {
  return <tbody className="max-sm:block" {...props} />
}

export function StackRow({ className, ...props }: ComponentProps<"tr">) {
  return <tr className={cn("border-b last:border-0 max-sm:grid max-sm:grid-cols-2 max-sm:gap-x-3 max-sm:gap-y-0.5 max-sm:py-2", className)} {...props} />
}

export function Th({ className, numeric = true, ...props }: ComponentProps<"th"> & { numeric?: boolean }) {
  return <th scope="col" className={cn("px-2 py-1.5 font-medium whitespace-nowrap", numeric ? "text-right" : "text-left", className)} {...props} />
}

/** A cell named `label` on a phone. The `lead` cell spans the row there, as the row's name. */
export function Td({ label, lead = false, className, ...props }: ComponentProps<"td"> & { label: string; lead?: boolean }) {
  return (
    <td
      data-label={label}
      className={cn(
        "px-2 py-1.5 max-sm:p-0",
        lead ? "text-left max-sm:col-span-2" : "text-right tabular-nums whitespace-nowrap max-sm:text-left max-sm:before:mr-1.5 max-sm:before:text-xs max-sm:before:text-muted-foreground max-sm:before:content-[attr(data-label)]",
        className,
      )}
      {...props}
    />
  )
}

export function Swatch({ color }: { color: string }) {
  return <span aria-hidden className="size-2.5 shrink-0 rounded-[2px]" style={{ background: color }} />
}
