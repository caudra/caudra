import { useState } from "react"
import { inspect } from "./model"

export const INSPECTOR_LABEL = "Data inspector"
export const BYTE_ORDER = "Byte order"
export const LITTLE_ENDIAN = "Little endian"
export const BIG_ENDIAN = "Big endian"

/** The bytes at the cursor read as numbers, folded away until opened so a short pane keeps its rows. */
export function Inspector({ bytes }: { bytes: Uint8Array }) {
  const [littleEndian, setLittleEndian] = useState(true)
  return <details aria-label={INSPECTOR_LABEL} className="border-t text-xs">
    <summary className="flex min-h-8 cursor-pointer items-center px-2 text-muted-foreground pointer-coarse:min-h-11">{INSPECTOR_LABEL}</summary>
    <div className="px-2 pb-2">
      <select aria-label={BYTE_ORDER} value={littleEndian ? "little" : "big"} onChange={event => setLittleEndian(event.target.value === "little")} className="mb-2 min-h-8 rounded border bg-background px-2 pointer-coarse:min-h-11">
        <option value="little">{LITTLE_ENDIAN}</option><option value="big">{BIG_ENDIAN}</option>
      </select>
      <table className="w-full font-mono tabular-nums"><tbody>{inspect(bytes, littleEndian).map(item => <tr key={item.type}>
        <th scope="row" className="w-12 text-left font-normal text-muted-foreground">{item.type}</th><td className="break-all">{item.value}</td>
      </tr>)}</tbody></table>
    </div>
  </details>
}
