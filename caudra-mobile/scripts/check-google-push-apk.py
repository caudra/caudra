#!/usr/bin/env python3
"""Check an APK holds Google push (UnifiedPush's embedded FCM distributor) exactly when the build asked for it."""

import argparse
import subprocess
import xml.etree.ElementTree as ET

ANDROID = "{http://schemas.android.com/apk/res/android}"
DISTRIBUTOR_PACKAGE = "org.unifiedpush.android.embedded_fcm_distributor."
FCM_RECEIVE = "com.google.android.c2dm.intent.RECEIVE"


def analyze(apkanalyzer, *arguments):
    return subprocess.run(
        [apkanalyzer, *arguments], check=True, capture_output=True, text=True
    ).stdout


def distributor_classes(apkanalyzer, apk):
    packages = analyze(apkanalyzer, "dex", "packages", "--defined-only", apk)
    return sum(
        1
        for line in packages.splitlines()
        if line.startswith("C ") and DISTRIBUTOR_PACKAGE in line
    )


def fcm_receivers(apkanalyzer, apk):
    manifest = ET.fromstring(analyze(apkanalyzer, "manifest", "print", apk))
    return [
        receiver.get(ANDROID + "name")
        for receiver in manifest.iter("receiver")
        if any(
            action.get(ANDROID + "name") == FCM_RECEIVE
            for action in receiver.iter("action")
        )
    ]


def check(apkanalyzer, apk, enabled):
    classes = distributor_classes(apkanalyzer, apk)
    receivers = fcm_receivers(apkanalyzer, apk)
    if enabled and (classes == 0 or not receivers):
        raise SystemExit(
            f"{apk} was built with Google push but lacks the embedded FCM distributor "
            f"({classes} classes, {len(receivers)} FCM receivers)"
        )
    if not enabled and (classes or receivers):
        raise SystemExit(
            f"{apk} was built without Google push but holds {classes} embedded FCM distributor classes "
            f"and the FCM receivers {receivers}"
        )
    state = "holds" if enabled else "leaves out"
    print(f"{apk} {state} Google push (the embedded FCM distributor)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apkanalyzer")
    parser.add_argument("apk")
    parser.add_argument("enabled", choices=("0", "1"))
    arguments = parser.parse_args()
    check(arguments.apkanalyzer, arguments.apk, arguments.enabled == "1")
