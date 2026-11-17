import { createContext, useContext, type ReactNode } from "react"

/** How many rows, bodies or cards hold what draws here: 0 on the timeline
 * itself. Only what sits at 0 draws a box; anything deeper is a row on its
 * parent's rail. A card's own body is already 1, so a code block in a
 * top-level card draws no frame of its own inside the card's. */
export const NestingDepth = createContext(0)

export function useNestingDepth(): number {
  return useContext(NestingDepth)
}

/** What `children` draw, one level deeper unless `when` is false. The
 * provider is drawn either way, so a change of `when` remounts nothing. */
export function Nest({ when = true, children }: { when?: boolean; children: ReactNode }) {
  const depth = useNestingDepth()
  return <NestingDepth value={when ? depth + 1 : depth}>{children}</NestingDepth>
}
