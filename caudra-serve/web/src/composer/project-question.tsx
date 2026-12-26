import { useState } from "react"

import { AlertDialog, AlertDialogBody, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from "#web/components/ui/alert-dialog"
import { Button } from "#web/components/ui/button"
import { belongsTo, CANCEL, CHOICE_REMEMBERED, noUse, USE_GENERAL, USE_PICKED, yesUse } from "@/hub-projects/text"
import type { SpaceId, SpacesView } from "@/spaces/api"
import { spaceLabel } from "@/spaces/text"
import { useApp } from "@/store"

const CHOICE = "h-auto min-h-8 max-w-full py-1 whitespace-normal wrap-anywhere pointer-coarse:min-h-11"

/** The label of the button that says no, which keeps the space the start `asked` for. */
function noLabel(spaces: SpacesView | null, asked: SpaceId | undefined): string {
  if (asked === undefined) return USE_GENERAL
  const label = spaces && spaceLabel(spaces, asked)
  return label ? noUse(label) : USE_PICKED
}

/** Asks whether the folder of the start `request` belongs to the project Caudra matched it with. */
export default function ProjectQuestion({ request }: { request: string }) {
  const question = useApp((state) => state.starts[request]?.question)
  const no = useApp((state) => noLabel(state.spaces, state.starts[request]?.space))
  const answerProject = useApp((state) => state.answerProject)
  const cancelStart = useApp((state) => state.cancelStart)
  const [answering, setAnswering] = useState(false)
  const [error, setError] = useState<string | null>(null)
  if (question === undefined) return null
  const answer = async (belongs: boolean) => {
    setAnswering(true)
    setError(await answerProject(request, belongs))
    setAnswering(false)
  }
  return (
    <AlertDialog open onOpenChange={() => { if (!answering) cancelStart(request) }}>
      <AlertDialogContent data-testid="project-question" className="overflow-y-auto data-[size=default]:sm:max-w-md">
        <AlertDialogHeader>
          <AlertDialogTitle className="wrap-anywhere">{belongsTo(question.folder, question.project.name, question.space.path)}</AlertDialogTitle>
          <AlertDialogDescription>{CHOICE_REMEMBERED}</AlertDialogDescription>
        </AlertDialogHeader>
        {error && <AlertDialogBody><p role="alert" className="text-sm wrap-anywhere text-destructive">{error}</p></AlertDialogBody>}
        <AlertDialogFooter className="sm:flex-wrap">
          <AlertDialogCancel className={CHOICE} disabled={answering}>{CANCEL}</AlertDialogCancel>
          <Button variant="outline" className={CHOICE} disabled={answering} onClick={() => void answer(false)}>{no}</Button>
          <Button className={CHOICE} disabled={answering} onClick={() => void answer(true)}>{yesUse(question.space.path)}</Button>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
