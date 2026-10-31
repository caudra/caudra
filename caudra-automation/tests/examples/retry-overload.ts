export const meta = {
    name: "retry-overload",
    description: "Resume after rate-limit and overload errors",
    triggers: [{ kind: "idle", after: "1m" }],
    limits: { max_per_hour: 4 },
};
if (event.outcome === "error" && (event.error_kind === "rate_limit" || event.error_kind === "overloaded")) {
    await message("The previous turn stopped on a provider error. Continue where you left off.");
}
