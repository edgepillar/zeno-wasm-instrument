#!/usr/bin/env python3
"""Watches the system calls of `examples/durable.rs` and checks that each step is on
the disk before the worker says it is done. A power loss right after that must not take
it back, and no test that only looks at the files can see the difference.

    worker/durable.py            needs Linux and strace

What has to hold:

- When a step is done, nothing written to a file is still on its way: `fsync` or
  `fdatasync` came after the last `write`.
- A file is synced before it takes the name of another.
- A new name is synced with its directory.
- After a file was cut, that is synced before something new is written behind it.
- A log is written to and then synced each time it is opened, with its directory: whoever
  wrote its last entry may have ended before the sync, or the sync may have failed.
"""
import os, pathlib, re, subprocess, sys, tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
CALLS = "openat,write,pwrite64,writev,ftruncate,fsync,fdatasync,rename,renameat,renameat2"


def check(trace, directory):
    dirty, cut, known, names, done, faults = set(), set(), set(), False, 0, []
    synced, sizes = set(), []  # since the last step; of the writes to the log
    entry = 0  # the size of the last entry
    path = lambda line: m[1] if (m := re.search(r"\((?:\d+)<([^>]*)>", line)) else None
    for line in trace:
        call = re.match(r"(?:\d+ +)?(\w+)\(", line)
        if not call or " = -1 " in line:
            continue
        call, file = call[1], path(line)
        if call == "openat":
            name = re.search(r'"([^"]*)"', line)[1]
            if "O_CREAT" in line and name.startswith(str(directory)):
                names = names or name not in known
                known.add(name)
        elif call in ("write", "pwrite64", "writev") and "done: " in line and "<" + str(directory) not in line:
            done += 1
            step = re.search(r"done: ([^\\\"]*)", line)[1]
            if dirty:
                faults.append(f"{step}: not synced: {sorted(dirty)}")
            if names:
                faults.append(f"{step}: a new name is not synced")
            if " log" in step and not {str(directory), f"{directory}/state.log"} <= synced:
                faults.append(f"{step}: the log was opened without a sync")
            if step == "an entry":
                entry = sizes[-1]
            elif "anew" not in step and (entry not in sizes if entry else not sizes):
                faults.append(f"{step}: the last entry was not written again")
            synced, sizes = set(), []
        elif call in ("write", "pwrite64", "writev") and file and file.startswith(str(directory)):
            if file in cut:
                faults.append(f"written behind a cut that is not synced: {file}")
            dirty.add(file)
            if file == f"{directory}/state.log":
                sizes.append(int(re.search(r"= (\d+)$", line)[1]))
        elif call == "ftruncate" and file:
            dirty.add(file)
            # A log cut to nothing had nothing in it.
            if not re.search(r", 0\)", line):
                cut.add(file)
        elif call in ("fsync", "fdatasync") and file:
            dirty.discard(file)
            synced.add(file)
            if call == "fsync":
                cut.discard(file)
            if file == str(directory):
                names = False
        elif call.startswith("rename"):
            old, new = re.findall(r'"([^"]*)"', line)
            if old in dirty:
                faults.append(f"{old} is not synced and takes the name {new}")
            known.discard(old)
            names = True
    return done, faults


def main():
    build = ["cargo", "build", "--quiet", "--release", "--locked", "-p", "zeno-wasm-worker", "--example", "durable"]
    subprocess.run(build, cwd=ROOT, check=True)
    with tempfile.TemporaryDirectory() as work:
        directory = pathlib.Path(work).resolve() / "state"
        trace = pathlib.Path(work) / "trace"
        command = ["strace", "-f", "-y", "-s", "64", "-e", f"trace={CALLS}", "-o", trace]
        subprocess.run([*command, ROOT / "target/release/examples/durable", directory], check=True, stdout=subprocess.DEVNULL)
        lines = trace.read_text().splitlines()
        done, faults = check(lines, directory)
    for fault in faults:
        print("FAULT", fault)
    print(f"{done} steps, {len(lines)} calls, {len(faults)} faults")
    sys.exit(done != 9 or bool(faults))


if __name__ == "__main__":
    main()
