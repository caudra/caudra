#!/usr/bin/env python3
"""Check an APK holds Google push (UnifiedPush's embedded FCM distributor) exactly when the build asked for it."""

import argparse
import subprocess
import xml.etree.ElementTree as ET

ANDROID = "{http://schemas.android.com/apk/res/android}"
DISTRIBUTOR_PACKAGE = "org.unifiedpush.android.embedded_fcm_distributor."
FCM_RECEIVE = "com.google.android.c2dm.intent.RECEIVE"
FCM_REGISTRATION = "com.google.android.c2dm.intent.REGISTRATION"
C2DM_PERMISSION = "com.google.android.c2dm.permission.RECEIVE"
REGISTRATION_RECEIVER = "ai.caudra.push.GoogleRegistrationReceiver"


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


def receivers_of(manifest, action_name):
    return [
        receiver.get(ANDROID + "name")
        for receiver in manifest.iter("receiver")
        if any(
            action.get(ANDROID + "name") == action_name
            for action in receiver.iter("action")
        )
    ]


def requests_c2dm(manifest):
    return any(
        permission.get(ANDROID + "name") == C2DM_PERMISSION
        for permission in manifest.iter("uses-permission")
    )


def check(apkanalyzer, apk, enabled):
    classes = distributor_classes(apkanalyzer, apk)
    manifest = ET.fromstring(analyze(apkanalyzer, "manifest", "print", apk))
    receivers = receivers_of(manifest, FCM_RECEIVE)
    registration = receivers_of(manifest, FCM_REGISTRATION)
    permission = requests_c2dm(manifest)
    if enabled and (
        classes == 0
        or not receivers
        or REGISTRATION_RECEIVER not in registration
        or not permission
    ):
        raise SystemExit(
            f"{apk} was built with Google push but lacks part of it ({classes} embedded FCM distributor classes, "
            f"FCM receivers {receivers}, registration receivers {registration}, {C2DM_PERMISSION} requested: {permission})"
        )
    if not enabled and (classes or receivers or registration or permission):
        raise SystemExit(
            f"{apk} was built without Google push but holds {classes} embedded FCM distributor classes, "
            f"the FCM receivers {receivers}, the registration receivers {registration}, "
            f"and {C2DM_PERMISSION} requested: {permission}"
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
