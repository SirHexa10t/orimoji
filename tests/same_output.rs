//! orimoji writes the same on any number of threads. Every way of folding an input, a file as a
//! stream and a folder's files together, is run on 1 and 2 CPUs and on every one this may use, each
//! run held to its CPUs by `taskset` (of util-linux), which is how many threads orimoji then works
//! on. Every run of a way must write the same bytes, say the same on standard error and end the
//! same, and what it wrote must unfold back to its input on each of those counts too.
//!
//! The inputs are made here, of each kind a squeeze is for and large enough to be cut into several
//! chunks: prose, a table, hexadecimal lines, terminal drawings and bytes that aren't text, each
//! folded as a stream; files of every kind folded together, where they group and share an
//! `.orinv`; and a larger table, of more chunks than one thread folds in a batch, by the ways that
//! fold quickly. Every way must fold what is made as text; the ways that read text must refuse the
//! bytes, alike on every count, and the rest fold them.
//!
//! The whole check is ignored here, as it takes minutes and is best held in a memory cage: inputs
//! of 8 MiB, on 1, 2, 3, 5, 8 and all the CPUs this may use, examples/data's files folded together,
//! the files and folders given, and another orimoji, if one is given, writing the same.
//! `./SAME-OUTPUT-TEST.sh` runs it, built for release, in a memory cage of its own; or, without the
//! cage:
//!
//! ```text
//! cargo test --release --test same_output -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! What the whole check reads, all of it optional:
//! - `SAME_OUTPUT_INPUTS`: files and folders, `:` between them as in `PATH`, which
//!   `whole_check_of_inputs_given` checks: a file folded as a stream, a folder's files together.
//! - `SAME_OUTPUT_AGAINST`: another orimoji, which must write the same bytes, on every CPU.
//! - `SAME_OUTPUT_THREADS` (`1,2,3,5,8,all`), `SAME_OUTPUT_SIZE` (`8M`: the prose's and the
//!   table's, the others being smaller), `SAME_OUTPUT_REPEAT` (`1`: how many times each count
//!   runs) and `SAME_OUTPUT_WAYS` (every way: their names, `,` between them).
//! - `SAME_OUTPUT_MEMORY_MAX`, which the launcher sets: the check makes sure the memory cage it
//!   runs in holds it to that, with no swap, and says how much the cage held at its peak.
//!
//! The work files are in cargo's target folder, in `tmp/same-output/`, each test's deleted as it
//! ends (a test that is killed leaves its own, which a later test deletes, an hour on); what the
//! runs of a way that failed wrote is kept there, in `kept/`, as the failure says.

#![cfg(target_os = "linux")]

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write as _;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Instant;

/// About how many bytes of lines a fold's chunk holds: orimoji's `parallel::CHUNK_BYTES`.
const CHUNK: usize = 1 << 18;

// The quick check, in every `cargo test`: inputs of a few chunks each, every way, on 1 and 2 CPUs
// and on all. Each test begins its runs at a CPU of its own, so that the tests running at once
// don't all wait on the first.

#[test]
fn prose_folds_alike_on_any_number_of_threads() {
    Check::quick("prose", 0).made(Made::Prose).end();
}

#[test]
fn a_table_folds_alike_on_any_number_of_threads() {
    Check::quick("table", 3).made(Made::Table).end();
}

#[test]
fn hexadecimal_lines_fold_alike_on_any_number_of_threads() {
    Check::quick("hexadecimal", 6).made(Made::Hexadecimal).end();
}

#[test]
fn drawings_fold_alike_on_any_number_of_threads() {
    Check::quick("drawings", 9).made(Made::Drawings).end();
}

#[test]
fn bytes_fold_alike_on_any_number_of_threads() {
    Check::quick("bytes", 12).made(Made::Bytes).end();
}

#[test]
fn files_fold_together_alike_on_any_number_of_threads() {
    Check::quick("together", 15).together().end();
}

/// More chunks than a batch on one thread holds, 4, so that one thread folds them in two batches,
/// and two threads unfold them in two: by the line squeezes that fold quickly.
#[test]
fn more_chunks_than_a_batch_fold_alike_on_any_number_of_threads() {
    let quickly = "none,pack,text,text-index,table,table-index,table-readable";
    Check::quick("batches", 18).only(quickly).sized(1600 << 10).made(Made::Table).end();
}

// The whole check, which ./SAME-OUTPUT-TEST.sh runs.

#[test]
#[ignore = "the whole check, minutes long: ./SAME-OUTPUT-TEST.sh runs it"]
fn whole_check_of_prose() {
    Check::whole("prose").made(Made::Prose).end();
}

#[test]
#[ignore = "the whole check, minutes long: ./SAME-OUTPUT-TEST.sh runs it"]
fn whole_check_of_a_table() {
    Check::whole("table").made(Made::Table).end();
}

#[test]
#[ignore = "the whole check, minutes long: ./SAME-OUTPUT-TEST.sh runs it"]
fn whole_check_of_hexadecimal_lines() {
    Check::whole("hexadecimal").made(Made::Hexadecimal).end();
}

#[test]
#[ignore = "the whole check, minutes long: ./SAME-OUTPUT-TEST.sh runs it"]
fn whole_check_of_drawings() {
    Check::whole("drawings").made(Made::Drawings).end();
}

#[test]
#[ignore = "the whole check, minutes long: ./SAME-OUTPUT-TEST.sh runs it"]
fn whole_check_of_bytes() {
    Check::whole("bytes").made(Made::Bytes).end();
}

#[test]
#[ignore = "the whole check, minutes long: ./SAME-OUTPUT-TEST.sh runs it"]
fn whole_check_of_files_together() {
    Check::whole("together").together().end();
}

#[test]
#[ignore = "the whole check, minutes long: ./SAME-OUTPUT-TEST.sh runs it"]
fn whole_check_of_examples_together() {
    Check::whole("examples").examples().end();
}

#[test]
#[ignore = "the whole check, minutes long: ./SAME-OUTPUT-TEST.sh runs it"]
fn whole_check_of_inputs_given() {
    let Some(given) = std::env::var_os("SAME_OUTPUT_INPUTS").filter(|given| !given.is_empty())
    else {
        println!("No inputs given: SAME_OUTPUT_INPUTS names none.");
        return;
    };
    let mut check = Check::whole("given");
    for path in std::env::split_paths(&given) {
        let label = path.display().to_string();
        if path.is_dir() {
            let files = files_in(&path);
            assert!(!files.is_empty(), "{label} holds no file to fold");
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("folder");
            check.set(&label, name, &files, Kind::Given);
        } else {
            assert!(path.is_file(), "{label}: no such file or folder");
            check.stream(&label, &path, Kind::Given);
        }
    }
    check.end();
}

/// A way of folding: its name, what follows `fold`, and whether it reads text only, refusing bytes
/// that aren't.
struct Way {
    name: &'static str,
    args: &'static [&'static str],
    reads_text: bool,
}

