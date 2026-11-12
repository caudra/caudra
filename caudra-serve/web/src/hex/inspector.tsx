import { useState } from "react"
import { inspect } from "./model"

export const INSPECTOR_LABEL = "Data inspector"
export const LITTLE_ENDIAN = "Little endian"
export const BIG_ENDIAN = "Big endian"

export function Inspector({ bytes }: { bytes: Uint8Array }) {
  const [littleEndian, setLittleEndian] = useState(true)
  return <section aria-label={INSPECTOR_LABEL} className="border-t p-2 text-xs">
    <div className="mb-2 flex items-center justify-between gap-2">
      <span className="text-muted-foreground">{INSPECTOR_LABEL}</span>
      <select aria-label="Byte order" value={littleEndian ? "little" : "big"} onChange={event => setLittleEndian(event.target.value === "little")} className="min-h-8 rounded border bg-background px-2 pointer-coarse:min-h-11">
        <option value="little">{LITTLE_ENDIAN}</option><option value="big">{BIG_ENDIAN}</option>
      </select>
    </div>
    <table className="w-full font-mono tabular-nums"><tbody>{inspect(bytes, littleEndian).map(item => <tr key={item.type}>
      <th scope="row" className="w-12 text-left font-normal text-muted-foreground">{item.type}</th><td className="break-all">{item.value}</td>
    </tr>)}</tbody></table>
  </section>
}
