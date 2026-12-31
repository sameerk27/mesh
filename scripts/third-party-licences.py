#!/usr/bin/env python3
"""Write the licences of everything inside the Android app, for a release.

    python3 scripts/third-party-licences.py OUT.txt

The Rust libraries come from cargo's own data: what mesh-ffi with Tor needs on
a phone, without what only builds or tests it. Their licence texts are the
files they were published with. Same texts are written once.
"""
import json
import pathlib
import subprocess
import sys

TARGET = "aarch64-linux-android"
ROOT = pathlib.Path(__file__).resolve().parent.parent
NAMES = ("licen", "copying", "notice", "copyright", "unlicense")

# The app's own libraries (android/app/build.gradle.kts), all taken under
# Apache-2.0. JNA offers a choice of licences.
ANDROID = [
    "AndroidX (Compose, Navigation, Lifecycle, WorkManager, Media3, CameraX, ExifInterface)",
    "Kotlin standard library and kotlinx.coroutines",
    "UnifiedPush connector",
    "Java Native Access (JNA)",
    "ZXing core",
]

MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""


def cargo_metadata():
    out = subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", TARGET,
         "--features", "mesh-ffi/tor", *sys.argv[2:]],
        cwd=ROOT, check=True, stdout=subprocess.PIPE).stdout
    return json.loads(out)


def shipped(meta):
    """Ids of the packages that end up in libmesh_ffi.so."""
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    todo = [p["id"] for p in meta["packages"] if p["name"] == "mesh-ffi"]
    seen = set()
    while todo:
        i = todo.pop()
        if i not in seen:
            seen.add(i)
            todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    # Only build scripts need these, but what they build is linked in.
    seen |= {p["id"] for p in meta["packages"] if p["name"] in ("openssl-src", "sqlcipher-src")}
    return seen - set(meta["workspace_members"])


def authors(package):
    """Names only: no need to spread e-mail addresses."""
    return ", ".join(a.split("<")[0].strip() for a in package["authors"] if a.split("<")[0].strip()) or "its contributors"


def texts(package):
    folder = pathlib.Path(package["manifest_path"]).parent
    # C libraries bring theirs one or two folders down.
    files = {f for depth in ("*", "*/*", "*/*/*") for f in folder.glob(depth)
             if f.is_file() and f.name.lower().startswith(NAMES) and f.suffix.lower() not in (".rs", ".c", ".h", ".py", ".go", ".pl")}
    if package.get("license_file"):
        files.add((folder / package["license_file"]).resolve())
    for f in sorted(files):
        if f.is_file():
            yield "\n".join(l.rstrip() for l in f.read_text("utf-8", "replace").strip().splitlines())


def main():
    meta = cargo_metadata()
    ids = shipped(meta)
    packages = sorted((p for p in meta["packages"] if p["id"] in ids), key=lambda p: (p["name"], p["version"]))
    by_text, bare = {}, []
    for p in packages:
        found = list(dict.fromkeys(texts(p)))
        if not found:
            bare.append(p)
        for t in found:
            by_text.setdefault(t, []).append(f"{p['name']} {p['version']}")

    line = "=" * 80
    out = ["Mesh is under the Apache License 2.0. This APK also contains the software below.", "",
           (ROOT / "THIRD-PARTY-NOTICES.txt").read_text("utf-8").strip(), "",
           line, "Android libraries, under the Apache License 2.0 (text below)", line, "", *ANDROID, "",
           line, "Rust libraries, and the C code in them", line, ""]
    out += [f"{p['name']} {p['version']}: {p.get('license') or 'see its text below'}  {p.get('repository') or ''}".rstrip()
            for p in packages]
    out += ["", "The source code of each version is at https://crates.io, also for those under the MPL-2.0."]
    if bare:
        out += ["", "Published without a licence text of their own, under the licence named above:",
                *(f"{p['name']} {p['version']}, by {authors(p)}" for p in bare),
                "", "Where that is the MIT license:", "", MIT]
    out += ["", line, "Apache License 2.0", line, "", (ROOT / "LICENSE").read_text("utf-8").strip()]
    for t, users in by_text.items():
        out += ["", line, "For " + ", ".join(users), line, "", t]
    pathlib.Path(sys.argv[1]).write_text("\n".join(out) + "\n", "utf-8", newline="\n")
    print(f"{len(packages)} Rust packages, {len(by_text)} texts, {len(bare)} without a text")


if __name__ == "__main__":
    main()
