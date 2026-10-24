import { Button } from "@/components/ui/button"

/** Offers the next page of a block the page cut short, saying how many
 * lines are left, past how many it stopped counting, or, once the page is
 * past that, nothing more. A plain button, so one inside a form never
 * submits it. */
export function More({ hidden, uncounted, onMore }: { hidden: number; uncounted: boolean; onMore: () => void }) {
  if (hidden === 0 && !uncounted) {
    return null
  }
  const left = !uncounted
    ? ` (${hidden} more ${hidden === 1 ? "line" : "lines"})`
    : hidden > 0
      ? ` (more than ${hidden} lines)`
      : ""
  return (
    <Button type="button" variant="link" size="xs" className="self-start px-0" onClick={onMore} data-testid="show-more">
      Show more{left}
    </Button>
  )
}
