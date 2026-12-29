#!/usr/bin/env python3
"""Changes the code in one place at a time and tells which changes nothing notices.

    ZENO_DOCS=<checkout> ./mutants.py list
    ZENO_DOCS=<checkout> ./mutants.py run <part> <parts>
    ZENO_DOCS=<checkout> ./mutants.py vectors <part> <parts>
    ZENO_EXECUTOR=<checkout at f229340> ./mutants.py worker <part> <parts>
    ZENO_EXECUTOR=<checkout of stf-worker> ./mutants.py executor <part> <parts>

Run it on a clean checkout: it edits the sources and puts them back.

`run` changes the two libraries. "Noticed" means that the examples write something
else for the Go side, or nothing at all. A change that is not noticed goes to the unit
tests and the published vectors after that.

`vectors` lets only the execution vectors judge: a change they do not notice, though
`run` does, is in a rule that an implementation can get wrong and still pass them.

`worker` changes the worker. Its own tests judge, then the Go tests that drive it as
the executor and the gateway do.

`executor` changes the lines the prototype of the executor has and the release does
not. The tests of the package judge, then random chains, then the rest of the loop's,
once on the worker and once on the STF in Go.
"""
import concurrent.futures, hashlib, json, os, pathlib, re, resource, shutil, signal, struct, subprocess, sys, tempfile

ROOT = pathlib.Path(__file__).resolve().parent
BIN = ROOT / "target/release/examples"
INSTRUMENT = sorted((ROOT / "src").glob("*.rs"))
RUNTIME = sorted((ROOT / "runtime/src").glob("*.rs"))
WORKER = sorted((ROOT / "worker/src").glob("*.rs"))
RELEASE = "f229340d6544e69a1fd94a090ba32579f9bf1d2f"

SWAPS = [
    (r" < ", [" <= "]), (r" <= ", [" < "]), (r" > ", [" >= "]), (r" >= ", [" > "]),
    (r" == ", [" != "]), (r" != ", [" == "]), (r" && ", [" || "]), (r" \|\| ", [" && "]),
    (r" \+ ", [" - "]), (r" - ", [" + "]), (r" \* ", [" + "]), (r" / ", [" * "]), (r" % ", [" / "]),
    (r" \+= ", [" -= "]), (r" -= ", [" += "]), (r" & ", [" | "]), (r" \| ", [" & "]), (r" \^ ", [" & "]),
    (r" << ", [" >> "]), (r" >> ", [" << "]), (r"\.\.=", [".."]),
    (r"\btrue\b", ["false"]), (r"\bfalse\b", ["true"]), (r"(?<![\w)\]!=])!(?=[\w(])", [""]),
    (r"\.is_some\(\)", [".is_none()"]), (r"\.is_none\(\)", [".is_some()"]),
    (r"\.all\(", [".any("]), (r"\.any\(", [".all("]), (r"\.min\(", [".max("]), (r"\.max\(", [".min("]),
    (r"\.is_none_or\(", [".is_some_and("]), (r"\.is_some_and\(", [".is_none_or("]),
]
NUMBER = re.compile(r"(?<![\w.\"'])(0x[0-9A-Fa-f_]+|\d[\d_]*)(?=[^\w\"'.]|\.\.|$)")
STATEMENT = re.compile(r"^\s*(?!(?:let|use|return|const|static|pub|type|break|continue|mod|extern|else|unreachable|assert)\b)[\w*&(].*;$")


GO_STATEMENT = re.compile(
    r"^\s*(?!(?:return|if|for|switch|case|default|var|const|type|func|package|import|else|break|continue|goto)\b)"
    r"(?:defer |go )?[\w*.\[\]]+(?:, [\w.\[\]]+)*(?: [-+|&]?= .*|\(.*\)|\+\+|--)$"
)


def code_of(line):
    """The line without a comment, its strings blanked."""
    out, quoted, i = [], False, 0
    while i < len(line):
        c = line[i]
        if quoted:
            if c == "\\":
                out.append("  "); i += 2; continue
            quoted = c != '"'
            out.append(" " if quoted else '"')
        elif line.startswith("//", i):
            break
        else:
            quoted = c == '"'
            out.append(c)
        i += 1
    return "".join(out)