impl Way {
    /// A way that folds anything.
    const fn any(name: &'static str, args: &'static [&'static str]) -> Way {
        Way { name, args, reads_text: false }
    }

    /// A way that folds text only.
    const fn text(name: &'static str, args: &'static [&'static str]) -> Way {
        Way { name, args, reads_text: true }
    }
}

/// The ways a file is folded, as a stream. `refold` folds the file as edited (every 7th line left
/// out, every 13th lengthened) with the data of `auto-index`'s fold, as a file is folded again
/// after an edit. zstd's own work is on one thread at any level, so a fast one.
static STREAM_WAYS: [Way; 17] = [
    Way::any("auto", &[]),
    Way::any("auto-index", &["--index"]),
    Way::any("auto-measured", &["--index", "--measure-up-to", "2d"]),
    Way::any("auto-index-cjk", &["--index", "-a", "cjk"]),
    Way::any("none", &["-s", "none"]),
    Way::any("none-whole", &["-s", "none", "--whole"]),
    Way::text("pack", &["-s", "pack"]),
    Way::text("text", &["-s", "text"]),
    Way::text("text-index", &["-s", "text", "--index"]),
    Way::text("table", &["-s", "table"]),
    Way::text("table-index", &["-s", "table", "--index"]),
    Way::text("table-readable", &["-s", "table", "--readable"]),
    Way::any("deflate", &["-s", "deflate"]),
    Way::any("deflate-lean3", &["-s", "deflate", "--lean", "3"]),
    Way::any("deflate-whole", &["-s", "deflate", "--whole"]),
    Way::any("zstd", &["-s", "zstd", "--level", "3"]),
    Way::any("refold", &["--use-fold-data-of"]),
];

/// The ways a folder's files are folded together, beside themselves.
static SET_WAYS: [Way; 6] = [
    Way::any("auto", &[]),
    Way::any("auto-index", &["--index"]),
    Way::text("text-index", &["-s", "text", "--index"]),
    Way::text("table", &["-s", "table"]),
    Way::any("no-orinv", &["--index", "--no-orinv"]),
    Way::any("deflate", &["-s", "deflate"]),
];

/// The ways a file and a folder are folded: those `asked` by name, `,` between them, or all;
/// `refold` brings in `auto-index`, whose fold it folds with; zstd only where it is built in.
fn ways(asked: Option<&str>) -> (Vec<&'static Way>, Vec<&'static Way>) {
    let mut wanted: Option<BTreeSet<&str>> =
        asked.map(|names| names.split(',').map(str::trim).collect());
    if let Some(wanted) = &mut wanted {
        let known = |name: &&str| STREAM_WAYS.iter().chain(&SET_WAYS).any(|way| way.name == *name);
        let unknown: Vec<&str> = wanted.iter().copied().filter(|name| !known(name)).collect();
        assert!(unknown.is_empty(), "no way is called {}", unknown.join(", "));
        if wanted.contains("refold") {
            wanted.insert("auto-index");
        }
    }
    let chosen = |ways: &'static [Way]| -> Vec<&'static Way> {
        ways.iter()
            .filter(|way| way.name != "zstd" || cfg!(feature = "zstd"))
            .filter(|way| wanted.as_ref().is_none_or(|wanted| wanted.contains(way.name)))
            .collect()
    };
    (chosen(&STREAM_WAYS), chosen(&SET_WAYS))
}

/// What a way must do with an input: made here as text, every way folds it; as bytes, the ways
/// that read text refuse it, and the rest fold it; given, any way may refuse it, as long as it does
/// so on every count.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Bytes,
    Given,
}

impl Kind {
    /// Whether `way` must fold an input of this kind, or must refuse it; None if either will do.
    fn must_fold(self, way: &Way) -> Option<bool> {
        match self {
            Kind::Text => Some(true),
            Kind::Bytes => Some(!way.reads_text),
            Kind::Given => None,
        }
    }
}

/// What a way folds: a file, as a stream, or files, together.
enum Input<'a> {
    /// The file `source`, from standard input to standard output with `args`: the fold must unfold
    /// back to `bytes`, the file's.
    Stream { source: &'a Path, bytes: &'a [u8], args: Vec<OsString> },
    /// The files `files`, in a folder named `name`, folded together beside themselves with `args`.
    Set { name: &'a str, files: &'a BTreeMap<String, Vec<u8>>, args: Vec<OsString> },
}

/// How a run ended, what it wrote (on standard output, and when it folded files, beside them) and
/// what it said on standard error.
#[derive(Clone, PartialEq)]
struct Ran {
    status: ExitStatus,
    out: Vec<u8>,
    files: BTreeMap<String, Vec<u8>>,
    said: String,
}

impl Ran {
    /// What went wrong beyond a refusal, which orimoji ends with 1; None if nothing did.
    fn trouble(&self) -> Option<String> {
        match (self.status.code(), self.status.signal()) {
            (Some(0 | 1), _) => None,
            (Some(101), _) => Some("PANICKED".into()),
            (Some(2), _) => Some("USAGE ERROR".into()),
            (Some(code), _) => Some(format!("EXITED {code}")),
            (None, Some(9)) => Some("KILLED by SIGKILL (out of memory in the cage?)".into()),
            (None, signal) => Some(format!("KILLED by signal {}", signal.unwrap_or_default())),
        }
    }

    /// The first thing it said, without orimoji's name, cut at 100 characters.
    fn first_said(&self) -> String {
        let first = self.said.lines().find(|line| !line.trim().is_empty()).unwrap_or("nothing");
        cut(first.strip_prefix("orimoji: ").unwrap_or(first), 100)
    }
}

/// Whether `back`, an unfold of a fold of `input`, gave the input back.
fn unfolds_back(input: &Input, back: &Ran) -> bool {
    back.status.success()
        && match input {
            Input::Stream { bytes, .. } => back.out == **bytes,
            Input::Set { files, .. } => back.files == **files,
        }
}

/// Which check a test makes: `cargo test`'s, or the whole one.
#[derive(Clone, Copy, PartialEq)]
enum Tier {
    Quick,
    Whole,
}

/// The files folded together, made here: prose in two made-up languages, tables, drawings and
/// hexadecimal lines. Each kind's name, its suffix, and the sizes of its files in KiB, in the quick
/// check and in the whole one: most of a chunk or less, which fold each on a thread of its own, and
/// a few larger, which fold one at a time on every thread.
const TOGETHER: [(&str, &str, &[usize], &[usize]); 5] = [
    ("notes", ".txt", &[3, 12, 48, 300], &[3, 6, 12, 24, 48, 96, 180, 250, 600]),
    ("letters", ".txt", &[5, 80], &[5, 20, 80, 1400]),
    ("catalogue", ".tsv", &[10, 120], &[10, 40, 120, 240, 1000]),
    ("drawing", ".txt", &[4, 30], &[4, 30, 200]),
    ("hashes", ".txt", &[20], &[20, 300]),
];

/// The inputs made here, each folded as a stream.
#[derive(Clone, Copy)]
enum Made {
    Prose,
    Table,
    Hexadecimal,
    Drawings,
    Bytes,
}

