#!/usr/bin/env python3
"""Try a signed release APK on an emulator: does it start, make an identity,
open its screens, reach Tor, work in the background and come back?

    python3 scripts/try-release.py APK OUT_FOLDER

Release builds are shrunk by R8, which can break what works in debug builds.
Wants a fresh emulator (or test phone) as the only device. Never run it on a
phone whose Mesh somebody uses: it makes an identity and stops the app.
"""
import pathlib
import re
import subprocess
import sys
import time
import xml.etree.ElementTree as ET

APP = "org.mesh.android"
# What R8 breaks shows up as one of these.
BROKEN = re.compile(r"FATAL EXCEPTION|Fatal signal|ClassNotFoundException|NoSuchMethodError|NoSuchFieldError|"
                    r"UnsatisfiedLinkError|NoClassDefFoundError|Could not (?:instantiate|create Worker)")
results = []


def adb(*args, timeout=90, binary=False):
    r = subprocess.run(["adb", *args], capture_output=True, timeout=timeout)
    return r.stdout if binary else (r.stdout + r.stderr).decode("utf-8", "replace")


def parse(dump):
    """(words, x, y, class) of everything on the screen."""
    start, end = dump.find("<?xml"), dump.rfind("</hierarchy>")
    if start < 0 or end < 0:
        return []
    found = []
    for n in ET.fromstring(dump[start:end + len("</hierarchy>")]).iter("node"):
        l, t, r, b = map(int, re.findall(r"-?\d+", n.get("bounds")))
        for words in {n.get("text"), n.get("content-desc")}:
            if words or n.get("class", "").endswith("EditText"):
                found.append((words or "", (l + r) // 2, (t + b) // 2, n.get("class", "")))
    return found


def screen():
    return parse(adb("exec-out", "uiautomator", "dump", "/dev/tty"))


def wait(pattern, seconds):
    """The first thing on the screen that matches, or None."""
    until = time.time() + seconds
    while True:
        for s in screen():
            if re.search(pattern, s[0]):
                return s
        if time.time() > until:
            return None
        time.sleep(1)


def tap(spot):
    adb("shell", "input", "tap", str(spot[1]), str(spot[2]))
    time.sleep(1.5)


def check(name, good, note=""):
    results.append((name, bool(good), note))
    print(("ok      " if good else "FAILED  ") + name + (f" ({note})" if note else ""), flush=True)
    return good


def picture(name):
    (out / f"{name}.png").write_bytes(adb("exec-out", "screencap", "-p", binary=True))


def start():
    adb("shell", "am", "start", "-W", "-n", f"{APP}/.MainActivity")


def open_and_check(name, button, expect, file, seconds=20):
    spot = wait(button, 20)
    if spot:
        tap(spot)
    seen = spot and wait(expect, seconds)
    picture(file)
    return check(name, seen, "" if spot else "its button wasn't there")


def run():
    print("processors:", adb("shell", "getprop", "ro.product.cpu.abilist").strip(),
          "Android", adb("shell", "getprop", "ro.build.version.release").strip(), flush=True)
    said = adb("install", sys.argv[1], timeout=240)
    if not check("installs", "Success" in said, "" if "Success" in said else said.strip()[-300:]):
        return
    adb("logcat", "-G", "8M")
    adb("logcat", "-c")
    start()
    if not check("starts, with the first screen", wait("^Create my identity$", 90)):
        picture("1-first-screen")
        return
    picture("1-first-screen")

    tap(next(s for s in screen() if s[3].endswith("EditText")))
    adb("shell", "input", "text", "Alice")
    adb("shell", "input", "keyevent", "KEYCODE_ENTER")  # Done: the same as the button
    began = time.time()
    chats = None
    while not chats and time.time() - began < 90:
        allow = wait("^Allow$|^Create my identity$", 0)
        if allow:
            tap(allow)
        chats = wait("^My QR code$", 2)
    picture("2-chats")
    if not check("makes an identity (key store, database)", chats):
        return

    began = time.time()
    online = wait(r"^Connected\b.*Tor", 420)
    picture("3-chats-connected")
    check("reaches Tor", online, f"{online[0]}, after {time.time() - began:.0f} s" if online else "not within 7 minutes")

    open_and_check("Network", "^Network$", "^Contacts through Tor$", "4-network")
    open_and_check("Settings", "^Settings$", "^NETWORK ID$", "5-settings")
    adb("shell", "input", "keyevent", "KEYCODE_BACK")
    time.sleep(1)
    spot = wait("^Chats$", 10)
    if spot:
        tap(max((s for s in screen() if s[0] == "Chats"), key=lambda s: s[2]))  # the tab, not the title
    open_and_check("own code, as a picture", "^My QR code$", "^Your contact QR code$", "6-my-code", 60)
    adb("shell", "input", "keyevent", "KEYCODE_BACK")
    time.sleep(1)

    jobs = re.findall(rf"JOB #u0a\d+/(\d+): \S+ {re.escape(APP)}/androidx\.work", adb("shell", "dumpsys", "jobscheduler"))
    for j in jobs:
        adb("shell", "cmd", "jobscheduler", "run", "-f", APP, j)
    time.sleep(25)
    done = re.findall(r"Worker result (\w+) for Work.*?tags=\{\s*([\w.]+)", adb("logcat", "-d", "-s", "WM-WorkerWrapper:*"))
    check("works in the background", any(r == "SUCCESS" for r, _ in done),
          f"{len(jobs)} jobs; " + (", ".join(sorted({f'{t.rsplit(".", 1)[-1]} {r}' for r, t in done})) or "no result in the log"))

    adb("shell", "am", "force-stop", APP)
    time.sleep(2)
    start()
    check("comes back with the same identity", wait("^My QR code$", 60) and not wait("^Create my identity$", 0))
    picture("7-after-restart")


def main():
    try:
        run()
    except Exception as e:  # a report of what worked so far beats a bare traceback
        check("the test itself", False, repr(e))
        picture("error")
    log = adb("logcat", "-d", "-v", "time", "-b", "main,crash,system")
    (out / "log.txt").write_text(log, "utf-8")
    pids = set(re.findall(rf"Start proc (\d+):{re.escape(APP)}/", log))
    bad = [l for l in log.splitlines()
           if BROKEN.search(l) and (APP in l or any(re.search(rf"\(\s*{p}\)", l) for p in pids))]
    check("no crash in the log", not bad, bad[0][:200] if bad else "")
    lines = ["| Check | Result | |", "|---|---|---|"]
    lines += [f"| {n} | {'ok' if g else '**failed**'} | {note} |" for n, g, note in results]
    (out / "result.md").write_text("\n".join(lines) + "\n", "utf-8")
    sys.exit(0 if all(g for _, g, _ in results) else 1)


if __name__ == "__main__":
    out = pathlib.Path(sys.argv[2])
    out.mkdir(parents=True, exist_ok=True)
    main()
