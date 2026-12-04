#!/usr/bin/env python3
"""Checks that orimoji writes the same bytes on any number of threads.

Each input is folded every way on 1, 2, 3, 5 and 8 threads and on all the machine has, each run
held to that many CPUs, which is how many threads orimoji then works on. Every run of a way must
write the same bytes, say the same on standard error and end the same, and the fold must unfold to
its input on each of those counts too. A file is folded as a stream, standard input to standard
output; a folder's files are folded together beside themselves, where they group and share an
.orinv. Given no input, the check makes its own, of each kind a squeeze is for and large enough to
be cut into many chunks, and folds examples/data's files together.

With --against, another orimoji folds every input too, on every thread, and must write the same
bytes: a binary, or a git revision, which is built first, into same-output/builds/, and kept there
for the next run. That checks a change meant to leave what orimoji writes as it was.

It runs in a memory cage of its own, a systemd service held to --memory-max (6G unless told
otherwise) with no swap, so that a fold that runs away is killed alone, not the machine with it; it
says at the end how much the cage held at its peak, and stops if anything moves it out. Its work
files are in cargo's target folder, under same-output/, and are deleted as it goes; what the runs of
a way that differed wrote is kept there, in a folder the report names. The report itself is kept
there too, as report-<time>.txt, a dot in it for each run as it ends.

    python3 tools/same_output.py                    # its own inputs
    python3 tools/same_output.py FILE FOLDER ...    # these: a file alone, a folder's files together
    python3 tools/same_output.py --against HEAD     # and the same as the last commit writes

A chunk is about 256 KiB of lines, and a batch of chunks, 4 a thread, is folded at once: its own
largest inputs, 8 MiB (--size), are cut into 32 chunks, more than one batch on up to 7 threads. On
32 threads an input needs more than 32 MiB for a second batch, as catalogames' listing has.

The exit status is 0 when every check passed, 1 when one didn't, 3 when something moved it out of
its memory cage, and 130 when Ctrl-C stopped it.
"""
import argparse
import contextlib
import hashlib
import io
import json
import os
import random
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import time
from dataclasses import dataclass
from itertools import accumulate, islice
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
CPUS = sorted(os.sched_getaffinity(0))
# orimoji's parallel::CHUNK_BYTES: about how many bytes of lines a chunk holds.
CHUNK = 1 << 18
CAGED = "ORIMOJI_SAME_OUTPUT_CAGED"
# Whether this run built an orimoji: the build counts in the memory cage's peak.
BUILT = False
# The cgroup of the memory cage this runs in, once it is checked; None when it runs in none.
CAGE = None

# The ways a file is folded: a name, and what follows `fold`. `refold` folds the file as edited
# (every 7th line left out, every 13th lengthened) with the data of `auto-index`'s fold, as a file
# is folded again after an edit. zstd's own work is on one thread at any level, so a fast one.
STREAM_WAYS = [
    ("auto", []),
    ("auto-index", ["--index"]),
    ("auto-measured", ["--index", "--measure-up-to", "2d"]),
    ("auto-index-cjk", ["--index", "-a", "cjk"]),
    ("none", ["-s", "none"]),
    ("none-whole", ["-s", "none", "--whole"]),
    ("pack", ["-s", "pack"]),
    ("text", ["-s", "text"]),
    ("text-index", ["-s", "text", "--index"]),
    ("table", ["-s", "table"]),
    ("table-index", ["-s", "table", "--index"]),
    ("table-readable", ["-s", "table", "--readable"]),
    ("deflate", ["-s", "deflate"]),
    ("deflate-lean3", ["-s", "deflate", "--lean", "3"]),
    ("deflate-whole", ["-s", "deflate", "--whole"]),
    ("zstd", ["-s", "zstd", "--level", "3"]),
    ("refold", ["--use-fold-data-of"]),
]
# The ways a folder's files are folded together, beside themselves.
SET_WAYS = [
    ("auto", []),
    ("auto-index", ["--index"]),
    ("text-index", ["-s", "text", "--index"]),
    ("table", ["-s", "table"]),
    ("no-orinv", ["--index", "--no-orinv"]),
    ("deflate", ["-s", "deflate"]),
]


def main():
    global CAGE
    args = arguments()
    if not args.no_cage and os.environ.get(CAGED) != "1":
        cage(args.memory_max)
    CAGE = caged(args.memory_max)
    started = time.monotonic()
    counts = thread_counts(args.threads)
    stream_ways, set_ways = chosen_ways(args.ways)
    target = target_folder()
    base = target / "same-output"
    base.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    report = base / f"report-{stamp}.txt"
    # All it says goes to the report as well, a traceback too, to be read after.
    sys.stdout = Both(sys.stdout, open(report, "w", encoding="utf-8"))
    sys.stderr = Both(sys.stderr, sys.stdout.streams[1])
    if args.orimoji:
        binary, made = Path(args.orimoji).resolve(), "given"
    else:
        binary, made = build(REPO, target, "this working tree"), f"built from {tree_state()}"
    other = against(args.against, base) if args.against else None
    print("orimoji, the same on any number of threads")
    print(f"  orimoji   {shown(binary)}: {version(binary)}, {made}")
    turns = "once" if args.repeat == 1 else f"{args.repeat} times"
    print(f"  threads   {', '.join(map(str, counts))}; each run {turns}")
    if other and other[1] == str(other[0]):
        print(f"  against   {shown(other[0])}: {version(other[0])}")
    elif other:
        print(f"  against   {other[1]}: {shown(other[0])}, {version(other[0])}")
    if CAGE:
        print(f"  cage      MemoryMax={args.memory_max}, no swap: {CAGE.rsplit('/', 1)[-1]}")
    else:
        print("  cage      none")
    print(f"  work      {shown(base)}", flush=True)
    tally = Tally(base, stamp)
    with tempfile.TemporaryDirectory(dir=base, prefix="work-") as name:
        work = Path(name)
        # Measured folds buffer their candidates in TMPDIR: on this disk, not a tmpfs.
        os.environ["TMPDIR"] = tempfile.tempdir = str(work)
        inputs = gathered(args.inputs, args.generated, work / "inputs", parse_size(args.size))
        context = Context(binary, other, counts, args.repeat, work, tally)
        stopped = None
        try:
            for item in inputs:
                if item.names is None and stream_ways:
                    check_stream(item, stream_ways, context)
                elif item.names is not None and set_ways:
                    check_set(item, set_ways, context)
        except KeyboardInterrupt:
            stopped = "by Ctrl-C"
            print(" stopped by Ctrl-C", flush=True)
        except LeftCage as left:
            stopped = "on leaving its memory cage"
            print(f" STOPPED: {left}", flush=True)
    tally.report(time.monotonic() - started, cage_peak(), BUILT, stopped)
    print(f"This report is kept in {shown(report)}", flush=True)
    if stopped:
        sys.exit(130 if stopped == "by Ctrl-C" else 3)
    sys.exit(1 if tally.failures else 0)


