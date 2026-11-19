import { useCallback } from "react"
import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"
import { IntegrationFailure } from "../parts"
import type { Capabilities, Repo } from "@/integrations/schema"
import { branchRequests } from "@/integrations/client"
import { useIntegrationRead } from "../use-read"
import { newestChangeRequest } from "./model"
import { useOpenChangeRequest } from "./open"
import { RequestBadges } from "./summary"
import { CreateRequest, type CreationContext } from "./create"
import { requestNames } from "./naming"

export function ChangeRequestChip({ host, repo, branch, onOpen, creation, capabilities }: Repo & { branch: string; onOpen?: () => void; creation?: CreationContext; capabilities?: Capabilities }) {
  const client = useApp(state => state.integrationsClient)
  const load = useCallback(() => branchRequests(client, { host, repo }, branch), [client, host, repo, branch])
  const { data, error, refresh } = useIntegrationRead(load, true, true)
  const open = useOpenChangeRequest()
  const request = data && newestChangeRequest(data.items)
  const { sigil } = requestNames(capabilities)
  return <>
    {error !== null && <IntegrationFailure error={error} />}
    {request && <Button variant="ghost" className="h-auto w-full flex-wrap justify-start gap-1 whitespace-normal text-left pointer-coarse:min-h-11" onClick={() => { open({ host, repo, number: request.number }); onOpen?.() }}>
      <span>{sigil}{request.number} {request.title}</span><RequestBadges request={request} />
    </Button>}
    {data && error === null && creation && <CreateRequest key={branch} host={host} repo={repo} branch={branch} context={creation} existing={request ?? null} refresh={refresh} capabilities={capabilities} />}
  </>
}