/// What a check says of a way, and which of it is a failure.
#[derive(Default)]
struct Verdict {
    parts: Vec<String>,
    failed: Vec<String>,
}

impl Verdict {
    fn note(&mut self, text: String) {
        self.parts.push(text);
    }

    fn fail(&mut self, text: String) {
        self.parts.push(text.clone());
        self.failed.push(text);
    }
}

/// A test's checks of its inputs, every way on every count, and what failed.
struct Check {
    /// The test's name, which its folders are named after.
    name: String,
    tier: Tier,
    orimoji: PathBuf,
    /// Another orimoji, which must write the same.
    other: Option<PathBuf>,
    /// The CPUs this may use, where among them the runs begin, and how many orimoji works on, at
    /// most.
    cpus: Vec<usize>,
    from: usize,
    most: usize,
    /// How many CPUs each run is held to, and how many times a run is made on each.
    counts: Vec<usize>,
    repeat: usize,
    /// The size of the inputs made: of the prose and the table, the others being smaller.
    size: usize,
    stream_ways: Vec<&'static Way>,
    set_ways: Vec<&'static Way>,
    /// The test's own folder, deleted as it ends.
    work: PathBuf,
    /// Where what failed runs wrote is kept, once one has failed.
    kept: Option<PathBuf>,
    /// The memory cage it runs in: a cgroup's folder.
    cage: Option<PathBuf>,
    checks: usize,
    failures: Vec<String>,
    started: Instant,
}

impl Check {
    /// `cargo test`'s check: inputs of a few chunks, every way, on 1 and 2 CPUs and on every one
    /// this may use, its runs beginning at the CPU `from` places among them.
    fn quick(name: &str, from: usize) -> Check {
        Check::new(format!("quick-{name}"), Tier::Quick, "1,2,all", from)
    }

    /// The whole check, as its environment asks.
    fn whole(name: &str) -> Check {
        let setting =
            |name: &str| std::env::var(name).ok().filter(|value| !value.trim().is_empty());
        let threads = setting("SAME_OUTPUT_THREADS").unwrap_or_else(|| "1,2,3,5,8,all".into());
        let mut check = Check::new(format!("whole-{name}"), Tier::Whole, &threads, 0);
        (check.stream_ways, check.set_ways) = ways(setting("SAME_OUTPUT_WAYS").as_deref());
        if let Some(size) = setting("SAME_OUTPUT_SIZE") {
            check.size = bytes_in(&size);
        }
        if let Some(repeat) = setting("SAME_OUTPUT_REPEAT") {
            let repeat = repeat.trim().parse().ok().filter(|&repeat| repeat >= 1);
            check.repeat = repeat.expect("SAME_OUTPUT_REPEAT is 1 or more");
        }
        if let Some(other) = setting("SAME_OUTPUT_AGAINST") {
            let other = PathBuf::from(other);
            assert!(
                other.is_file(),
                "SAME_OUTPUT_AGAINST, {}, is no orimoji: ./SAME-OUTPUT-TEST.sh builds a git \
                 revision into one, but the tests take the binary",
                other.display()
            );
            check.other = Some(other);
        }
        check.cage = cage();
        let counts: Vec<String> = check.counts.iter().map(usize::to_string).collect();
        let times = match check.repeat {
            1 => "once".to_string(),
            repeat => format!("{repeat} times"),
        };
        let cage = match check.cage {
            Some(_) => "in its memory cage",
            None => "in no memory cage",
        };
        let orimoji = shown(&check.orimoji);
        println!("{orimoji} on {} CPUs, each run {times}, {cage}", counts.join(", "));
        if let Some(other) = &check.other {
            println!("against {}", shown(other));
        }
        check
    }

    fn new(name: String, tier: Tier, threads: &str, from: usize) -> Check {
        let cpus = allowed_cpus();
        let most =
            std::thread::available_parallelism().map_or(1, |most| most.get()).min(cpus.len());
        sweep_the_killed();
        let work = base().join(format!("{name}-{}", std::process::id()));
        if work.exists() {
            fs::remove_dir_all(&work).expect("an old work folder deleted");
        }
        fs::create_dir_all(&work).expect("a work folder");
        let (stream_ways, set_ways) = ways(None);
        let check = Check {
            name,
            tier,
            orimoji: PathBuf::from(env!("CARGO_BIN_EXE_orimoji")),
            other: None,
            counts: counts(threads, most),
            cpus,
            from,
            most,
            repeat: 1,
            size: match tier {
                Tier::Quick => 640 << 10,
                Tier::Whole => 8 << 20,
            },
            stream_ways,
            set_ways,
            work,
            kept: None,
            cage: None,
            checks: 0,
            failures: Vec::new(),
            started: Instant::now(),
        };
        check.held_to_its_cpus();
        check
    }

    /// The CPUs a run on `count` of them is held to: `count` of those this may use, from where its
    /// runs begin, `,` between them.
    fn cpu_list(&self, count: usize) -> String {
        let mut cpus: Vec<usize> =
            (0..count).map(|at| self.cpus[(self.from + at) % self.cpus.len()]).collect();
        cpus.sort_unstable();
        cpus.iter().map(usize::to_string).collect::<Vec<_>>().join(",")
    }

    /// Fails unless taskset holds a run to the CPUs it is given: else every run would be on all.
    fn held_to_its_cpus(&self) {
        let one = self.cpu_list(1);
        let status = Command::new("taskset")
            .args(["--cpu-list", &one, "cat", "/proc/self/status"])
            .output()
            .unwrap_or_else(|error| {
                panic!("taskset, of util-linux, holds each run to its CPUs: {error}")
            });
        let held = allowed_in(&String::from_utf8_lossy(&status.stdout));
        assert_eq!(held, [self.cpus[self.from % self.cpus.len()]], "taskset holds a run to {one}");
    }

    /// The check, with only the ways `names`, `,` between them.
    fn only(mut self, names: &str) -> Check {
        (self.stream_ways, self.set_ways) = ways(Some(names));
        self
    }

    /// The check, with inputs made of `size` bytes, as [`Check::made`] reads it.
    fn sized(mut self, size: usize) -> Check {
        self.size = size;
        self
    }

    /// The input `made`, made: the prose and the table of the check's size, hexadecimal lines and
    /// drawings of half of it, and bytes of half of it, 2 MiB at most. Every way of folding it, as
    /// a stream, on every count.
    fn made(mut self, made: Made) -> Check {
        let mut random = Random(20_261_204 + made as u64);
        let words = || made_up(&mut Random(1), 60_000);
        let (size, half) = (self.size, self.size / 2);
        let (name, data) = match made {
            Made::Prose => ("prose.txt", prose(&mut random, &words(), size).into_bytes()),
            Made::Table => ("table.tsv", table(&mut random, &words(), size).into_bytes()),
            Made::Hexadecimal => ("hex.txt", hexadecimal(&mut random, half).into_bytes()),
            Made::Drawings => ("drawings.txt", drawings(&mut random, half).into_bytes()),
            Made::Bytes => ("bytes.bin", not_text(&mut random, half.min(2 << 20))),
        };
        let kind = match made {
            Made::Bytes => Kind::Bytes,
            _ => Kind::Text,
        };
        let path = self.work.join(name);
        fs::write(&path, data).expect("the input written");
        self.stream(name, &path, kind);
        self
    }

