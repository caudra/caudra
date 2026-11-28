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
