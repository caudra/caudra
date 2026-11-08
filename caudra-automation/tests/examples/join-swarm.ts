export const meta = {
    name: "join-swarm",
    description: "Announce this worker on swarm.status when it starts or resumes",
    triggers: [{ kind: "armed" }],
    messaging: { publish: ["swarm.status"] },
};
if (event.reason !== "launch" && event.reason !== "resume") skip("armed by hand");
await publish("swarm.status", `${event.session.name} is online`);