def mutants(path, only=None):
    """(line number, column, end, replacement) for every change of a file."""
    for number, line in enumerate(path.read_text().splitlines()):
        if line.startswith("#[cfg(test)]"):
            return
        if only is not None and number not in only:
            continue
        code = code_of(line)
        if code.lstrip().startswith("#"):
            continue
        for pattern, news in SWAPS:
            for m in re.finditer(pattern, code):
                for new in news:
                    yield number, m.start(), m.end(), new
        for m in NUMBER.finditer(code):
            # The length of an array only decides whether it compiles.
            if re.search(r"; $", code[: m.start()]) and code[m.end() :].startswith("]"):
                continue
            text = m.group().replace("_", "")
            new = hex(int(text, 16) + 1) if text.startswith("0x") else str(int(text) + 1)
            yield number, m.start(), m.end(), new
        if path.suffix == ".go" and re.match(r"^(import|package|\t\")", code):
            continue
        statement = GO_STATEMENT if path.suffix == ".go" else STATEMENT
        if statement.match(code.rstrip()) and all(code.count(a) == code.count(b) for a, b in ("()", "[]", "{}")):
            indent = len(code) - len(code.lstrip())
            yield number, indent, len(code.rstrip()), ""


def everything(paths=INSTRUMENT + RUNTIME):
    return [(path, *change) for path in paths for change in mutants(path)]


def shown(mutant):
    path, number, start, end, new = mutant
    line = path.read_text().splitlines()[number]
    changed = (line[:start] + "⟦" + line[start:end] + "→" + (new or "nothing") + "⟧" + line[end:]).strip()
    name = path.relative_to(ROOT) if ROOT in path.parents else path.relative_to(os.environ["ZENO_EXECUTOR"])
    return f"{name}:{number + 1}: {changed}"


# A change can make a test take all the memory there is, and with it the machine.
if sys.platform == "linux":
    host = subprocess.run(["rustc", "-vV"], capture_output=True, text=True, check=True).stdout.split("host: ")[1].split()[0]
    os.environ[f"CARGO_TARGET_{host.upper().replace('-', '_')}_RUNNER"] = f"prlimit --as={3 << 30}"


def limits():
    if sys.platform == "linux":
        resource.setrlimit(resource.RLIMIT_AS, (3 << 30, 3 << 30))


def commands(path, work):
    """The commands whose output shows what a file does: quick ones, then long."""
    slow = [["cases", "0", "2000"], ["cases", "batches", "0", "250"], ["cases", "admitted", "0", "200"]]
    if path in RUNTIME:
        quick = [["cases", "0", "300"], ["cases", "batches", "0", "30"], ["cases", "admitted", "0", "30"]]
        quick += [["trees", "0", "500"], ["encodings", "0", "5000"], ["programs", "0", "400"]]
        return quick, slow + [["programs", "accesses"], ["programs", "growth"], ["encodings", "0", "40000"]]
    quick = [["outcomes", "run", str(work / "edges"), "0", str(work / "0")]]
    quick += [["outcomes", "run", str(work / "bases"), "20000", str(work / "1")]]
    return quick, slow + [["programs", "0", "2000"]]


def output(command):
    """A digest of what a command writes, or how it ended without it."""
    try:
        done = subprocess.run([BIN / command[0], *command[1:]], capture_output=True, timeout=240, preexec_fn=limits)
    except subprocess.TimeoutExpired:
        return "no end"
    if done.returncode != 0:
        return "failed"
    out = done.stdout
    if command[0] == "outcomes":
        out = pathlib.Path(command[-1]).read_bytes()
    if command[0] == "programs":  # in any order
        records, at = [], 0
        while at < len(out):
            size = 4 + struct.unpack_from(">I", out, at)[0]
            records.append(out[at : at + size])
            at += size
        out = b"".join(sorted(records))
    return hashlib.sha256(out).hexdigest()


def same(commands, known):
    """Whether every command writes what it did. They run side by side."""
    with concurrent.futures.ThreadPoolExecutor(os.cpu_count()) as pool:
        return all(out == known[str(command)] for command, out in zip(commands, pool.map(output, commands)))


def build():
    command = ["cargo", "build", "--quiet", "--release", "--locked", "--workspace", "--examples"]
    return subprocess.run(command, cwd=ROOT, capture_output=True).returncode == 0


def tests():
    """Whether the unit tests and the published vectors pass."""
    command = ["cargo", "test", "--quiet", "--release", "--locked", "--workspace"]
    try:
        return subprocess.run(command, cwd=ROOT, capture_output=True, timeout=900).returncode == 0
    except subprocess.TimeoutExpired:
        return False


def execution_vectors():
    """Whether every execution vector holds: its receipt and its CodeHash."""
    command = ["cargo", "test", "--quiet", "--release", "--locked"]
    only = [["-p", "zeno-wasm-runtime", "--test", "vectors"], ["--test", "parity", "every_code_hash"]]
    try:
        return all(subprocess.run(command + args, cwd=ROOT, capture_output=True, timeout=300).returncode == 0 for args in only)
    except subprocess.TimeoutExpired:
        return False


def compiles():
    return subprocess.run(["cargo", "check", "--quiet", "--release", "--locked", "--workspace"], cwd=ROOT, capture_output=True).returncode == 0


