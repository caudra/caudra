import { useStickToEnd } from "#web/chat/following-window"
import { Button } from "#web/components/ui/button"
import { moreLabel, useClippedText } from "@/headless/clipped"
import { numberedLines } from "#web/chat/numbered-lines"
import { COPY_LINE } from "#web/chat/selection-markdown"
import { cn } from "#web/lib/utils"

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

/** Text in a scrolling block, a page at a time, kept at its end while `live` text grows, its lines `numbered` from 1
 * where there is more than one. */
export function BoundedText({ text, className, live = false, numbered = false }: { text: string; className: string; live?: boolean; numbered?: boolean }) {
  const { shown, more, showMore } = useClippedText(text)
  const scroller = useStickToEnd<HTMLPreElement>(shown, live)
  const lines = numbered ? shown.replace(/\n$/, "").split("\n") : null
  const numbers = lines && lines.length > 1 ? numberedLines(1, lines.length) : null
  return (
    <div className="flex flex-col">
      <pre {...scroller} className={cn(className, numbers?.className)} style={numbers?.style}>
        {numbers && lines ? lines.map((line, index) => <span key={index} className="block" {...{ [COPY_LINE]: true }}><span>{line}</span></span>) : shown}
      </pre>
      <MoreButton label={more} onMore={showMore} />
    </div>
  )
}