def arguments():
    parser = argparse.ArgumentParser(
        description="Check that orimoji writes the same bytes on any number of threads.",
        epilog="Ways a file is folded: "
        + ", ".join(name for name, _ in STREAM_WAYS)
        + ". Ways a folder's files are: "
        + ", ".join(name for name, _ in SET_WAYS)
        + ".",
    )
    parser.add_argument(
        "inputs",
        nargs="*",
        metavar="FILE or FOLDER",
        help="a file, folded as a stream; a folder, its files folded together (default: inputs "
        "of its own, and examples/data's files together)",
    )
    parser.add_argument(
        "--threads",
        default="1,2,3,5,8,all",
        help="the thread counts, `all` for every CPU this may use (default: %(default)s)",
    )
    parser.add_argument(
        "--repeat", type=int, default=1, help="run each count this many times (default: 1)"
    )
    parser.add_argument("--ways", help="only these ways, by name, comma-separated")
    parser.add_argument(
        "--against", help="an orimoji binary, or a git revision to build, to write the same bytes"
    )
    parser.add_argument(
        "--orimoji", help="the binary to check (default: built from this working tree)"
    )
    parser.add_argument(
        "--generated",
        action="store_true",
        help="fold its own inputs as well as those given",
    )
    parser.add_argument(
        "--size", default="8M", help="the size of each input it makes (default: %(default)s)"
    )
    parser.add_argument(
        "--memory-max", default="6G", help="the memory cage's limit (default: %(default)s)"
    )
    parser.add_argument("--no-cage", action="store_true", help="run without a memory cage")
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error("--repeat is 1 or more")
    if not re.fullmatch(r"\d+[KMGT]?", args.memory_max):
        parser.error("--memory-max is bytes, or a number and K, M, G or T")
    return args


def cage(memory_max):
    """This script run again in a memory cage of its own, a service: from here on, this process
    only passes on what it is given and gives back how it ended.

    A service, not a scope around this process, since a terminal may move what runs on it out of
    a scope: Konsole moves the processes of each tab into a cgroup of its own, with no limit, within
    seconds. On a terminal, the service has one of its own, which systemd-run passes the keys to,
    Ctrl-C too; otherwise it writes where this process does, and Ctrl-C reaches this process only.
    """
    if shutil.which("systemd-run") is None:
        sys.exit(
            "same_output.py: systemd-run isn't here to make the memory cage; "
            "--no-cage runs without one"
        )
    os.environ[CAGED] = "1"
    unit = f"orimoji-same-output-{os.getpid()}.service"
    terminal = all(os.isatty(fd) for fd in (0, 1, 2))
    command = [
        "systemd-run", "--user", f"--unit={unit}",
        "--description=orimoji, the same on any number of threads",
        "--pty" if terminal else "--pipe", "--wait", "--collect", "--quiet", "--same-dir",
        "--service-type=exec", "-p", f"MemoryMax={memory_max}", "-p", "MemorySwapMax=0",
        # An orimoji the kernel kills for its memory is a check that failed, not the end of all.
        "-p", "OOMPolicy=continue",
        # This environment, by name: what is given as an argument, any user may read.
        *(f"--setenv={name}" for name, value in os.environ.items() if passed(name, value)),
        sys.executable, *sys.argv,
    ]  # fmt: skip
    if terminal:
        os.execvp(command[0], command)
    # systemd-run would end on Ctrl-C and leave the service running, so it runs in a session of its
    # own, out of the terminal's reach, and this process passes Ctrl-C on to the service, as any
    # signal that would end this process: again until it lands, as the service may not be up yet.
    asked = []
    for each in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(each, lambda *_: asked.append(True))
    child = subprocess.Popen(command, start_new_session=True)
    while True:
        try:
            status = child.wait(timeout=0.1)
        except subprocess.TimeoutExpired:
            if asked and interrupted(unit):
                asked.clear()
            continue
        sys.exit(status if status >= 0 else 128 - status)


def interrupted(unit):
    """Whether Ctrl-C's signal went to every process of the service `unit`."""
    kill = ["systemctl", "--user", "kill", "--signal=SIGINT", unit]
    return subprocess.run(kill, capture_output=True).returncode == 0


# What systemd sets for a service of its own, which the caller's mustn't stand in for.
SERVICE_OWN = {
    "INVOCATION_ID", "JOURNAL_STREAM", "LISTEN_FDNAMES", "LISTEN_FDS", "LISTEN_PID", "MAINPID",
    "MANAGERPID", "MEMORY_PRESSURE_WATCH", "MEMORY_PRESSURE_WRITE", "NOTIFY_SOCKET",
    "SYSTEMD_EXEC_PID", "WATCHDOG_PID", "WATCHDOG_USEC",
}  # fmt: skip