def against_vectors(part, parts):
    counts = dict.fromkeys(("not compiled", "noticed", "not noticed"), 0)
    assert execution_vectors(), "the code as it is has to pass"
    for mutant in everything()[part::parts]:
        before = change(mutant)
        try:
            result = "not compiled" if not compiles() else "noticed" if not execution_vectors() else "not noticed"
        finally:
            mutant[0].write_text(before)
        counts[result] += 1
        if result == "not noticed":
            print(f"{result}: {shown(mutant)}", flush=True)
        if sum(counts.values()) % 20 == 0:
            print(f"so far: {counts}", flush=True)
    print(f"part {part} of {parts}: {counts}", flush=True)


def go_tests(work):
    """Builds the Go tests that start the worker, and returns what runs them all."""
    executor = pathlib.Path(os.environ["ZENO_EXECUTOR"]).resolve()
    files = {
        "internal/batch": ["batches", "encodings", "sessions", "trees"],
        "worker": ["simulator"],
        "internal/gateway": ["simulator_gateway"],
    }
    low = {"ZENO_TEST_MAX_COMPILED": "0", "ZENO_TEST_COMPACT_ABOVE": "0"}
    tests = [("internal/batch", "TestSessions", {}), ("internal/batch", "TestSessionsRefuse", {}), ("internal/batch", "TestSessions", low)]
    tests += [("worker", "TestSimulators.*", {}), ("worker", "TestSimulators.*", low), ("internal/gateway", "TestRustSimulator.*", {})]
    replace = {f"{executor}/{p}/zz_{n}_test.go": f"{ROOT}/go/{n}_test.go" for p, names in files.items() for n in names}
    (work / "overlay.json").write_text(json.dumps({"Replace": replace}))
    for package in files:
        command = ["go", "test", "-c", "-overlay", work / "overlay.json", "-o", work / package.replace("/", "-"), f"./{package}"]
        subprocess.run(command, cwd=executor, check=True)
    for name, arguments in ("BATCHES_FILE", ["admitted", "0", "250"]), ("CASES_FILE", ["0", "300"]):
        with open(work / name, "wb") as out:
            subprocess.run([BIN / "cases", *arguments], stdout=out, stderr=subprocess.DEVNULL, check=True)
        os.environ[name] = str(work / name)
    os.environ["WORKER"] = os.environ["SIMULATOR"] = str(ROOT / "target/release/zeno-wasm-worker")

    def passes(package, test, limits):
        command = [work / package.replace("/", "-"), "-test.run", f"^{test}$", "-test.timeout", "170s"]
        child = subprocess.Popen(command, cwd=executor / package, env={**os.environ, **limits}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        try:
            return child.wait(180) == 0
        except subprocess.TimeoutExpired:
            return False
        finally:
            # A worker that hangs outlives the test that started it.
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass

    return lambda: all(passes(*test) for test in tests)


def against_the_worker(part, parts):
    counts = dict.fromkeys(("not compiled", "noticed", "noticed from Go", "not noticed"), 0)
    build_it = ["cargo", "build", "--quiet", "--release", "--locked", "-p", "zeno-wasm-worker"]
    test_it = ["cargo", "test", "--quiet", "--release", "--locked", "-p", "zeno-wasm-worker"]
    # What the worker asks of the system shows only where strace is.
    durable = [str(ROOT / "worker/durable.py")] if shutil.which("strace") else ["true"]

    def passes(command):
        try:
            return subprocess.run(command, cwd=ROOT, capture_output=True, timeout=200).returncode == 0
        except subprocess.TimeoutExpired:
            return False

    with tempfile.TemporaryDirectory() as work:
        assert build() and passes(build_it) and passes(test_it) and passes(durable), "the code as it is has to pass"
        from_go = go_tests(pathlib.Path(work))
        assert from_go(), "the code as it is has to pass"
        for mutant in everything(WORKER)[part::parts]:
            before = change(mutant)
            try:
                if not passes(build_it):
                    result = "not compiled"
                elif not (passes(test_it) and passes(durable)):
                    result = "noticed"
                else:
                    result = "not noticed" if from_go() else "noticed from Go"
            finally:
                mutant[0].write_text(before)
            counts[result] += 1
            if result == "not noticed":
                print(f"{result}: {shown(mutant)}", flush=True)
    print(f"part {part} of {parts}: {counts}", flush=True)


def prototype():
    """Every change of a line that the release does not have."""
    executor = pathlib.Path(os.environ["ZENO_EXECUTOR"])
    diff = ["git", "diff", "--unified=0", "--no-color", RELEASE, "--", "*.go", ":!*_test.go"]
    lines, path = {}, None
    for line in subprocess.run(diff, cwd=executor, capture_output=True, text=True, check=True).stdout.splitlines():
        if line.startswith("+++ b/"):
            path = executor / line[6:]
        elif m := re.match(r"@@ -\S+ \+(\d+)(?:,(\d+))? @@", line):
            first, count = int(m[1]) - 1, int(m[2] or 1)
            lines.setdefault(path, set()).update(range(first, first + count))
    return [(path, *change) for path, only in sorted(lines.items()) for change in mutants(path, only)]


def against_the_executor(part, parts):
    executor = pathlib.Path(os.environ["ZENO_EXECUTOR"])
    os.environ["STF_WORKER"] = str(ROOT / "target/release/zeno-wasm-worker")
    counts = dict.fromkeys(("not compiled", "noticed", "noticed by the chains", "noticed by the loop", "not noticed"), 0)

    def passes(*arguments, seconds=600, **more):
        child = subprocess.Popen(
            ["go", *arguments], cwd=executor, env={**os.environ, **more},
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True,
        )
        try:
            return child.wait(seconds) == 0
        except subprocess.TimeoutExpired:
            return False
        finally:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass

    def package(path):
        name = str(path.parent.relative_to(executor))
        return name == "runtime" or passes("test", "-count=1", "-timeout=240s", f"./{name}")

    def chains():
        worlds = dict(STF_WORLDS="25", STF_REORGS="25", STF_FIRST="1")
        return passes("test", "-count=1", "-timeout=240s", "-run=TestSTFWorlds", "./runtime", **worlds)

    def loop():
        # Once on the worker, and once on the STF in Go.
        test = ["test", "-count=1", "-timeout=560s", "-failfast", "-skip=TestSTFWorlds", "./runtime"]
        return passes(*test) and passes(*test, STF_WORKER="")

    assert subprocess.run(["cargo", "build", "--release", "--locked", "-p", "zeno-wasm-worker"], cwd=ROOT).returncode == 0
    chosen = prototype()[part::parts]
    assert chains() and loop() and all(package(path) for path in {m[0] for m in chosen}), "the code as it is has to pass"
    for mutant in chosen:
        before = change(mutant)
        try:
            if not passes("build", "./..."):
                result = "not compiled"
            elif not package(mutant[0]):
                result = "noticed"
            elif not chains():
                result = "noticed by the chains"
            else:
                result = "not noticed" if loop() else "noticed by the loop"
        finally:
            mutant[0].write_text(before)
        counts[result] += 1
        if result == "not noticed":
            print(f"{result}: {shown(mutant)}", flush=True)
        if sum(counts.values()) % 10 == 0:
            print(f"so far: {counts}", flush=True)
    print(f"part {part} of {parts}: {counts}", flush=True)


def change(mutant):
    """Makes a change and returns the text of the file before it."""
    path, number, start, end, new = mutant
    before = path.read_text()
    lines = before.splitlines(keepends=True)
    lines[number] = lines[number][:start] + new + lines[number][end:]
    path.write_text("".join(lines))
    return before


def run(part, parts):
    vectors = pathlib.Path(os.environ["ZENO_DOCS"]) / "wasm-vm/execution-conformance-v1.json"
    chosen = everything()[part::parts]
    counts = dict.fromkeys(("not compiled", "noticed", "noticed by the tests", "not noticed"), 0)
    with tempfile.TemporaryDirectory() as work:
        work = pathlib.Path(work)
        assert build() and tests(), "the code as it is has to pass"
        subprocess.run([BIN / "outcomes", "bases", vectors, "1500", work / "bases"], check=True)
        subprocess.run([BIN / "outcomes", "edges", "4000", work / "edges"], check=True)
        known = {}
        for path in INSTRUMENT[0], RUNTIME[0]:
            for command in sum(commands(path, work), []):
                known[str(command)] = output(command)
                assert len(known[str(command)]) == 64, command
        for mutant in chosen:
            path = mutant[0]
            before = change(mutant)
            try:
                if not build():
                    result = "not compiled"
                elif not all(same(part, known) for part in commands(path, work)):
                    result = "noticed"
                elif not tests():
                    result = "noticed by the tests"
                else:
                    result = "not noticed"
            finally:
                path.write_text(before)
            counts[result] += 1
            if result.startswith("not n") or result.endswith("tests"):
                print(f"{result}: {shown(mutant)}", flush=True)
        print(f"part {part} of {parts}: {counts}", flush=True)


if sys.argv[1:] == ["list"]:
    for mutant in everything(INSTRUMENT + RUNTIME + WORKER):
        print(shown(mutant))
elif sys.argv[1:] == ["list", "executor"]:
    for mutant in prototype():
        print(shown(mutant))
elif len(sys.argv) == 4 and sys.argv[1] in ("run", "vectors", "worker", "executor"):
    modes = {"run": run, "vectors": against_vectors, "worker": against_the_worker, "executor": against_the_executor}
    modes[sys.argv[1]](int(sys.argv[2]), int(sys.argv[3]))
else:
    sys.exit(__doc__)
