export const meta = {
    name: "ci-watch",
    description: "Poll GitHub Actions on main and publish new failures to ci.failures",
    triggers: [{ kind: "schedule", every: "10m" }],
    network: ["https://api.github.com"],
    secrets: ["GITHUB_TOKEN"],
    messaging: { publish: ["ci.failures"] },
};
const response = await http({
    method: "GET",
    url: "https://api.github.com/repos/acme/app/actions/runs",
    query: { branch: "main", per_page: "1" },
    bearer_env: "GITHUB_TOKEN",
    headers: { Accept: "application/vnd.github+json", "User-Agent": "caudra-ci-watch" },
});
if (response.status !== 200) {
    await log(`GitHub returned ${response.status}`);
    return;
}
const run = response.json?.get("workflow_runs").at(0);
const id = run?.get("id").number();
if (run === undefined || id === null || id === undefined || id === state.last_run) return;
state.last_run = id;
if (run.get("conclusion").equals("failure")) {
    await publish("ci.failures", `CI failed on main: ${run.get("display_title")} ${run.get("html_url")}`);
}
