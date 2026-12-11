import { LoaderCircleIcon, type LucideIcon } from "lucide-react"

/** A button's icon, or a spinner in its place while the action it starts runs. */
export function BusyIcon({ busy, icon: Icon }: { busy: boolean; icon: LucideIcon }) {
  return busy ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <Icon aria-hidden />
}
