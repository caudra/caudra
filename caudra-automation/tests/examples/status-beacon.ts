export const meta = {
    name: "status-beacon",
    description: "Publish this worker's status when it changes, checked every 5 minutes",
    triggers: [{ kind: "schedule", every: "5m" }],
    messaging: { publish: ["swarm.status"] },
};
const s = event.session;
const held = s.work.held;
const status = held === null ? s.status : `${s.status} on ${held.group}/${held.work}`;
if (status === state.last) return;
state.last = status;
await publish("swarm.status", `${s.name} is ${status}`);
