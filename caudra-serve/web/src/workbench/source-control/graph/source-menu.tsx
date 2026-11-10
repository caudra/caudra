import type { ReactNode } from "react"

import {
  DropdownMenu, DropdownMenuContent, DropdownMenuRadioGroup, DropdownMenuRadioItem, DropdownMenuSeparator, DropdownMenuSub,
  DropdownMenuSubContent, DropdownMenuSubTrigger, DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import type { GitRefs, GraphQuery } from "../../schema"

const AUTO = "auto"
const ALL = "all"
const REF = "ref:"

export const AUTO_SOURCE: GraphQuery = { source: AUTO }

function sourceValue(query: GraphQuery): string {
  return query.source === "ref" ? `${REF}${query.ref}` : query.source ?? AUTO
}

function sourceQuery(value: string): GraphQuery {
  return value.startsWith(REF) ? { source: "ref", ref: value.slice(REF.length) } : { source: value === ALL ? ALL : AUTO }
}

export function sourceLabel(query: GraphQuery): string {
  return query.source === "ref" ? query.ref : query.source === ALL ? "All Branches" : "Auto"
}

/** Picks the history a graph shows: HEAD and its upstream, every branch, or one ref. `extra` items follow. */
export function SourceMenu({ query, setQuery, refs, extra, children }: { query: GraphQuery; setQuery: (query: GraphQuery) => void; refs: GitRefs | null; extra?: ReactNode; children: ReactNode }) {
  const value = sourceValue(query)
  const choose = (next: string) => setQuery(sourceQuery(next))
  return <DropdownMenu>
    <DropdownMenuTrigger asChild>{children}</DropdownMenuTrigger>
    <DropdownMenuContent align="end" className="w-56">
      <DropdownMenuRadioGroup value={value} onValueChange={choose}>
        <DropdownMenuRadioItem value={AUTO}>Auto</DropdownMenuRadioItem>
        <DropdownMenuRadioItem value={ALL}>All Branches</DropdownMenuRadioItem>
        <DropdownMenuSeparator />
        <DropdownMenuSub>
          <DropdownMenuSubTrigger disabled={!refs}>Branch</DropdownMenuSubTrigger>
          <DropdownMenuSubContent className="max-h-80 max-w-72 overflow-auto">
            <DropdownMenuRadioGroup value={value} onValueChange={choose}>
              {[...refs?.branches ?? [], ...refs?.remotes ?? []].map(branch => <DropdownMenuRadioItem key={branch.name} value={`${REF}${branch.name}`}><span className="truncate">{branch.name}</span></DropdownMenuRadioItem>)}
            </DropdownMenuRadioGroup>
          </DropdownMenuSubContent>
        </DropdownMenuSub>
      </DropdownMenuRadioGroup>
      {extra && <><DropdownMenuSeparator />{extra}</>}
    </DropdownMenuContent>
  </DropdownMenu>
}