    /// Files to fold together, made, as [`TOGETHER`] lists them. Every way of folding them, on
    /// every count.
    fn together(mut self) -> Check {
        let mut random = Random(20_261_205);
        let words = made_up(&mut Random(1), 60_000);
        let other = made_up(&mut Random(2), 20_000);
        let mut files = BTreeMap::new();
        for (kind, suffix, quick, whole) in TOGETHER {
            let sizes = if self.tier == Tier::Quick { quick } else { whole };
            for (at, kib) in sizes.iter().enumerate() {
                let size = kib << 10;
                let text = match kind {
                    "notes" => prose(&mut random, &words, size),
                    "letters" => prose(&mut random, &other, size),
                    "catalogue" => table(&mut random, &words, size),
                    "drawing" => drawings(&mut random, size),
                    _ => hexadecimal(&mut random, size),
                };
                files.insert(format!("{kind}-{:02}{suffix}", at + 1), text.into_bytes());
            }
        }
        self.set("together", "together", &files, Kind::Text);
        self
    }

    /// examples/data's files, the drawings, the listing's excerpt and Genesis's chapters, folded
    /// together, every way, on every count.
    fn examples(mut self) -> Check {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/data");
        let mut files = files_in(&data);
        files.extend(files_in(&data.join("biblical_text_multiple")));
        self.set("examples/data", "examples", &files, Kind::Text);
        self
    }

    /// Every way of folding the file `input`, a stream from standard input to standard output, on
    /// every count; what each must do with it as its `kind` says.
    fn stream(&mut self, label: &str, input: &Path, kind: Kind) {
        let bytes = fs::read(input).unwrap_or_else(|error| panic!("{label}: {error}"));
        println!("\n{label} ({})", mib(bytes.len()));
        let earlier = self.work.join("earlier.folded");
        let edited_path = self.work.join("edited");
        let _ = fs::remove_file(&earlier);
        let mut edits = None;
        for way in self.stream_ways.clone() {
            let mut args: Vec<OsString> = way.args.iter().map(OsString::from).collect();
            let (source, want) = match way.name {
                "refold" if !earlier.exists() => {
                    println!("  {:<16}left out: auto-index wrote no fold to fold with", way.name);
                    continue;
                }
                "refold" => {
                    args.push(earlier.clone().into());
                    let edits: &Vec<u8> = edits.get_or_insert_with(|| {
                        let edits = edited(&bytes);
                        fs::write(&edited_path, &edits).expect("the edited input written");
                        edits
                    });
                    (edited_path.as_path(), edits.as_slice())
                }
                _ => (input, bytes.as_slice()),
            };
            let first = self.way(label, way, kind, &Input::Stream { source, bytes: want, args });
            if let Some(first) = first.filter(|_| way.name == "auto-index") {
                fs::write(&earlier, first.out).expect("the fold to fold with written");
            }
        }
        let _ = fs::remove_file(&earlier);
        let _ = fs::remove_file(&edited_path);
    }

    /// Every way of folding the files `files` together, in a folder named `name`, beside
    /// themselves, on every count; what each must do with them as their `kind` says.
    fn set(&mut self, label: &str, name: &str, files: &BTreeMap<String, Vec<u8>>, kind: Kind) {
        let total = files.values().map(Vec::len).sum();
        println!("\n{label}: {} files together ({})", files.len(), mib(total));
        for way in self.set_ways.clone() {
            let args = way.args.iter().map(OsString::from).collect();
            self.way(label, way, kind, &Input::Set { name, files, args });
        }
    }

    /// The way `way` of folding `label`, on every count: every run must end, write and say alike;
    /// the first fold must unfold back on every count; and the other orimoji, if one is given, must
    /// write the same. Printed, counted, and failed where any of that doesn't hold: the first
    /// fold, when it all held and it folded.
    fn way(&mut self, label: &str, way: &Way, kind: Kind, input: &Input) -> Option<Ran> {
        let started = Instant::now();
        print!("  {:<16}", way.name);
        let mut runs = Vec::new();
        for &count in &self.counts {
            for turn in 0..self.repeat {
                runs.push((count, turn, self.fold(input, &self.orimoji, count)));
                dot();
            }
        }
        // The runs that ended, wrote and said alike, together.
        let mut groups: Vec<(&Ran, Vec<(usize, usize)>)> = Vec::new();
        for (count, turn, ran) in &runs {
            match groups.iter_mut().find(|(alike, _)| *alike == ran) {
                Some((_, members)) => members.push((*count, *turn)),
                None => groups.push((ran, vec![(*count, *turn)])),
            }
        }
        let first = &runs[0].2;
        let mut verdict = Verdict::default();
        if groups.len() > 1 {
            verdict.fail(format!("DIFFERS {}", differences(&groups, self.repeat)));
            for (ran, members) in &groups {
                let (count, turn) = members[0];
                self.keep(label, way.name, &run_name(count, turn, self.repeat), ran, kind, input);
            }
        } else if let Some(trouble) = first.trouble() {
            verdict.fail(format!("{trouble} on every count: {}", first.first_said()));
        } else if !first.status.success() {
            match kind.must_fold(way) {
                Some(true) => {
                    verdict.fail(format!("REFUSED on every count: {}", first.first_said()))
                }
                _ => verdict.note(format!("refused alike on every count: {}", first.first_said())),
            }
        } else if kind.must_fold(way) == Some(false) {
            verdict.fail("FOLDED on every count, where it must refuse".into());
        } else {
            verdict.note("same on every count".into());
        }
        let folded = groups.len() == 1 && first.status.success();
        if folded {
            let mut wrong = Vec::new();
            for &count in &self.counts {
                for turn in 0..self.repeat {
                    let back = self.unfold(input, count, first);
                    dot();
                    if !unfolds_back(input, &back) {
                        wrong.push((count, turn, back));
                    }
                }
            }
            if wrong.is_empty() {
                verdict.note("unfolds back on every count".into());
            } else {
                let on: Vec<String> = wrong
                    .iter()
                    .map(|(count, turn, back)| {
                        let why = back.trouble().unwrap_or_else(|| match back.status.success() {
                            true => "not its input".into(),
                            false => "refused".into(),
                        });
                        format!("{} ({why})", count_name(*count, *turn, self.repeat))
                    })
                    .collect();
                verdict.fail(format!("UNFOLDS WRONG on {}", on.join(", ")));
                self.keep(label, way.name, "folded", first, kind, input);
                for (count, turn, back) in &wrong {
                    let name = format!("unfolded-{}", run_name(*count, *turn, self.repeat));
                    self.keep(label, way.name, &name, back, kind, input);
                }
            }
        }
        if let Some(other) = self.other.clone().filter(|_| groups.len() == 1) {
            let theirs = self.fold(input, &other, self.most);
            dot();
            // What they say may be worded otherwise: what they write may not.
            let alike = theirs.status == first.status && theirs.out == first.out;
            if alike && theirs.files == first.files {
                verdict.note("the same as the other orimoji".into());
            } else {
                let (wrote, ours) = (brief(&theirs), brief(first));
                verdict.fail(format!("DIFFERS from the other orimoji: {wrote}, against {ours}"));
                self.keep(label, way.name, "theirs", &theirs, kind, input);
                self.keep(label, way.name, "ours", first, kind, input);
            }
        }
        println!(" {}   {:.1} s", verdict.parts.join("; "), started.elapsed().as_secs_f64());
        self.checks += 1;
        if !verdict.failed.is_empty() {
            self.failures.push(format!("{label}, {}: {}", way.name, verdict.failed.join("; ")));
        }
        (verdict.failed.is_empty() && folded).then(|| first.clone())
    }

