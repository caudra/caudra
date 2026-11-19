import { useStickToEnd } from "#web/chat/following-window"
import { Button } from "#web/components/ui/button"
import { moreLabel, useClippedText } from "@/headless/clipped"

/** A plain button, so one inside a form never submits it. */
function MoreButton({ label, onMore }: { label: string | null; onMore: () => void }) {
  if (label === null) {
    return null
  }
  return (
    <Button type="button" variant="link" size="xs" className="self-start px-0" onClick={onMore} data-testid="show-more">
      {label}
    </Button>
  )
}

/** Offers the next page of a block the page cut short, saying how many
 * lines are left, past how many it stopped counting, or, once the page is
 * past that, nothing more. */
export function More({ hidden, uncounted, onMore }: { hidden: number; uncounted: boolean; onMore: () => void }) {
  return <MoreButton label={moreLabel(hidden, uncounted)} onMore={onMore} />
}

/** Text in a scrolling block, a page at a time, kept at its end while `live` text grows. */
export function BoundedText({ text, className, live = false }: { text: string; className: string; live?: boolean }) {
  const { shown, more, showMore } = useClippedText(text)
  const scroller = useStickToEnd<HTMLPreElement>(shown, live)
  return (
    <div className="flex flex-col">
      <pre {...scroller} className={className}>{shown}</pre>
      <MoreButton label={more} onMore={showMore} />
    </div>
  )
}
