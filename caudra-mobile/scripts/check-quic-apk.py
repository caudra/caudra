#!/usr/bin/env python3
"""Check an APK holds the QUIC socket library, JNA, and their attribution bundle for each ABI."""

import argparse
import io
import tarfile
import zipfile

LIBRARIES = ("libcaudra_mobile_transport.so", "libjnidispatch.so")
BUNDLE = ("manifest.json", "THIRD_PARTY_NOTICES.txt")
ARCHIVE = "attribution.tar.gz"
JNA_LICENSE = "THIRD_PARTY_LICENSES/JNA.txt"


def missing(archive, abi):
    names = set(archive.namelist())
    licenses = f"licenses/{abi}"
    wanted = [f"lib/{abi}/{library}" for library in LIBRARIES]
    wanted += [f"{licenses}/{name}" for name in (*BUNDLE, ARCHIVE)]
    absent = [name for name in wanted if name not in names]
    if f"{licenses}/{ARCHIVE}" in names:
        with tarfile.open(
            fileobj=io.BytesIO(archive.read(f"{licenses}/{ARCHIVE}"))
        ) as bundle:
            if JNA_LICENSE not in bundle.getnames():
                absent.append(f"{licenses}/{ARCHIVE}:{JNA_LICENSE}")
    return absent


def check(apk, abis):
    with zipfile.ZipFile(apk) as archive:
        absent = [name for abi in abis for name in missing(archive, abi)]
    if absent:
        raise SystemExit(f"{apk} lacks " + ", ".join(absent))
    print(
        f"{apk} holds the QUIC socket library, JNA and their notices for {', '.join(abis)}"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apk")
    parser.add_argument("abis", nargs="+")
    arguments = parser.parse_args()
    check(arguments.apk, arguments.abis)