    /// `input` folded by `binary` on `count` CPUs.
    fn fold(&self, input: &Input, binary: &Path, count: usize) -> Ran {
        match input {
            Input::Stream { source, args, .. } => {
                self.run(binary, count, "fold", args, Some(source), &self.work)
            }
            Input::Set { name, files, args } => {
                let place = fresh(self.work.join("run"));
                let folder = place.join(name);
                fs::create_dir(&folder).expect("a folder to fold in");
                for (file, bytes) in files.iter() {
                    fs::write(folder.join(file), bytes).expect("a file to fold written");
                }
                let paths = files.keys().map(|file| OsString::from(format!("{name}/{file}")));
                let args: Vec<OsString> = args.iter().cloned().chain(paths).collect();
                let mut ran = self.run(binary, count, "fold", &args, None, &place);
                ran.files = read_files(&folder, |file| !files.contains_key(file));
                ran
            }
        }
    }

    /// What the fold `folded` of `input` gave, unfolded on `count` CPUs.
    fn unfold(&self, input: &Input, count: usize, folded: &Ran) -> Ran {
        match input {
            Input::Stream { .. } => {
                let path = self.work.join("folded");
                fs::write(&path, &folded.out).expect("the fold to unfold written");
                self.run(&self.orimoji, count, "unfold", &[], Some(&path), &self.work)
            }
            Input::Set { name, files, .. } => {
                let place = fresh(self.work.join("back"));
                let folder = place.join(name);
                fs::create_dir(&folder).expect("a folder to unfold in");
                for (file, bytes) in &folded.files {
                    fs::write(folder.join(file), bytes).expect("a fold to unfold written");
                }
                let paths: Vec<OsString> = (folded.files.keys())
                    .filter(|file| file.ends_with(".ori") || file.ends_with(".folded"))
                    .map(|file| format!("{name}/{file}").into())
                    .collect();
                let mut ran = self.run(&self.orimoji, count, "unfold", &paths, None, &place);
                ran.files = read_files(&folder, |file| files.contains_key(file));
                ran
            }
        }
    }

    /// `binary` run with `command` and `args` from `dir`, held to `count` CPUs, reading `stdin`
    /// (nothing when there is none): how it ended, what it wrote and what it said.
    fn run(
        &self,
        binary: &Path,
        count: usize,
        command: &str,
        args: &[OsString],
        stdin: Option<&Path>,
        dir: &Path,
    ) -> Ran {
        let stdin = match stdin {
            Some(path) => Stdio::from(File::open(path).expect("the input to read")),
            None => Stdio::null(),
        };
        // A measured fold buffers what it weighs in TMPDIR: here, on disk, not in a tmpfs.
        let done = Command::new("taskset")
            .arg("--cpu-list")
            .arg(self.cpu_list(count))
            .arg(binary)
            .arg(command)
            .args(args)
            .current_dir(dir)
            .env("TMPDIR", &self.work)
            .stdin(stdin)
            .output()
            .unwrap_or_else(|error| {
                panic!("taskset, of util-linux, holds each run to its CPUs: {error}")
            });
        let said = String::from_utf8_lossy(&done.stderr).into_owned();
        Ran { status: done.status, out: done.stdout, files: BTreeMap::new(), said }
    }

    /// What `ran` wrote kept to be looked at, as `run`, in a folder of `label`'s way `way`
    /// (`run.out`, and for files, a folder `run`; what it said in `run.err`), with the input, when
    /// that was made here.
    fn keep(&mut self, label: &str, way: &str, run: &str, ran: &Ran, kind: Kind, input: &Input) {
        let kept = self.kept.get_or_insert_with(|| {
            let kept = base().join("kept").join(&self.name);
            if kept.exists() {
                fs::remove_dir_all(&kept).expect("what an earlier run kept deleted");
            }
            kept
        });
        let folder = kept.join(plain(label)).join(way);
        fs::create_dir_all(&folder).expect("a folder to keep it in");
        let write =
            |path: PathBuf, bytes: &[u8]| fs::write(path, bytes).expect("what it wrote kept");
        let write_all = |folder: PathBuf, files: &BTreeMap<String, Vec<u8>>| {
            fs::create_dir_all(&folder).expect("a folder to keep files in");
            for (file, bytes) in files {
                write(folder.join(file), bytes);
            }
        };
        match input {
            Input::Stream { .. } => write(folder.join(format!("{run}.out")), &ran.out),
            Input::Set { .. } => write_all(folder.join(run), &ran.files),
        }
        write(folder.join(format!("{run}.err")), ran.said.as_bytes());
        if kind != Kind::Given && !folder.join("input").exists() {
            match input {
                Input::Stream { bytes, .. } => write(folder.join("input"), bytes),
                Input::Set { files, .. } => write_all(folder.join("input"), files),
            }
            if way == "refold" {
                let _ = fs::copy(self.work.join("earlier.folded"), folder.join("earlier.folded"));
            }
        }
    }

    /// The end of the checks: how many passed, in how long, and how much the memory cage held at
    /// its peak; failed, with each check that did, if any did.
    fn end(self) {
        let spent = spent(self.started.elapsed().as_secs_f64());
        let peak = (self.cage.as_ref())
            .and_then(|cage| fs::read_to_string(cage.join("memory.peak")).ok())
            .and_then(|peak| peak.trim().parse::<u64>().ok());
        let memory = peak.map_or(String::new(), |peak| {
            format!(" The memory cage has held {} MiB at most (files cached included).", peak >> 20)
        });
        if self.failures.is_empty() {
            println!("\nAll {} checks passed, in {spent}.{memory}", self.checks);
            return;
        }
        let kept = (self.kept.as_ref())
            .map_or(String::new(), |kept| format!("\nWhat they wrote is kept in {}", shown(kept)));
        panic!(
            "{} of {} checks FAILED, in {spent}.{memory}\n  {}{kept}",
            self.failures.len(),
            self.checks,
            self.failures.join("\n  ")
        );
    }
}

impl Drop for Check {
    /// The work folder deleted: what failed runs wrote is kept apart.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.work);
    }
}