def passed(name, value):
    """Whether the variable `name` goes to the caged service: any systemd takes, but its own."""
    try:
        value.encode("utf-8")
    except UnicodeEncodeError:
        return False
    return (
        re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name) is not None
        and name not in SERVICE_OWN
        and not re.search(r"[\x00-\x08\x0b-\x1f\x7f]", value)
    )


class LeftCage(Exception):
    """This process is no longer in the memory cage it began in."""


def cgroup():
    """The cgroup this process is in, its path in the unified hierarchy; None if it can't tell."""
    try:
        lines = Path("/proc/self/cgroup").read_text().splitlines()
    except OSError:
        return None
    return next((line[3:] for line in lines if line.startswith("0::")), None)


def caged(memory_max):
    """The cgroup of the memory cage this process is in, having checked that it limits memory to
    `memory_max` with no swap; None when not caged. Exits when the cage isn't what was asked."""
    if os.environ.get(CAGED) != "1":
        return None
    group = cgroup()
    folder = Path(f"/sys/fs/cgroup{group}")
    try:
        limit = (folder / "memory.max").read_text().strip()
        swap = (folder / "memory.swap.max").read_text().strip()
    except OSError:
        sys.exit(f"same_output.py: can't read the memory cage's limits, in {group}")
    page = os.sysconf("SC_PAGE_SIZE")
    if limit != str(parse_size(memory_max) // page * page) or swap != "0":
        sys.exit(
            f"same_output.py: the memory cage, {group}, limits memory to {limit} bytes and swap "
            f"to {swap}, not to {memory_max} and none"
        )
    return group


def still_caged():
    """Raises LeftCage if something has moved this process out of its memory cage: what it starts
    from then on would no longer be held to the cage's limit."""
    if CAGE is not None and (now := cgroup()) != CAGE:
        unit = CAGE.rsplit("/", 1)[-1]
        raise LeftCage(f"something moved this run out of its memory cage, {unit}, into {now}")


class Both:
    """Two streams written as one: what is printed, and the report."""

    def __init__(self, *streams):
        self.streams = streams

    def write(self, text):
        for stream in self.streams:
            stream.write(text)
        return len(text)

    def flush(self):
        for stream in self.streams:
            stream.flush()


def cage_peak():
    """The most the memory cage has held, in MiB; None outside one."""
    if CAGE is None or cgroup() != CAGE:
        return None
    try:
        return int(Path(f"/sys/fs/cgroup{CAGE}/memory.peak").read_text()) >> 20
    except (OSError, ValueError):
        return None


def thread_counts(text):
    """The thread counts asked for, `all` being every CPU this may use; those past it left out."""
    counts = []
    for item in text.split(","):
        item = item.strip()
        if item == "all":
            count = len(CPUS)
        elif item.isdigit() and int(item) >= 1:
            count = int(item)
        else:
            sys.exit(f"same_output.py: `{item}` is no thread count: 1 or more, or all")
        if count > len(CPUS):
            print(f"(left out {count} threads: this may use {len(CPUS)} CPUs)")
        elif count not in counts:
            counts.append(count)
    return counts


def chosen_ways(names):
    """The ways a file and a folder are folded, as --ways chose them: `refold` brings in
    `auto-index`, whose fold it folds with."""
    if not names:
        return STREAM_WAYS, SET_WAYS
    wanted = {name.strip() for name in names.split(",")}
    known = {name for name, _ in STREAM_WAYS + SET_WAYS}
    if wanted - known:
        sys.exit(f"same_output.py: no way called {', '.join(sorted(wanted - known))}")
    if "refold" in wanted:
        wanted.add("auto-index")
    return (
        [way for way in STREAM_WAYS if way[0] in wanted],
        [way for way in SET_WAYS if way[0] in wanted],
    )


def parse_size(text):
    """Bytes in `text`: a number, then K, M, G or T, binary."""
    match = re.fullmatch(r"(\d+(?:\.\d+)?)([KMGT]?)", text.strip())
    if not match:
        sys.exit(f"same_output.py: `{text}` is no size")
    unit = {"": 1, "K": 1 << 10, "M": 1 << 20, "G": 1 << 30, "T": 1 << 40}[match[2]]
    return int(float(match[1]) * unit)


def target_folder():
    """cargo's target folder for this repository."""
    try:
        meta = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps"],
            cwd=REPO, capture_output=True, text=True, check=True,
        )  # fmt: skip
        return Path(json.loads(meta.stdout)["target_directory"])
    except (OSError, subprocess.CalledProcessError, ValueError, KeyError):
        return REPO / "target"


def build(source, target, what):
    """orimoji built for release from `source`, which is `what`, into `target`: the binary."""
    global BUILT
    BUILT = True
    print(f"building orimoji from {what} for release ...", flush=True)
    built = subprocess.run(
        ["cargo", "build", "--release", "--quiet", "--target-dir", str(target)], cwd=source
    )
    if built.returncode != 0:
        sys.exit(f"same_output.py: {source} doesn't build")
    return target / "release" / "orimoji"


