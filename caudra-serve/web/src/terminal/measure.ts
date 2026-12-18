import type { IDisposable, Terminal as XTerm } from "@xterm/xterm"

import type { TerminalSize } from "@/terminal/api"

/** The part of xterm's renderer it keeps private, which sizes pictures. */
interface RenderService {
  dimensions?: { css: { cell: { width: number; height: number }; canvas: { width: number; height: number } } }
  onDimensionsChange: (listener: () => void) => IDisposable
}

export function renderService(xterm: XTerm): RenderService {
  return (xterm as unknown as { _core: { _renderService: RenderService } })._core._renderService
}

interface RowRenderer {
  renderRows: (start: number, end: number) => void
}

/** The part of xterm's renderer that holds a hidden terminal's refreshes until it shows. */
interface PausingRenderService {
  _isPaused: boolean
  _needsFullRefresh: boolean
  _renderer: { value?: RowRenderer }
  setRenderer: (renderer: RowRenderer) => void
}

/** xterm holds a hidden terminal's refreshes until it shows, but a selection, a focus or a blur
 * still has its renderer draw rows. Hidden, the DOM renderer measures every glyph at width zero,
 * caches none, and lays out the page once a glyph, which stalls it for seconds. Here those rows
 * wait for the full refresh xterm draws as the terminal shows. */
export function drawOnlyWhileShown(xterm: XTerm) {
  const service = renderService(xterm) as unknown as PausingRenderService
  const hold = (renderer: RowRenderer | undefined) => {
    if (renderer === undefined) return
    const draw = renderer.renderRows.bind(renderer)
    renderer.renderRows = (start, end) => {
      if (service._isPaused) service._needsFullRefresh = true
      else draw(start, end)
    }
  }
  hold(service._renderer.value)
  const setRenderer = service.setRenderer.bind(service)
  service.setRenderer = (renderer) => {
    hold(renderer)
    setRenderer(renderer)
  }
}

/** A mouse event as xterm's private mouse service reports it: the cell counted from zero, the
 * pixel within the screen, and xterm's `CoreMouseButton` and `CoreMouseAction` numbers. */
interface CoreMouseEvent {
  col: number
  row: number
  x: number
  y: number
  button: number
  action: number
  ctrl: boolean
  alt: boolean
  shift: boolean
}

/** The part of xterm's mouse support it keeps private, which encodes reports for every protocol. */
interface CoreMouseService {
  triggerMouseEvent: (event: CoreMouseEvent) => boolean
}

export function coreMouseService(xterm: XTerm): CoreMouseService {
  return (xterm as unknown as { _core: { coreMouseService: CoreMouseService } })._core.coreMouseService
}

/** The size the server keeps in step with: the cells, and the CSS pixels
 * xterm's image support sizes pictures with. */
export function measuredSize(xterm: XTerm): TerminalSize {
  const css = renderService(xterm).dimensions?.css
  return {
    cols: xterm.cols,
    rows: xterm.rows,
    cellWidth: css?.cell.width || 0,
    cellHeight: css?.cell.height || 0,
    pixelWidth: css?.canvas.width || 0,
    pixelHeight: css?.canvas.height || 0,
  }
}
