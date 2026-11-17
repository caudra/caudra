import type { TabId } from "@/center/model"
import { HOME_LABEL } from "@/center/tab-menu"

/** The overview of what goes on, and where new sessions start. */
export default function Home(_: { id: TabId; shown: boolean }) {
  return (
    <div className="min-h-0 flex-1 overflow-auto p-6" data-testid="home-page">
      <h1 className="text-lg font-semibold">{HOME_LABEL}</h1>
    </div>
  )
}