/// What each group of runs that agreed among themselves wrote, on which counts, and where it first
/// differs from what the first group wrote; and, where they said different things, the first line
/// of it that differs.
fn differences(groups: &[(&Ran, Vec<(usize, usize)>)], repeat: usize) -> String {
    let first = groups[0].0;
    let mut parts = Vec::new();
    for (at, (ran, members)) in groups.iter().enumerate() {
        let on: Vec<String> =
            members.iter().map(|&(count, turn)| count_name(count, turn, repeat)).collect();
        let mut part = format!("on {}: {}", on.join(", "), brief(ran));
        if at > 0 {
            if let Some(byte) = first_difference(&first.out, &ran.out) {
                let _ = write!(part, ", from byte {byte} on");
            }
            let names: BTreeSet<&String> = first.files.keys().chain(ran.files.keys()).collect();
            let differ: Vec<&str> = (names.into_iter())
                .filter(|name| first.files.get(*name) != ran.files.get(*name))
                .map(String::as_str)
                .collect();
            if !differ.is_empty() {
                let _ = write!(part, ", in {}", differ.join(", "));
            }
        }
        parts.push(part);
    }
    let said: Vec<Vec<&str>> = groups.iter().map(|(ran, _)| ran.said.lines().collect()).collect();
    fn line<'a>(lines: &[&'a str], at: usize) -> &'a str {
        lines.get(at).copied().unwrap_or("(nothing)")
    }
    let longest = said.iter().map(Vec::len).max().unwrap_or(0);
    let differs =
        |&at: &usize| said.iter().map(|lines| line(lines, at)).collect::<BTreeSet<_>>().len() > 1;
    if let Some(at) = (0..longest).find(differs) {
        let lines: Vec<String> =
            said.iter().map(|lines| format!("`{}`", cut(line(lines, at), 80))).collect();
        parts.push(format!("said differently: {}", lines.join(" / ")));
    }
    parts.join(" | ")
}

/// Where `a` and `b` first differ, if they do.
fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let differ = a.iter().zip(b).position(|(a, b)| a != b);
    differ.or_else(|| (a.len() != b.len()).then(|| a.len().min(b.len())))
}

/// What a run wrote, in brief, and how it ended if not well.
fn brief(ran: &Ran) -> String {
    let wrote = match ran.files.len() {
        0 => format!("{} bytes", ran.out.len()),
        files => {
            format!("{files} files, {} bytes", ran.files.values().map(Vec::len).sum::<usize>())
        }
    };
    let refused = || (!ran.status.success()).then(|| "refused".to_string());
    match ran.trouble().or_else(refused) {
        Some(ended) => format!("{wrote}, {ended}"),
        None => wrote,
    }
}

/// A count of CPUs, and which run on it, when each count runs more than once.
fn count_name(count: usize, turn: usize, repeat: usize) -> String {
    match repeat {
        1 => count.to_string(),
        _ => format!("{count} (run {})", turn + 1),
    }
}

/// The name of what a run on `count` CPUs wrote, kept.
fn run_name(count: usize, turn: usize, repeat: usize) -> String {
    match repeat {
        1 => format!("threads-{count}"),
        _ => format!("threads-{count}-run-{}", turn + 1),
    }
}

/// The thread counts `asked`, numbers or `all`, `,` between them: how many CPUs a run is held to,
/// `all` being every one this may use, `most`; those past it left out, as they would run on fewer.
fn counts(asked: &str, most: usize) -> Vec<usize> {
    let mut counts = Vec::new();
    for item in asked.split(',').map(str::trim) {
        let count = match item {
            "all" => most,
            _ => item
                .parse()
                .ok()
                .filter(|&count| count >= 1)
                .unwrap_or_else(|| panic!("`{item}` is no thread count: 1 or more, or all")),
        };
        if count > most {
            println!("(left out {count} threads: this may use {most} CPUs)");
        } else if !counts.contains(&count) {
            counts.push(count);
        }
    }
    counts
}

/// The CPUs this process may run on.
fn allowed_cpus() -> Vec<usize> {
    allowed_in(&fs::read_to_string("/proc/self/status").expect("this process's status"))
}

/// The CPUs a process may run on, as its status, `status`, lists them.
fn allowed_in(status: &str) -> Vec<usize> {
    let list = (status.lines())
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .expect("the CPUs a process may run on, listed")
        .trim();
    let number = |text: &str| -> usize {
        text.parse().unwrap_or_else(|_| panic!("`{text}` is no CPU, in `{list}`"))
    };
    (list.split(','))
        .flat_map(|part| match part.split_once('-') {
            Some((first, last)) => number(first)..=number(last),
            None => number(part)..=number(part),
        })
        .collect()
}

/// The memory cage this runs in, a cgroup's folder, when the launcher made one and said so in
/// `SAME_OUTPUT_MEMORY_MAX`: having made sure that it holds memory to that, with no swap.
fn cage() -> Option<PathBuf> {
    let asked = std::env::var("SAME_OUTPUT_MEMORY_MAX").ok()?;
    let limit = bytes_in(&asked);
    let groups = fs::read_to_string("/proc/self/cgroup").expect("this process's cgroup");
    let group = (groups.lines())
        .find_map(|line| line.strip_prefix("0::"))
        .expect("a cgroup of the unified hierarchy");
    let folder = Path::new("/sys/fs/cgroup").join(group.trim_start_matches('/'));
    let read = |file: &str| {
        let text = fs::read_to_string(folder.join(file));
        text.unwrap_or_else(|error| panic!("the memory cage's {file}, in {group}: {error}"))
    };
    let (max, swap) = (read("memory.max"), read("memory.swap.max"));
    // The kernel holds memory to whole pages: within one of what was asked.
    let held = max.trim().parse::<usize>().is_ok_and(|max| max <= limit && limit - max < 1 << 16);
    assert!(
        held && swap.trim() == "0",
        "the memory cage, {group}, holds memory to {} and swap to {}, not to {asked} and none",
        max.trim(),
        swap.trim()
    );
    Some(folder)
}

/// Where the tests' work is done, and what failed runs wrote is kept: in cargo's target folder.
fn base() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("same-output")
}

/// The work folders of tests that were killed, and so couldn't delete their own, deleted: those of
/// a process that is gone, untouched for an hour, as a process in a container has ids of its own.
fn sweep_the_killed() {
    let Ok(folders) = fs::read_dir(base()) else { return };
    for folder in folders.flatten() {
        let name = folder.file_name();
        let Some((check, process)) = name.to_str().and_then(|name| name.rsplit_once('-')) else {
            continue;
        };
        let ours = check.starts_with("quick-") || check.starts_with("whole-");
        let gone = process
            .parse::<u32>()
            .is_ok_and(|id| !Path::new("/proc").join(id.to_string()).exists());
        let untouched = folder.metadata().and_then(|metadata| metadata.modified()).ok();
        let old =
            untouched.and_then(|time| time.elapsed().ok()).is_some_and(|age| age.as_secs() >= 3600);
        if ours && gone && old {
            let _ = fs::remove_dir_all(folder.path());
        }
    }
}

/// `path`, from the repository if it is in it.
fn shown(path: &Path) -> String {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"));
    path.strip_prefix(repository).unwrap_or(path).display().to_string()
}

