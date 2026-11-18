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
