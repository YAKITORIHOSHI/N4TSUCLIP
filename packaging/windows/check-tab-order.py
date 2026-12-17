#!/usr/bin/env python3
"""Check the tab-order rules Windows Installer applies to setup dialogs."""

import csv
import io
import subprocess
import sys


def read_table(package, table):
    output = subprocess.check_output(["msiinfo", "export", package, table], text=True)
    rows = csv.DictReader(io.StringIO(output), delimiter="\t", quoting=csv.QUOTE_NONE)
    next(rows)  # Column types
    next(rows)  # Table name and primary key
    return list(rows)


def check_dialog(dialog, controls):
    name = dialog["Dialog"]
    first = dialog["Control_First"]
    by_name = {row["Control"]: row for row in controls if row["Dialog_"] == name}
    links = {key: row["Control_Next"] for key, row in by_name.items() if row["Control_Next"]}
    buttons = {key for key, row in by_name.items() if row["Type"] == "PushButton"}

    if not links and buttons == {first}:
        return  # WiX accepts a single focusable button as a complete tab order.

    visited = set()
    control = first
    while control in links and control not in visited:
        visited.add(control)
        control = links[control]

    if not visited or control != first or visited != links.keys():
        raise ValueError(f"{name} tab order does not form one loop from {first!r}")


def main():
    if len(sys.argv) != 2:
        raise SystemExit("Usage: check-tab-order.py PACKAGE.msi")

    package = sys.argv[1]
    dialogs = read_table(package, "Dialog")
    controls = read_table(package, "Control")
    for dialog in dialogs:
        try:
            check_dialog(dialog, controls)
        except ValueError as error:
            raise SystemExit(str(error)) from error
    print(f"Verified tab order for {len(dialogs)} installer dialogs.")


if __name__ == "__main__":
    main()
