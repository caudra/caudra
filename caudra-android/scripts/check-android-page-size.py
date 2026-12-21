#!/usr/bin/env python3
"""Check native ELF LOAD alignment and uncompressed APK library ZIP alignment."""

import argparse
import struct
import zipfile

PAGE_SIZE = 16384
LOAD = 1


def check(apk):
    failures = []
    checked = 0
    with zipfile.ZipFile(apk) as archive, open(apk, "rb") as raw:
        for entry in archive.infolist():
            if not entry.filename.startswith("lib/") or not entry.filename.endswith(".so"):
                continue
            checked += 1
            data = archive.read(entry)
            if data[:4] != b"\x7fELF" or data[4] not in (1, 2) or data[5] not in (1, 2):
                failures.append(f"{entry.filename}: invalid ELF header")
                continue
            endian = "<" if data[5] == 1 else ">"
            wide = data[4] == 2
            offset = struct.unpack_from(endian + ("Q" if wide else "I"), data, 32 if wide else 28)[0]
            size, count = struct.unpack_from(endian + "HH", data, 54 if wide else 42)
            loads = 0
            for index in range(count):
                header = offset + index * size
                kind = struct.unpack_from(endian + "I", data, header)[0]
                if kind != LOAD:
                    continue
                loads += 1
                alignment = struct.unpack_from(endian + ("Q" if wide else "I"), data, header + (48 if wide else 28))[0]
                if alignment < PAGE_SIZE:
                    failures.append(f"{entry.filename}: LOAD alignment {alignment} < {PAGE_SIZE}")
            if not loads:
                failures.append(f"{entry.filename}: no ELF LOAD segments")
            if entry.compress_type == zipfile.ZIP_STORED:
                raw.seek(entry.header_offset + 26)
                name_size, extra_size = struct.unpack("<HH", raw.read(4))
                data_offset = entry.header_offset + 30 + name_size + extra_size
                if data_offset % PAGE_SIZE:
                    failures.append(f"{entry.filename}: ZIP offset {data_offset} is not 16 KB aligned")
    if not checked:
        failures.append("No native libraries found in APK")
    if failures:
        raise SystemExit("\n".join(failures))
    print(f"16 KB page-size check passed for {checked} native libraries in {apk}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apk")
    check(parser.parse_args().apk)
