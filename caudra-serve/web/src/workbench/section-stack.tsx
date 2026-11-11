import { Fragment, useState, type ReactNode } from "react"
import { useDefaultLayout, usePanelRef } from "react-resizable-panels"

import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "@/components/ui/resizable"
import { useTouchTargets } from "@/hooks/use-mobile"

const ROW_PX = 22
const TOUCH_PX = 44
const MIN_ROWS = 4

/** One part of a `SectionStack`. `render` draws it with whether it is open
 * and how to toggle it. A `fixed` part never collapses. */
export type StackSection = {
  id: string
  title: string
  defaultSize: string
  fixed?: boolean
  render: (open: boolean, toggle: () => void) => ReactNode
}

/** Parts of a panel stacked top to bottom, each collapsible to its header
 * unless fixed, with handles to resize them whose split the page remembers
 * under `id`. */
export function SectionStack({ id, sections }: { id: string; sections: StackSection[] }) {
  const header = useTouchTargets() ? TOUCH_PX : ROW_PX
  const layout = useDefaultLayout({ id })
  return <ResizablePanelGroup orientation="vertical" className="min-h-0 flex-1" defaultLayout={layout.defaultLayout} onLayoutChanged={layout.onLayoutChanged}>
    {sections.map((section, index) => <Fragment key={section.id}>
      {index > 0 && <ResizableHandle aria-label={`Resize ${sections[index - 1].title} and ${section.title}`} />}
      <StackPanel section={section} header={header} />
    </Fragment>)}
  </ResizablePanelGroup>
}

function StackPanel({ section: { id, defaultSize, fixed, render }, header }: { section: StackSection; header: number }) {
  const panel = usePanelRef()
  const [open, setOpen] = useState(true)
  const toggle = () => { if (panel.current?.isCollapsed()) panel.current.expand(); else panel.current?.collapse() }
  const minSize = `${header + MIN_ROWS * ROW_PX}px`
  const sizes = fixed ? { minSize } : { collapsible: true, collapsedSize: `${header}px`, minSize }
  return <ResizablePanel id={id} panelRef={panel} defaultSize={defaultSize} {...sizes} className="flex flex-col" onResize={() => setOpen(!panel.current?.isCollapsed())}>
    {render(open, toggle)}
  </ResizablePanel>
}
