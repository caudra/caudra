# benny

benny gives you two automations for slack issue reports. one triages each report. the other reproduces confirmed bugs and may prepare a small draft fix.

the files in this directory are setup and automation pages. they do not appear as slash skills. the automations themselves are the triggers of pstack's `benny` app.

## set it up

1. point caudra at [`FOR_AGENTS.md`](./FOR_AGENTS.md) and name the target repository.
2. this directory is never copied into the target: its skills stay pages of the `pstack` skill. setup installs the `benny` app, whose `triage` and `reproduce` triggers poll slack while `caudra serve` runs with apps on.
3. keep user-owned configuration in the target's `.caudra/benny/`. adapt [`configuration.example.yaml`](./templates/configuration.example.yaml) and [`feature-map.example.md`](./skills/reproduce-and-fix-issues/references/feature-map.example.md).
4. set `BENNY_SLACK_BOT_TOKEN` in your environment or the global `.env` (`~/.config/caudra/.env`), and add `set = { BENNY_SLACK_BOT_TOKEN = "{env:BENNY_SLACK_BOT_TOKEN}" }` under `[agent.shell_env]` in the global `caudra.toml`. that gives it to the app's triggers and to shell commands.
5. send a harmless test report and verify every source-channel post stays in the original thread.