/// The folder `path`, empty, made anew: only ever one in a test's own work folder.
fn fresh(path: PathBuf) -> PathBuf {
    if path.exists() {
        fs::remove_dir_all(&path).expect("an old folder deleted");
    }
    fs::create_dir(&path).expect("a folder made");
    path
}

/// The files in `folder` that `take` takes, by name, and their bytes.
fn read_files(folder: &Path, take: impl Fn(&str) -> bool) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(folder).expect("a folder to read") {
        let path = entry.expect("a file in it").path();
        let name = path.file_name().and_then(|name| name.to_str()).expect("a UTF-8 name");
        if path.is_file() && take(name) {
            files.insert(name.to_string(), fs::read(&path).expect("a file to read"));
        }
    }
    files
}

/// The files in `folder` worth folding, by name, and their bytes: not hidden, and not folds.
fn files_in(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let fold = |name: &str| [".ori", ".orinv", ".folded"].iter().any(|end| name.ends_with(end));
    read_files(folder, |name| !name.starts_with('.') && !fold(name))
}

/// `text` as a name for a folder: what isn't a letter, a digit, `.`, `+` or `-` made `_`.
fn plain(text: &str) -> String {
    let plain: String = (text.chars())
        .map(|c| if c.is_ascii_alphanumeric() || ".+-".contains(c) { c } else { '_' })
        .collect();
    match plain.trim_matches('_') {
        "" => "input".into(),
        plain => plain.into(),
    }
}

/// `text`, cut to `most` characters.
fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most - 1) {
        Some((at, _)) if text.chars().count() > most => format!("{}…", &text[..at]),
        _ => text.to_string(),
    }
}

/// Bytes in `text`: a number, then K, M, G or T, binary.
fn bytes_in(text: &str) -> usize {
    let text = text.trim();
    let (number, shift) = match text.chars().last() {
        Some('K') => (&text[..text.len() - 1], 10),
        Some('M') => (&text[..text.len() - 1], 20),
        Some('G') => (&text[..text.len() - 1], 30),
        Some('T') => (&text[..text.len() - 1], 40),
        _ => (text, 0),
    };
    let number: f64 = number
        .parse()
        .unwrap_or_else(|_| panic!("`{text}` is no size: a number, then K, M, G or T"));
    (number * (1u64 << shift) as f64) as usize
}

fn mib(bytes: usize) -> String {
    format!("{:.1} MiB", bytes as f64 / f64::from(1 << 20))
}

fn spent(seconds: f64) -> String {
    match seconds < 60.0 {
        true => format!("{seconds:.1} s"),
        false => format!("{} min {:.0} s", (seconds / 60.0) as u64, seconds % 60.0),
    }
}

/// A dot for a run done, seen at once.
fn dot() {
    print!(".");
    let _ = std::io::stdout().flush();
}

/// The text of the example at `examples/data/<name>`.
fn example(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/data").join(name);
    fs::read_to_string(path).expect("an example")
}

// Inputs of its own: the same on every run, of each kind a squeeze is for.

/// Numbers that look random, the same on every run (splitmix64).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    /// A number below `count`.
    fn below(&mut self, count: usize) -> usize {
        (self.next() % count as u64) as usize
    }

    /// A number from `low` to `high`, both of them included.
    fn between(&mut self, low: usize, high: usize) -> usize {
        low + self.below(high - low + 1)
    }

    /// A number from 0 to 1, 1 not included.
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Whether something with these odds happens.
    fn chance(&mut self, odds: f64) -> bool {
        self.unit() < odds
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    /// A number spread normally around `mean`.
    fn normal(&mut self, mean: f64, spread: f64) -> f64 {
        let (radius, angle) = (1.0 - self.unit(), self.unit());
        mean + spread * (-2.0 * radius.ln()).sqrt() * (std::f64::consts::TAU * angle).cos()
    }
}

/// Words, each `1/rank` as common as the first, as a language's are.
struct Words {
    words: Vec<String>,
    /// How common the words are up to each, added up.
    rising: Vec<f64>,
}

impl Words {
    fn new(words: Vec<String>) -> Words {
        let rising = (1..=words.len())
            .scan(0.0, |sum, rank| {
                *sum += 1.0 / rank as f64;
                Some(*sum)
            })
            .collect();
        Words { words, rising }
    }

    /// A word, picked as often as it is common.
    fn any(&self, random: &mut Random) -> &str {
        let at = random.unit() * self.rising[self.rising.len() - 1];
        &self.words[self.rising.partition_point(|&sum| sum <= at).min(self.words.len() - 1)]
    }
}

/// `count` words of a made-up language, longer as they get rarer, and a few in Han characters.
fn made_up(random: &mut Random, count: usize) -> Words {
    const ONSETS: [&str; 29] = [
        "b", "c", "d", "f", "g", "h", "j", "k", "l", "m", "n", "p", "r", "s", "t", "v", "w", "z",
        "br", "ch", "dr", "gr", "pl", "qu", "sh", "st", "th", "tr", "",
    ];
    const NUCLEI: [&str; 13] =
        ["a", "e", "i", "o", "u", "ai", "au", "ea", "ee", "ou", "y", "é", "ü"];
    const CODAS: [&str; 14] =
        ["", "", "", "n", "r", "s", "t", "l", "m", "nd", "st", "ck", "ng", "ß"];
    let (mut words, mut seen) = (Vec::with_capacity(count), HashSet::new());
    while words.len() < count {
        let mut word = String::new();
        if random.chance(0.01) {
            for _ in 0..random.between(1, 3) {
                let han = random.between(0x4e00, 0x9fa5) as u32;
                word.push(char::from_u32(han).expect("a Han character"));
            }
        } else {
            let rarer = 3.0 * words.len() as f64 / count as f64;
            let syllables = 1 + (-(1.0 - random.unit()).ln() / 1.2 + rarer) as usize;
            for _ in 0..syllables {
                for part in [&ONSETS[..], &NUCLEI, &CODAS] {
                    word.push_str(random.pick(part));
                }
            }
        }
        if seen.insert(word.clone()) {
            words.push(word);
        }
    }
    Words::new(words)
}

/// `word` with a capital.
fn capitalized(word: &str) -> String {
    let mut letters = word.chars();
    letters.next().map_or(String::new(), |first| first.to_uppercase().chain(letters).collect())
}

/// About `size` bytes of made-up prose in `words`: numbered verses, paragraphs, now and then a long
/// line, and past two chunks, one line longer than a chunk.
fn prose(random: &mut Random, words: &Words, size: usize) -> String {
    let mut text = String::with_capacity(size + (1 << 16));
    let (mut chapter, mut verse) = (1, 0);
    let mut longest = (size > 2 * CHUNK).then_some(size / 2);
    while text.len() < size {
        let count = match longest {
            Some(at) if text.len() >= at => {
                longest = None;
                (CHUNK + 50_000) / 6
            }
            _ if random.chance(0.01) => random.between(200, 900),
            _ => random.between(4, 22),
        };
        verse += 1;
        if random.chance(0.7) {
            let _ = write!(text, "[{chapter}:{verse}] ");
        }
        let sentence: Vec<&str> = (0..count).map(|_| words.any(random)).collect();
        text += &capitalized(&sentence.join(" "));
        text.push(*random.pick(&['.', '.', '.', '.', '.', ';', ':', '!', '?']));
        text.push('\n');
        if random.chance(0.04) {
            text.push('\n');
            if random.chance(0.3) {
                (chapter, verse) = (chapter + 1, 0);
            }
        }
    }
    text
}

