import { useCallback } from "react"
import { Button } from "@/components/ui/button"
import { useApp } from "@/store"
import { IntegrationFailure } from "../parts"
import type { Repo } from "../schema"
import { useIntegrationRead } from "../use-read"
import { newestChangeRequest } from "./model"
import { useOpenChangeRequest } from "./open"
import { RequestBadges } from "./summary"

export function ChangeRequestChip({ host, repo, branch, onOpen }: Repo & { branch: string; onOpen?: () => void }) {
  const client = useApp(state => state.integrationsClient)
  const load = useCallback(() => client.changeRequests({ host, repo }, { branch, state: "all" }), [client, host, repo, branch])
  const { data, error } = useIntegrationRead(load, true, true)
  const open = useOpenChangeRequest()
  const request = data && newestChangeRequest(data.items)
  return <>
    {error !== null && <IntegrationFailure error={error} />}
    {request && <Button variant="ghost" className="h-auto w-full flex-wrap justify-start gap-1 whitespace-normal text-left pointer-coarse:min-h-11" onClick={() => { open({ host, repo, number: request.number }); onOpen?.() }}>
      <span>#{request.number} {request.title}</span><RequestBadges request={request} />
    </Button>}
  </>
}
