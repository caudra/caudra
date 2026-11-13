/** Set when a live spec talks to a real service, so the server runs without fixtures. */
export const LIVE_SERVICE = Boolean(process.env.CAUDRA_E2E_GITHUB_LIVE_REPO || process.env.CAUDRA_E2E_FORGE_LIVE_HOST)
