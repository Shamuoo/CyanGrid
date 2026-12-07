#!/usr/bin/env bash
set -euo pipefail

python3 - <<'PY'
import glob, json, os, re, subprocess

def read_file(path):
    try:
        with open(path, "r", errors="ignore") as f:
            return f.read().strip()
    except Exception:
        return ""

def run_cmd(cmd):
    try:
        return subprocess.check_output(cmd, stderr=subprocess.DEVNULL, text=True)
    except Exception:
        return ""

dmi = {
    "board_vendor": read_file("/sys/class/dmi/id/board_vendor") or read_file("/sys/class/dmi/id/sys_vendor") or "Unknown",
    "board_name": read_file("/sys/class/dmi/id/board_name") or read_file("/sys/class/dmi/id/product_name") or "Unknown",
    "bios_version": read_file("/sys/class/dmi/id/bios_version") or "Unknown",
    "bios_date": read_file("/sys/class/dmi/id/bios_date") or "",
}

pci = []
for line in run_cmd(["lspci", "-nn"]).splitlines():
    m = re.match(r"^([0-9a-fA-F:.]+)\s+([^:]+):\s+(.+)$", line.strip())
    if not m:
        continue
    slot, dev_class, desc = m.groups()
    ids = re.findall(r"\[([0-9a-fA-F]{4}:[0-9a-fA-F]{4})\]", desc)
    vid_pid = ids[-1] if ids else ""
    unknown = ("unknown" in desc.lower()) or ("device " in desc.lower() and bool(vid_pid))
    pci.append({
        "slot": slot,
        "class": dev_class.strip(),
        "id": vid_pid,
        "name": desc.strip(),
        "unknown": unknown,
    })

usb = []
for line in run_cmd(["lsusb"]).splitlines():
    m = re.match(r"^Bus\s+\d+\s+Device\s+\d+:\s+ID\s+([0-9a-fA-F]{4}:[0-9a-fA-F]{4})\s*(.*)$", line.strip())
    if not m:
        continue
    vid_pid, desc = m.groups()
    desc = desc.strip() or "Unknown USB Device"
    usb.append({
        "id": vid_pid,
        "name": desc,
        "unknown": ("unknown" in desc.lower()) or (desc == "Unknown USB Device"),
    })

capture = []
for dev in sorted(glob.glob("/dev/video*") + glob.glob("/dev/dvb/adapter*")):
    name = os.path.basename(dev)
    sys_name = read_file(f"/sys/class/video4linux/{name}/name") if dev.startswith("/dev/video") else "DVB Adapter"
    capture.append({
        "device": dev,
        "name": sys_name or name,
    })

optical = []
for dev in sorted(glob.glob("/dev/sr*")):
    name = os.path.basename(dev)
    vendor = read_file(f"/sys/block/{name}/device/vendor")
    model = read_file(f"/sys/block/{name}/device/model")
    label = f"{vendor} {model}".strip() or "Optical Disc Drive"
    optical.append({
        "device": dev,
        "name": label,
    })

print(json.dumps({
    "dmi": dmi,
    "pci": pci,
    "usb": usb,
    "capture": capture,
    "optical": optical,
}))
PY
