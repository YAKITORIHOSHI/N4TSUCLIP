#!/usr/bin/env python3
"""Check the installer dialogs and their tab order in the built MSI."""

import csv
import io
import subprocess
import sys


ERROR_DIALOG_STYLE = 0x10000
MODAL_DIALOG_STYLE = 0x2
ERROR_BUTTONS = {
    "A": "ErrorAbort",
    "C": "ErrorCancel",
    "I": "ErrorIgnore",
    "N": "ErrorNo",
    "O": "ErrorOk",
    "R": "ErrorRetry",
    "Y": "ErrorYes",
}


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

    for field in ("Control_First", "Control_Default", "Control_Cancel"):
        if dialog[field] and dialog[field] not in by_name:
            raise ValueError(f"{name} references a missing control in {field}")

    if int(dialog["Attributes"]) & ERROR_DIALOG_STYLE:
        if (
            links
            or first != "ErrorText"
            or by_name[first]["Type"] != "Text"
            or buttons != ERROR_BUTTONS.keys()
        ):
            raise ValueError(f"{name} needs the standard Windows Installer error controls")
        return  # Windows Installer lays out the buttons for each message.

    if not links and buttons == {first}:
        return  # WiX accepts a single focusable button as a complete tab order.

    visited = set()
    control = first
    while control in links and control not in visited:
        visited.add(control)
        control = links[control]

    if not visited or control != first or visited != links.keys():
        raise ValueError(f"{name} tab order does not form one loop from {first!r}")


def check_dialog_references(package, dialogs, controls):
    properties = {row["Property"]: row["Value"] for row in read_table(package, "Property")}
    dialog_by_name = {row["Dialog"]: row for row in dialogs}
    error = properties.get("ErrorDialog")
    if (
        error not in dialog_by_name
        or not int(dialog_by_name[error]["Attributes"]) & ERROR_DIALOG_STYLE
    ):
        raise ValueError("ErrorDialog must name a Windows Installer error dialog")

    events = read_table(package, "ControlEvent")
    error_actions = {
        row["Control_"]: row["Argument"]
        for row in events
        if row["Dialog_"] == error and row["Event"] == "EndDialog"
    }
    if error_actions != ERROR_BUTTONS:
        raise ValueError(f"{error} buttons must return the standard error responses")

    for event in events:
        if (
            event["Event"] in {"NewDialog", "SpawnDialog", "SpawnWaitDialog"}
            and event["Argument"] not in dialog_by_name
        ):
            raise ValueError(f"{event['Dialog_']} references missing dialog {event['Argument']}")

    sequence = {int(row["Sequence"]): row["Action"] for row in read_table(package, "InstallUISequence")}
    for exit_code in (-1, -2, -3):
        if sequence.get(exit_code) not in dialog_by_name:
            raise ValueError(f"The installer UI needs an exit dialog for sequence {exit_code}")
    positions = {name: number for number, name in sequence.items()}
    if (
        "ProgressDlg" not in dialog_by_name
        or int(dialog_by_name["ProgressDlg"]["Attributes"]) & MODAL_DIALOG_STYLE
        or not 0 < positions.get("ProgressDlg", 0) < positions.get("ExecuteAction", 0)
    ):
        raise ValueError("A modeless progress dialog must run before ExecuteAction")

    file_lists = {
        row["Dialog_"]
        for row in controls
        if row["Type"] == "ListBox" and row["Property"] == "FileInUseProcess"
    }
    if not {"FilesInUse", "MsiRMFilesInUse"} <= file_lists:
        raise ValueError("Both Windows Installer files-in-use dialogs need a process list")


def main():
    if len(sys.argv) != 2:
        raise SystemExit("Usage: check-tab-order.py PACKAGE.msi")

    package = sys.argv[1]
    dialogs = read_table(package, "Dialog")
    controls = read_table(package, "Control")
    try:
        check_dialog_references(package, dialogs, controls)
        for dialog in dialogs:
            check_dialog(dialog, controls)
    except ValueError as error:
        raise SystemExit(str(error)) from error
    print(f"Verified references and tab order for {len(dialogs)} installer dialogs.")


if __name__ == "__main__":
    main()
