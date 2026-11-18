import { Fragment, useMemo, type ReactNode } from "react"
import { useDefaultLayout } from "react-resizable-panels"
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "#web/components/ui/resizable"

/** The storage id of the split between a browser tab's page and its console and DevTools, which
 * every browser tab shares, one layout for each set of open panes. */
export const BROWSER_SPLIT = "caudra-browser-split"
const PAGE = "page"
const PAGE_MIN = "120px"
const DOCKS = [
  { id: "console", label: "Resize console", defaultSize: "30%", minSize: "96px" },
  { id: "devtools", label: "Resize DevTools", defaultSize: "45%", minSize: "160px" }
] as const

type Dock = (typeof DOCKS)[number]["id"]

/** The page above whichever of the console and DevTools are open, each below a handle that
 * resizes it. */
export function BrowserSplit({ page, ...docks }: { page: ReactNode } & Record<Dock, ReactNode>) {
  const shown = DOCKS.filter(({ id }) => docks[id])
  const key = shown.map(({ id }) => id).join()
  const panelIds = useMemo(() => [PAGE, ...(key ? key.split(",") : [])], [key])
  const layout = useDefaultLayout({ id: BROWSER_SPLIT, panelIds })
  return (
    <ResizablePanelGroup
      orientation="vertical"
      className="min-h-0 flex-1"
      defaultLayout={layout.defaultLayout}
      onLayoutChanged={layout.onLayoutChanged}
    >
      <ResizablePanel id={PAGE} minSize={PAGE_MIN} className="flex min-h-0 flex-col">
        {page}
      </ResizablePanel>
      {shown.map(({ id, label, defaultSize, minSize }) => (
        <Fragment key={id}>
          <ResizableHandle aria-label={label} />
          <ResizablePanel
            id={id}
            defaultSize={defaultSize}
            minSize={minSize}
            className="flex min-h-0 flex-col"
          >
            {docks[id]}
          </ResizablePanel>
        </Fragment>
      ))}
    </ResizablePanelGroup>
  )
}