def against(what, base):
    """The other orimoji, and what to call it: `what` itself if it is a file, or else the git
    revision it names, built once into same-output/builds/<commit>."""
    path = Path(what)
    if path.is_file():
        return path.resolve(), str(path.resolve())
    try:
        commit = git("rev-parse", "--verify", f"{what}^{{commit}}")
    except subprocess.CalledProcessError:
        sys.exit(f"same_output.py: `{what}` is neither a file nor a git revision")
    home = base / "builds" / commit
    binary = home / "target" / "release" / "orimoji"
    if not binary.exists():
        source = home / "source"
        if source.exists():  # a build cut short
            shutil.rmtree(source)
        source.mkdir(parents=True)
        tar = subprocess.run(["git", "archive", commit], cwd=REPO, capture_output=True, check=True)
        with tarfile.open(fileobj=io.BytesIO(tar.stdout)) as archive:
            try:
                archive.extractall(source, filter="data")
            except TypeError:  # a Python before 3.12
                archive.extractall(source)
        build(source, home / "target", f"{what} ({commit[:10]})")
    return binary, f"{what} ({commit[:10]})"


def git(*args):
    return subprocess.run(
        ["git", *args], cwd=REPO, capture_output=True, text=True, check=True
    ).stdout.strip()


def tree_state():
    """The commit the working tree is at, and whether what orimoji is built from has changed."""
    try:
        changed = git("status", "--porcelain", "--", "src", "Cargo.toml", "Cargo.lock")
        return f"{git('rev-parse', '--short', 'HEAD')}" + (" with changes" if changed else "")
    except (OSError, subprocess.CalledProcessError):
        return "this working tree"


def version(binary):
    try:
        said = subprocess.run([binary, "--version"], capture_output=True, text=True)
        return said.stdout.strip() or "no version"
    except OSError as error:
        sys.exit(f"same_output.py: {binary}: {error}")


@dataclass(frozen=True)
class Outcome:
    """How a run ended: its exit status (negative, the signal that ended it), a digest of what it
    wrote, how many bytes that was, and what it said on standard error."""

    status: int
    digest: str
    size: int
    said: str

    def trouble(self):
        """What went wrong beyond a refusal, which orimoji ends with 1; None if nothing did."""
        if self.status in (0, 1):
            return None
        if self.status == 101:
            return "PANICKED"
        if self.status == 2:
            return "USAGE ERROR"
        if self.status < 0:
            try:
                name = signal.Signals(-self.status).name
            except ValueError:
                name = f"signal {-self.status}"
            hint = " (out of memory in the cage? see --memory-max)" if name == "SIGKILL" else ""
            return f"KILLED by {name}{hint}"
        return f"EXITED {self.status}"

    def first_said(self):
        """The first thing it said, without orimoji's name, cut at 100 characters."""
        lines = [line for line in self.said.splitlines() if line.strip()]
        first = lines[0].removeprefix("orimoji: ") if lines else "nothing"
        return first if len(first) <= 100 else first[:99] + "…"


def run(command, cpus, cwd, stdin=None, save=None):
    """`command` run from `cwd` on the first `cpus` CPUs this script may use, reading `stdin`: how
    it ended, its standard output hashed as it comes, and written to `save` too when given."""
    still_caged()
    digest, size = hashlib.sha256(), 0
    with contextlib.ExitStack() as stack:
        source = stack.enter_context(open(stdin or os.devnull, "rb"))
        said = stack.enter_context(tempfile.TemporaryFile())
        copy = stack.enter_context(open(save, "wb")) if save else None
        # The child takes this process's CPUs as it starts: as many threads as orimoji works on.
        os.sched_setaffinity(0, CPUS[:cpus])
        try:
            child = subprocess.Popen(
                [str(part) for part in command],
                cwd=cwd, stdin=source, stdout=subprocess.PIPE, stderr=said,
            )  # fmt: skip
        finally:
            os.sched_setaffinity(0, CPUS)
        with child.stdout:
            for block in iter(lambda: child.stdout.read(1 << 20), b""):
                digest.update(block)
                size += len(block)
                if copy:
                    copy.write(block)
        status = child.wait()
        still_caged()
        said.seek(0)
        text = said.read().decode("utf-8", "replace")
    return Outcome(status, digest.hexdigest(), size, text)