/// The bands a catalogue's reviews fall in.
const BANDS: [&str; 10] = [
    "Too Few Reviews",
    "Overwhelmingly Negative",
    "Very Negative",
    "Negative",
    "Mostly Negative",
    "Mixed",
    "Mostly Positive",
    "Positive",
    "Very Positive",
    "Overwhelmingly Positive",
];

/// `cell`, or `?` now and then, where it is unknown.
fn known(random: &mut Random, cell: String) -> String {
    if random.chance(0.03) { "?".into() } else { cell }
}

/// About `size` bytes of a made-up catalogue in `words`, a row a line, its cells split by tabs and
/// shaped as a catalogue of games' are: ids rising, kinds, bands, scores, dates, lists of systems,
/// languages and tags, names; `?` where a cell is unknown.
fn table(random: &mut Random, words: &Words, size: usize) -> String {
    let tags = Words::new(words.words[40..440].iter().map(|tag| capitalized(tag)).collect());
    let languages: Vec<String> = std::iter::once("English".to_string())
        .chain(words.words[500..530].iter().map(|word| capitalized(word)))
        .collect();
    let columns = "id kind band score reviews released systems early verdict languages tags name";
    let mut text = String::with_capacity(size + 4096);
    let _ = writeln!(text, "# {}", columns.replace(' ', "\t"));
    text += "# made up by tests/same_output.rs; ? is unknown\n";
    let mut id = 0;
    while text.len() < size {
        id += random.pick(&[10, 10, 10, 20, 30, 40, 70, 110, 990]);
        let kind = match random.below(100) {
            0..92 => "game",
            92..98 => "music",
            _ => "advertising",
        };
        let band = random.pick(&BANDS).to_string();
        let band = known(random, band);
        let score = random.below(101).to_string();
        let score = known(random, score);
        let reviews = (random.normal(3.0, 2.0).exp() as u64).to_string();
        let reviews = known(random, reviews);
        let (year, month, day) =
            (random.between(1997, 2026), random.between(1, 12), random.between(1, 28));
        let released = known(random, format!("{year}-{month:02}-{day:02}"));
        let systems: Vec<&str> =
            ["Windows", "macOS", "Linux"].into_iter().filter(|_| random.chance(0.6)).collect();
        let spoken: BTreeSet<usize> =
            (0..random.between(1, 12)).map(|_| random.below(languages.len())).collect();
        let mut tagged: Vec<&str> = Vec::new();
        for _ in 0..random.between(0, 20) {
            let tag = tags.any(random);
            if !tagged.contains(&tag) {
                tagged.push(tag);
            }
        }
        let name: Vec<String> =
            (0..random.between(1, 5)).map(|_| capitalized(words.any(random))).collect();
        let row = [
            id.to_string(),
            kind.into(),
            band,
            score,
            reviews,
            released,
            if systems.is_empty() { "Windows".into() } else { systems.join(",") },
            random.pick(&["0", "0", "0", "1"]).to_string(),
            random.pick(&["Unknown", "Unsupported", "Playable", "Verified"]).to_string(),
            spoken.iter().map(|&at| languages[at].as_str()).collect::<Vec<_>>().join(","),
            tagged.join(","),
            name.join(" "),
        ];
        text += &row.join("\t");
        text.push('\n');
    }
    text
}

/// About `size` bytes of hexadecimal lines, pack's own kind of text: most 64 digits long, a few
/// empty or hundreds long, across pack's segments of 256 digits.
fn hexadecimal(random: &mut Random, size: usize) -> String {
    let mut text = String::with_capacity(size + 1024);
    while text.len() < size {
        let count = match random.chance(0.05) {
            true => {
                let any = random.between(2, 900);
                *random.pick(&[0, 1, 255, 256, 257, any])
            }
            false => 64,
        };
        for _ in 0..count {
            text.push(char::from_digit(random.below(16) as u32, 16).expect("a digit"));
        }
        text.push('\n');
    }
    text
}

/// The drawings in examples/data, whose lines the drawings made here are made of.
const DRAWINGS: [&str; 3] =
    ["small_braille_kirino.txt", "small_filled_blocks_miku.txt", "long_ascii_anime_postergirl.txt"];

/// About `size` bytes of terminal drawings: the lines of examples/data's, each with one character
/// in 20 swapped for another they use.
fn drawings(random: &mut Random, size: usize) -> String {
    let lines: Vec<Vec<char>> = (DRAWINGS.iter())
        .flat_map(|name| {
            let text = example(name);
            text.lines()
                .filter(|line| !line.is_empty())
                .map(|line| line.chars().collect())
                .collect::<Vec<_>>()
        })
        .collect();
    let characters: BTreeSet<char> =
        lines.iter().flatten().copied().filter(|&c| c != '\x1b').collect();
    let characters: Vec<char> = characters.into_iter().collect();
    let mut text = String::with_capacity(size + 4096);
    while text.len() < size {
        let mut line = random.pick(&lines).clone();
        for _ in 0..line.len() / 20 {
            let at = random.below(line.len());
            if line[at] != '\x1b' {
                line[at] = *random.pick(&characters);
            }
        }
        text.extend(line);
        text.push('\n');
    }
    text
}

/// About `size` bytes that aren't UTF-8: stretches repeated with a few bytes changed, and newlines
/// between them, as data folded as bytes has.
fn not_text(random: &mut Random, size: usize) -> Vec<u8> {
    let mut stretches = Vec::with_capacity(300);
    for _ in 0..300 {
        let length = random.between(8, 200);
        stretches.push((0..length).map(|_| random.next() as u8).collect::<Vec<u8>>());
    }
    let mut out = Vec::with_capacity(size + 256);
    while out.len() < size {
        let mut piece = random.pick(&stretches).clone();
        for _ in 0..piece.len() / 16 {
            let at = random.below(piece.len());
            piece[at] = random.next() as u8;
        }
        out.extend(piece);
        if random.chance(0.6) {
            out.push(b'\n');
        }
    }
    out
}

/// `data` as after an edit: every 7th line left out, every 13th lengthened.
fn edited(data: &[u8]) -> Vec<u8> {
    let lines: Vec<Vec<u8>> = (data.split(|&byte| byte == b'\n').enumerate())
        .filter(|(at, _)| at % 7 != 6)
        .map(|(at, line)| match at % 13 {
            0 => [line, format!(" (edited {at})").as_bytes()].concat(),
            _ => line.to_vec(),
        })
        .collect();
    lines.join(&b'\n')
}
