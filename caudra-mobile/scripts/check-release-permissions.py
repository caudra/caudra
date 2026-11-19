"""Check the release APK manifest printed by apkanalyzer."""

import sys
import xml.etree.ElementTree as ET

ANDROID = "{http://schemas.android.com/apk/res/android}"
BLOCKED = {"READ_EXTERNAL_STORAGE", "RECORD_AUDIO", "SYSTEM_ALERT_WINDOW", "VIBRATE"}

for element in ET.parse(sys.stdin).getroot():
    if not element.tag.startswith("uses-permission"):
        continue
    name = element.attrib[ANDROID + "name"].removeprefix("android.permission.")
    if name in BLOCKED:
        sys.exit(f"Release APK requests blocked permission {name}")
    if name == "WRITE_EXTERNAL_STORAGE" and element.get(ANDROID + "maxSdkVersion") != "28":
        sys.exit(f"Release APK must limit {name} to API 28")

print("Release APK permission check passed")
