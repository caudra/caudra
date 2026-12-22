import json
import os
import sys

DETECTION = "changes"
SELECTION = {"true": "success", "false": "skipped"}
FORCED = {"true": True, "false": False}


def groups(arguments: list[str]) -> dict[str, list[str]]:
    parsed = {}
    for argument in arguments:
        name, _, jobs = argument.partition("=")
        if not name or not jobs or name in parsed or "" in jobs.split(","):
            raise ValueError(
                f"Expected GROUP=JOB[,JOB...] once per group: {argument!r}"
            )
        parsed[name] = jobs.split(",")
    return parsed


def problems(needs: dict, selections: dict[str, list[str]], forced: bool) -> list[str]:
    assigned = [job for jobs in selections.values() for job in jobs]
    gated = set(needs) - {DETECTION}
    if (
        DETECTION not in needs
        or len(assigned) != len(set(assigned))
        or set(assigned) != gated
    ):
        return [
            f"Groups must name each job except {DETECTION} exactly once: {sorted(gated)}"
        ]
    detection = needs[DETECTION]
    if detection.get("result") != "success":
        return [f"Change detection did not succeed: {detection.get('result')}"]
    outputs = detection.get("outputs") or {}
    found = []
    for group, jobs in selections.items():
        selected = outputs.get(group)
        if selected not in SELECTION:
            found.append(f"Change detection gave no {group} selection")
            continue
        if forced and selected != "true":
            found.append(f"A release call must run the {group} group")
        expected = SELECTION[selected]
        found.extend(
            f"{job} ({group}): {needs[job].get('result')}, expected {expected}"
            for job in jobs
            if needs[job].get("result") != expected
        )
    return found


def main() -> None:
    try:
        selections = groups(sys.argv[1:])
        needs = json.loads(os.environ["NEEDS"])
        forced = FORCED[os.environ["FORCED"]]
    except (KeyError, ValueError) as error:
        sys.exit(f"::error::Invalid CI gate input: {error}")
    found = problems(needs, selections, forced)
    for problem in found:
        print(f"::error::{problem}")
    if found:
        sys.exit(1)
    for group in selections:
        print(f"{group}: {needs[DETECTION]['outputs'][group]}")


if __name__ == "__main__":
    main()