def digest_of(path):
    digest = hashlib.sha256()
    with open(path, "rb") as file:
        for block in iter(lambda: file.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def files_digest(folder, names):
    """A digest of the files `names` in `folder`, their names and bytes; and their size."""
    digests = {name: digest_of(folder / name) for name in names if (folder / name).is_file()}
    missing = [name for name in names if name not in digests]
    whole = json.dumps({"files": digests, "missing": missing}, sort_keys=True)
    size = sum((folder / name).stat().st_size for name in digests)
    return hashlib.sha256(whole.encode()).hexdigest(), size


def fresh(path, work):
    """`path`, an empty folder in the work folder `work`: emptied if it was there."""
    remove(path, work)
    path.mkdir()
    return path


def remove(path, work):
    """The folder `path` deleted, if it is there: only ever one right in the work folder `work`."""
    if path.resolve().parent != work.resolve():
        raise ValueError(f"{path} isn't in the work folder")
    if path.exists():
        shutil.rmtree(path)


def shown(path):
    """`path`, from the repository if it is in it."""
    try:
        return str(Path(path).resolve().relative_to(REPO))
    except ValueError:
        return str(path)


def label_path(text):
    return re.sub(r"[^\w.+-]+", "_", text).strip("_") or "input"


@dataclass
class Item:
    """An input: a file folded as a stream (`names` None), or the files `names` in the folder
    `path`, folded together."""

    label: str
    path: Path
    names: list = None
    made: bool = False


@dataclass
class Context:
    binary: Path
    other: tuple
    counts: list
    repeat: int
    work: Path
    tally: "Tally"


class Tally:
    """The checks done, the failures among them, and where what the failed ones wrote is kept."""

    def __init__(self, base, stamp):
        self.base, self.stamp, self.checks, self.failures, self.folder = base, stamp, 0, [], None

    def kept(self, *parts):
        """A folder to keep what a failed check wrote in, made on first use."""
        if self.folder is None:
            self.folder = self.base / f"kept-{self.stamp}"
        folder = self.folder.joinpath(*map(label_path, parts))
        folder.mkdir(parents=True, exist_ok=True)
        return folder

    def report(self, seconds, peak, built, stopped):
        spent = f"{int(seconds // 60)} min {seconds % 60:.0f} s"
        memory = ""
        if peak is not None:
            also = ", and the build" if built else ""
            memory = f" At its peak the memory cage held {peak:,} MiB"
            memory += f" (files cached included{also})."
        print()
        if stopped:
            failed = f", {len(self.failures)} of them FAILED" if self.failures else ", all passed"
            print(f"Stopped {stopped} after {self.checks} checks{failed}, in {spent}.{memory}")
        elif not self.failures:
            print(f"All {self.checks} checks passed, in {spent}.{memory}")
            return
        else:
            print(f"{len(self.failures)} of {self.checks} checks FAILED, in {spent}.{memory}")
        for failure in self.failures:
            print(f"  {failure}")
        if self.folder:
            print(f"What they wrote is kept in {shown(self.folder)}")


def check_stream(item, ways, context):
    """Every way of folding the file `item`, on every count."""
    work = context.work
    print(f"\n{item.label} ({item.path.stat().st_size / (1 << 20):.1f} MiB)", flush=True)
    expected = digest_of(item.path)
    earlier = work / "earlier.folded"
    earlier.unlink(missing_ok=True)
    edit = None
    for name, args in ways:
        source, want = item.path, expected
        if name == "refold":
            if not earlier.exists():
                print(f"  {name:<16}left out: auto-index wrote no fold to fold with")
                continue
            if edit is None:
                edit = work / "edited"
                edit.write_bytes(edited(item.path.read_bytes()))
            source, want, args = edit, digest_of(edit), [*args, earlier]
        way = Stream(item, args, source, work)
        first = check(item, name, way, context, want)
        if name == "auto-index" and first and first.status == 0:
            way.folded.replace(earlier)
        else:
            way.folded.unlink(missing_ok=True)
    earlier.unlink(missing_ok=True)
    if edit:
        edit.unlink()


def check_set(item, ways, context):
    """Every way of folding the files of the folder `item` together, on every count."""
    total = sum((item.path / file).stat().st_size for file in item.names)
    size = f"{total / (1 << 20):.1f} MiB"
    print(f"\n{item.label}: {len(item.names)} files together ({size})", flush=True)
    expected, _ = files_digest(item.path, item.names)
    for name, args in ways:
        check(item, name, Set(item, args, context.work), context, expected)
    for leftover in ("run", "back", "earlier"):
        remove(context.work / leftover, context.work)


class Stream:
    """A file folded one way as a stream, standard input to standard output, and unfolded so: the
    first fold is kept in work/folded to unfold."""

    def __init__(self, item, args, source, work):
        self.item, self.args, self.source, self.work = item, args, source, work
        self.folded = work / "folded"

    def fold(self, binary, cpus, first=False):
        save = self.folded if first else None
        return run([binary, "fold", *self.args], cpus, self.work, self.source, save)

    def unfold(self, binary, cpus):
        return run([binary, "unfold"], cpus, self.work, self.folded)

    def keep_fold(self, binary, cpus, folder, name):
        """The fold run again, what it wrote kept in `folder`: `name`.out, `name`.err."""
        self.keep_input(folder)
        out = folder / f"{name}.out"
        again = run([binary, "fold", *self.args], cpus, self.work, self.source, out)
        (folder / f"{name}.err").write_text(again.said)
        return again

    def keep_unfold(self, binary, cpus, folder, name):
        """The fold that didn't unfold right kept in `folder` as `folded`, and its unfold run
        again, what that wrote kept as `name`.unfolded and `name`.err."""
        self.keep_input(folder)
        if not (folder / "folded").exists():
            shutil.copyfile(self.folded, folder / "folded")
        out = folder / f"{name}.unfolded"
        again = run([binary, "unfold"], cpus, self.work, self.folded, out)
        (folder / f"{name}.err").write_text(again.said)

    def keep_input(self, folder):
        """The input kept beside the way's folder, if this check made it, which is deleted after;
        and in the way's folder, an edited one as `input`, and the earlier fold it was folded with
        as `earlier.folded`."""
        made = folder.parent / self.item.path.name
        if self.item.made and not made.exists():
            shutil.copyfile(self.item.path, made)
        if self.source != self.item.path and not (folder / "input").exists():
            shutil.copyfile(self.source, folder / "input")
        if "--use-fold-data-of" in self.args and not (folder / "earlier.folded").exists():
            earlier = self.args[self.args.index("--use-fold-data-of") + 1]
            shutil.copyfile(earlier, folder / "earlier.folded")


class Set:
    """A folder's files folded one way together, beside themselves, in a folder of the same name
    in work/run, and unfolded so in work/back: what the first fold wrote is kept in work/earlier to
    unfold."""

    def __init__(self, item, args, work):
        self.item, self.args, self.work = item, args, work
        self.name = item.path.name
        self.written = []

    def fold(self, binary, cpus, first=False):
        place = fresh(self.work / "run", self.work)
        outcome, written = self.fold_in(place, binary, cpus)
        if first:
            self.written = written
            earlier = fresh(self.work / "earlier", self.work) / self.name
            earlier.mkdir()
            for file in written:
                shutil.copyfile(place / self.name / file, earlier / file)
        return outcome

    def fold_in(self, place, binary, cpus):
        """The files copied into a folder in `place`, and folded together there: how it ended, its
        digest that of every file it wrote; and their names."""
        folder = place / self.name
        folder.mkdir()
        for file in self.item.names:
            shutil.copyfile(self.item.path / file, folder / file)
        paths = [f"{self.name}/{file}" for file in self.item.names]
        outcome = run([binary, "fold", *self.args, *paths], cpus, place)
        names = set(self.item.names)
        written = sorted(entry.name for entry in folder.iterdir() if entry.name not in names)
        digest, size = files_digest(folder, written)
        return Outcome(outcome.status, digest, size, outcome.said), written

    def unfold(self, binary, cpus, place=None):
        """What the first fold wrote, copied into a folder in `place` (work/back unless given) and
        unfolded there: how it ended, its digest that of the files it should give back."""
        place = place or fresh(self.work / "back", self.work)
        folder = place / self.name
        folder.mkdir()
        for file in self.written:
            shutil.copyfile(self.work / "earlier" / self.name / file, folder / file)
        folded = [f"{self.name}/{file}" for file in self.written if file.endswith(FOLDED)]
        outcome = run([binary, "unfold", *folded], cpus, place)
        digest, size = files_digest(folder, self.item.names)
        return Outcome(outcome.status, digest, size, outcome.said)

    def keep_fold(self, binary, cpus, folder, name):
        """The fold run again in `folder`/`name`, what it wrote kept there."""
        self.keep_input(folder)
        place = folder / name
        place.mkdir()
        outcome, _ = self.fold_in(place, binary, cpus)
        (place / "said.err").write_text(outcome.said)
        return outcome

    def keep_unfold(self, binary, cpus, folder, name):
        """What the first fold wrote, unfolded again in `folder`/`name`, all of it kept there."""
        self.keep_input(folder)
        place = folder / name
        place.mkdir()
        outcome = self.unfold(binary, cpus, place)
        (place / "said.err").write_text(outcome.said)

    def keep_input(self, folder):
        made = folder.parent / self.name
        if self.item.made and not made.exists():
            shutil.copytree(self.item.path, made)


FOLDED = (".ori", ".folded")


def check(item, name, way, context, expected):
    """The way `name` of folding `item`, on every count, printed and counted: how its first run
    ended when the check passed, and None when it didn't."""
    started = time.monotonic()
    print(f"  {name:<16}", end="", flush=True)
    binary, repeat = context.binary, context.repeat
    runs = []
    for cpus in context.counts:
        for turn in range(repeat):
            runs.append((cpus, turn, way.fold(binary, cpus, first=not runs)))
            print(".", end="", flush=True)
    groups = {}
    for cpus, turn, outcome in runs:
        groups.setdefault(outcome_key(outcome), []).append((cpus, turn, outcome))
    first = runs[0][2]
    parts, failed = [], []

    def say(text, failure=False):
        parts.append(text)
        if failure:
            failed.append(text)

    if len(groups) > 1:
        say("DIFFERS " + differences(list(groups.values()), repeat), failure=True)
        for cpus, turn, outcome in (members[0] for members in groups.values()):
            folder = context.tally.kept(item.label, name)
            again = way.keep_fold(binary, cpus, folder, run_name(cpus, turn, repeat))
            if outcome_key(again) != outcome_key(outcome):
                say(f"(run again to be kept, on {cpus} it wrote something else again)")
    elif first.trouble():
        say(f"{first.trouble()} on every count: {first.first_said()}", failure=True)
    elif first.status == 1:
        say(f"refused alike on every count: {first.first_said()}")
    else:
        say("same on every count")
    if first.status == 0 and len(groups) == 1:
        wrong = []
        for cpus in context.counts:
            for turn in range(repeat):
                back = way.unfold(binary, cpus)
                print(".", end="", flush=True)
                if back.status != 0 or back.digest != expected:
                    why = back.trouble() or ("refused" if back.status else "not its input")
                    wrong.append((cpus, turn, why))
        if wrong:
            where = [f"{count_name(cpus, turn, repeat)} ({why})" for cpus, turn, why in wrong]
            say(f"UNFOLDS WRONG on {', '.join(where)}", failure=True)
            for cpus, turn, _ in wrong:
                folder = context.tally.kept(item.label, name)
                way.keep_unfold(binary, cpus, folder, run_name(cpus, turn, repeat))
        else:
            say("unfolds back on every count")
    if context.other and len(groups) == 1:
        other, label = context.other
        theirs = way.fold(other, len(CPUS))
        print(".", end="", flush=True)
        if (theirs.status, theirs.digest) == (first.status, first.digest):
            say(f"the same as {label}")
        else:
            say(f"DIFFERS from {label}: {brief(theirs)}, against {brief(first)}", failure=True)
            folder = context.tally.kept(item.label, name)
            way.keep_fold(other, len(CPUS), folder, "theirs")
            way.keep_fold(binary, len(CPUS), folder, "ours")
    print(" " + "; ".join(parts) + f"   {time.monotonic() - started:.1f} s", flush=True)
    context.tally.checks += 1
    if failed:
        context.tally.failures.append(f"{item.label}, {name}: " + "; ".join(failed))
    return None if failed else first


def outcome_key(outcome):
    return (outcome.status, outcome.digest, outcome.said)


def count_name(cpus, turn, repeat):
    return f"{cpus}" + (f" (run {turn + 1})" if repeat > 1 else "")


def run_name(cpus, turn, repeat):
    return f"threads-{cpus}" + (f"-run-{turn + 1}" if repeat > 1 else "")


def differences(groups, repeat):
    """What each group of runs that agreed among themselves wrote, and on which counts; and, where
    they said different things, the first line of it that differs."""
    parts = []
    for members in groups:
        where = ", ".join(count_name(cpus, turn, repeat) for cpus, turn, _ in members)
        parts.append(f"on {where}: {brief(members[0][2])}")
    said = [members[0][2].said.splitlines() for members in groups]
    longest = max(map(len, said))
    said = [lines + ["(nothing)"] * (longest - len(lines)) for lines in said]
    at = next((at for at in range(longest) if len({lines[at] for lines in said}) > 1), None)
    if at is not None:
        parts.append("said differently: " + " / ".join(f"`{lines[at][:80]}`" for lines in said))
    return " | ".join(parts)


def brief(outcome):
    """What a run wrote, in brief, and how it ended if not well."""
    ended = outcome.trouble() or ("refused" if outcome.status else "")
    return f"{outcome.size:,} bytes, sha256 {outcome.digest[:12]}" + (f", {ended}" if ended else "")


def edited(data):
    """`data` as after an edit: every 7th line left out, every 13th lengthened."""
    lines = data.split(b"\n")
    return b"\n".join(
        line + (b" (edited %d)" % at if at % 13 == 0 else b"")
        for at, line in enumerate(lines)
        if at % 7 != 6
    )


def gathered(paths, generated, folder, size):
    """The inputs: those given, a folder's files together; its own when none is, or with
    --generated."""
    inputs = []
    if not paths or generated:
        inputs += made_inputs(folder, size)
    for given in paths:
        path = Path(given).resolve()
        if path.is_dir():
            names = sorted(
                entry.name
                for entry in path.iterdir()
                if entry.is_file()
                and not entry.name.startswith(".")
                and not entry.name.endswith((".ori", ".orinv", ".folded"))
            )
            if not names:
                sys.exit(f"same_output.py: {given} holds no file to fold")
            inputs.append(Item(given, path, names))
        elif path.is_file():
            inputs.append(Item(given, path))
        else:
            sys.exit(f"same_output.py: {given}: no such file or folder")
    return inputs


# Inputs of its own: the same on every run, of each kind a squeeze is for.

BANDS = [
    "Too Few Reviews", "Overwhelmingly Negative", "Very Negative", "Negative", "Mostly Negative",
    "Mixed", "Mostly Positive", "Positive", "Very Positive", "Overwhelmingly Positive",
]  # fmt: skip
DRAWINGS = [
    "small_braille_kirino.txt", "small_filled_blocks_miku.txt", "long_ascii_anime_postergirl.txt",
]  # fmt: skip


def made_inputs(folder, size):
    """Inputs of its own, written into `folder`: prose, a table, hexadecimal lines, drawings and
    bytes that aren't text, each about `size` bytes; a folder of smaller ones of every kind, a few
    larger than a chunk; and examples/data's files."""
    print(f"making inputs of {size / (1 << 20):.1f} MiB ...", flush=True)
    folder.mkdir()
    rng = random.Random(20261204)
    words = made_up_words(rng, 60_000)
    weights = list(accumulate(1 / (rank + 1) for rank in range(len(words))))
    made = {
        "prose.txt": prose(rng, words, weights, size).encode(),
        "table.tsv": table(rng, words, weights, size).encode(),
        "hex.txt": hexadecimal(rng, size // 2).encode(),
        "drawings.txt": drawings(rng, size // 2).encode(),
        "bytes.bin": not_text(rng, min(size, 2 << 20)),
    }
    inputs = []
    for name, data in made.items():
        (folder / name).write_bytes(data)
        inputs.append(Item(name, folder / name, made=True))
    inputs.append(a_set(rng, words, weights, folder / "together"))
    examples = folder / "examples"
    examples.mkdir()
    data = REPO / "examples" / "data"
    for path in sorted(data.iterdir()) + sorted((data / "biblical_text_multiple").glob("*")):
        if path.is_file() and not path.name.endswith(".ori"):
            shutil.copyfile(path, examples / path.name)
    names = sorted(entry.name for entry in examples.iterdir())
    inputs.append(Item("examples/data", examples, names, made=True))
    return inputs


def a_set(rng, words, weights, folder):
    """Files to fold together: prose in two made-up languages, tables, drawings and hexadecimal
    lines, most of a chunk or less, which fold each on a thread of its own, and three larger,
    which fold one at a time on every thread."""
    folder.mkdir()
    other = made_up_words(random.Random(2), 20_000)
    other_weights = list(accumulate(1 / (rank + 1) for rank in range(len(other))))
    # Each kind: its name, its suffix, its files' sizes in KiB, and how one is made.
    kinds = [
        ("notes", ".txt", [3, 6, 12, 24, 48, 96, 180, 250, 600],
         lambda n: prose(rng, words, weights, n)),
        ("letters", ".txt", [5, 20, 80, 1400], lambda n: prose(rng, other, other_weights, n)),
        ("catalogue", ".tsv", [10, 40, 120, 240, 1000], lambda n: table(rng, words, weights, n)),
        ("drawing", ".txt", [4, 30, 200], lambda n: drawings(rng, n)),
        ("hashes", ".txt", [20, 300], lambda n: hexadecimal(rng, n)),
    ]  # fmt: skip
    for kind, suffix, sizes, make in kinds:
        for at, kib in enumerate(sizes, 1):
            (folder / f"{kind}-{at:02}{suffix}").write_text(make(kib << 10), encoding="utf-8")
    names = sorted(entry.name for entry in folder.iterdir())
    return Item("together", folder, names, made=True)


def made_up_words(rng, count):
    """`count` words of a made-up language, longer as they get rarer, and a few in Han
    characters."""
    onsets = "b c d f g h j k l m n p r s t v w z br ch dr gr pl qu sh st th tr".split() + [""]
    nuclei = "a e i o u ai au ea ee ou y é ü".split()
    codas = ["", "", "", "n", "r", "s", "t", "l", "m", "nd", "st", "ck", "ng", "ß"]
    words, seen = [], set()
    while len(words) < count:
        if rng.random() < 0.01:
            word = "".join(chr(rng.randint(0x4E00, 0x9FA5)) for _ in range(rng.randint(1, 3)))
        else:
            syllables = 1 + int(rng.expovariate(1.2) + 3 * len(words) / count)
            word = "".join(
                rng.choice(onsets) + rng.choice(nuclei) + rng.choice(codas)
                for _ in range(syllables)
            )
        if word not in seen:
            seen.add(word)
            words.append(word)
    return words


def word_stream(rng, words, weights):
    while True:
        yield from rng.choices(words, cum_weights=weights, k=8192)


def prose(rng, words, weights, size):
    """About `size` bytes of made-up prose: numbered verses, paragraphs, now and then a long line,
    and past a megabyte, one line longer than a chunk."""
    stream = word_stream(rng, words, weights)
    lines, total, chapter, verse = [], 0, 1, 0
    longest = size // 2 if size > 4 * CHUNK else None
    while total < size:
        if longest is not None and total >= longest:
            count, longest = (CHUNK + 50_000) // 6, None
        elif rng.random() < 0.01:
            count = rng.randint(200, 900)
        else:
            count = rng.randint(4, 22)
        sentence = " ".join(islice(stream, count))
        sentence = sentence[:1].upper() + sentence[1:] + rng.choice(".....;:!?")
        verse += 1
        line = f"[{chapter}:{verse}] {sentence}" if rng.random() < 0.7 else sentence
        lines.append(line)
        total += len(line.encode()) + 1
        if rng.random() < 0.04:
            lines.append("")
            total += 1
            if rng.random() < 0.3:
                chapter, verse = chapter + 1, 0
    return "\n".join(lines) + "\n"


def table(rng, words, weights, size):
    """About `size` bytes of a made-up catalogue, a row a line, its cells split by tabs and shaped
    as catalogames' listing's are: ids rising, kinds, bands, scores, dates, lists of systems,
    languages and tags, names; `?` where a cell is unknown."""
    stream = word_stream(rng, words, weights)
    tags = [word.capitalize() for word in words[40:440]]
    tag_weights = list(accumulate(1 / (rank + 1) for rank in range(len(tags))))
    languages = ["English"] + [word.capitalize() for word in words[500:530]]
    columns = "id kind band score reviews released systems early verdict languages tags name"
    lines = ["# " + "\t".join(columns.split()), "# made up by tools/same_output.py; ? is unknown"]
    total, app = sum(len(line) + 1 for line in lines), 0

    def known(value):
        return value if rng.random() > 0.03 else "?"

    while total < size:
        app += rng.choice((10, 10, 10, 20, 30, 40, 70, 110, 990))
        systems = [name for name in ("Windows", "macOS", "Linux") if rng.random() < 0.6]
        spoken = set(rng.choices(languages, k=rng.randint(1, 12)))
        tagged = dict.fromkeys(rng.choices(tags, cum_weights=tag_weights, k=rng.randint(0, 20)))
        row = [
            str(app),
            rng.choices(("game", "music", "advertising"), weights=(92, 6, 2))[0],
            known(rng.choice(BANDS)),
            known(str(rng.randint(0, 100))),
            known(str(int(rng.lognormvariate(3, 2)))),
            known(f"{rng.randint(1997, 2026)}-{rng.randint(1, 12):02}-{rng.randint(1, 28):02}"),
            ",".join(systems) or "Windows",
            rng.choice("0001"),
            rng.choice(("Unknown", "Unsupported", "Playable", "Verified")),
            ",".join(sorted(spoken, key=languages.index)),
            ",".join(tagged),
            " ".join(islice(stream, rng.randint(1, 5))).title(),
        ]
        line = "\t".join(row)
        lines.append(line)
        total += len(line.encode()) + 1
    return "\n".join(lines) + "\n"


def hexadecimal(rng, size):
    """About `size` bytes of hexadecimal lines, pack's own kind of text: most 64 digits long, a few
    empty or hundreds long, across pack's segments of 256 digits."""
    lines, total = [], 0
    while total < size:
        count = 64
        if rng.random() < 0.05:
            count = rng.choice((0, 1, 255, 256, 257, rng.randint(2, 900)))
        lines.append(f"{rng.getrandbits(4 * count):0{count}x}" if count else "")
        total += count + 1
    return "\n".join(lines) + "\n"


def drawings(rng, size):
    """About `size` bytes of terminal drawings: the lines of examples/data's, each with one
    character in 20 swapped for another they use."""
    data = REPO / "examples" / "data"
    text = [(data / name).read_text(encoding="utf-8") for name in DRAWINGS]
    source = [line for drawing in text for line in drawing.splitlines() if line]
    characters = sorted({character for line in source for character in line} - {"\x1b"})
    lines, total = [], 0
    while total < size:
        line = list(rng.choice(source))
        for _ in range(len(line) // 20):
            at = rng.randrange(len(line))
            if line[at] != "\x1b":
                line[at] = rng.choice(characters)
        text = "".join(line)
        lines.append(text)
        total += len(text.encode()) + 1
    return "\n".join(lines) + "\n"


def not_text(rng, size):
    """About `size` bytes that aren't UTF-8: stretches repeated with a few bytes changed, and
    newlines between them, as data folded as bytes has."""
    stretches = [rng.randbytes(rng.randint(8, 200)) for _ in range(300)]
    out = bytearray()
    while len(out) < size:
        piece = bytearray(rng.choice(stretches))
        for _ in range(len(piece) // 16):
            piece[rng.randrange(len(piece))] = rng.randrange(256)
        out += piece
        if rng.random() < 0.6:
            out += b"\n"
    return bytes(out)


if __name__ == "__main__":
    main()
