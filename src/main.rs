//! The `orimoji` command: a thin shell over the crate.

// The only `unsafe` is in `malloc`, which says why; anywhere else it is refused.
#![deny(unsafe_code)]

#[expect(unsafe_code, reason = "glibc's mallopt, declared and called only there")]
mod malloc;

use clap::{Args, Parser, Subcommand};
use orimoji::files::{self, EarlierFold, Output};
use orimoji::measure::{self, Measurement};
use orimoji::{Alphabet, Fold, Index, Indexing, Judged, Squeeze, TableOptions, UnfoldError};
use std::error::Error;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Fold text and data into fewer characters, fewer bytes or narrower lines, and unfold it back
/// exactly.
#[derive(Parser)]
#[command(name = "orimoji", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Fold standard input onto standard output, or files beside themselves (`FILE.ori` for the
    /// text and table squeezes, `FILE.folded` for any other) or, with --in-place, over themselves.
    /// Files given together fold together by the text or the table squeeze where that takes less,
    /// sharing one unit in an `.orinv`; each that takes less alone folds alone, its unit inside its
    /// `.ori`.
    Fold(FoldArgs),
    /// Unfold standard input onto standard output, or folded files beside themselves (taking
    /// `.ori` or `.folded` off) or, with --in-place, over themselves.
    Unfold(UnfoldArgs),
    /// Fold a file every way and compare: characters, bytes, screen width, and what git stores.
    Measure {
        /// The file; standard input when left out.
        input: Option<PathBuf>,
        /// The alphabets to try, by name, or `all`.
        #[arg(short, long, value_delimiter = ',', default_value = "base64url,two-byte,cjk")]
        alphabets: Vec<String>,
    },
    /// List the alphabets, and what a character of each holds and costs.
    Alphabets,
}

/// What to read, and where to write.
#[derive(Args)]
struct Files {
    /// The files; standard input when there are none.
    files: Vec<PathBuf>,
    /// Write here instead: for standard input, or a single file.
    #[arg(short, long, conflicts_with = "in_place")]
    output: Option<PathBuf>,
    /// Write over the files themselves, not beside them.
    #[arg(long)]
    in_place: bool,
    /// The suffix of the files written beside them: a fold adds it, an unfold takes it off. By
    /// default `.ori` for the text and table squeezes and `.folded` for any other.
    #[arg(long, conflicts_with = "in_place")]
    suffix: Option<String>,
}

impl Files {
    fn output(&self) -> Output {
        match (self.in_place, &self.suffix) {
            (true, _) => Output::InPlace,
            (false, Some(suffix)) => Output::Suffix(suffix.clone()),
            (false, None) => Output::Beside,
        }
    }

    /// Whether what comes in and goes out is one stream: standard input, or a single file to
    /// `--output`.
    fn one_stream(&self) -> Result<bool, String> {
        match (self.files.len(), &self.output) {
            (0, _) => Ok(true),
            (1, Some(_)) => Ok(true),
            (_, Some(_)) => {
                Err("--output takes one input; several files are written beside or over themselves"
                    .into())
            }
            (_, None) => Ok(false),
        }
    }
}

#[derive(Args)]
struct FoldArgs {
    #[command(flatten)]
    files: Files,
    /// How to make it smaller first: auto (the smallest line by line), none, pack, text, table,
    /// deflate or zstd.
    #[arg(short, long, default_value = "auto")]
    squeeze: String,
    /// The alphabet to fold into; see `orimoji alphabets`. base64url, or with --use-fold-data-of,
    /// the earlier fold's.
    #[arg(short, long)]
    alphabet: Option<String>,
    /// Index: write common words and escapes (text), or a column's common values (table), as
    /// their places in a list, where a list pays for itself. The index is kept with the code:
    /// inside the folded file, or in the .orinv of files folded together.
    #[arg(long)]
    index: bool,
    /// With --index: measure, not estimate, whether the index pays, by folding without it too and
    /// keeping the smaller fold, as it is; but spend TIME at most on it (30ms, 5s, 15m, 1h, 2d),
    /// and past it let the estimates decide. A fold waiting to be weighed is buffered in a
    /// temporary file once it is past 8 MiB: beside the output, or in TMPDIR for standard output.
    /// (The text squeeze always weighs both; files the table squeeze folds together go by the
    /// estimates; a fold with --use-fold-data-of keeps the earlier fold's index, and has nothing
    /// to measure.)
    #[arg(long, value_name = "TIME", requires = "index", conflicts_with = "use_fold_data_of")]
    measure_up_to: Option<String>,
    /// Fold with the data of this earlier fold, its code tables and index, so that lines that
    /// didn't change fold the same; what that data lacks is spelled out instead. For the text and
    /// table squeezes, an .ori or an .orinv, whose unit the files are folded with: with an .orinv,
    /// or an .ori naming one, the files join those that share it. What that fold decided is kept:
    /// its squeeze (whole, or leaning on how many lines), its alphabet (a unit's is the one it is
    /// written in; a folded file's, unless -a asks for another), a table's separator and kept
    /// lines, and readable tables. An option asking otherwise is refused, since the fold can't
    /// know which is wanted.
    #[arg(long, value_name = "FILE")]
    use_fold_data_of: Option<PathBuf>,
    /// Where the .orinv of files folded together goes (by the text or the table squeeze, or by
    /// auto): by default beside the first of those that share it, named after its folder.
    #[arg(long, value_name = "DIR")]
    orinv_dir: Option<PathBuf>,
    /// Fold every file alone, its unit inside its own .ori, so that as many files come out as go
    /// in and no .orinv is written; with --use-fold-data-of, each gets a copy of that unit.
    #[arg(long, conflicts_with = "orinv_dir")]
    no_orinv: bool,
    /// Squeeze the whole file as one stream (none, deflate; zstd always does): smaller, but any
    /// edit changes the folded file from there on. With --use-fold-data-of, as the earlier fold
    /// did.
    #[arg(long)]
    whole: bool,
    /// For deflate a line at a time: how many lines above each line leans on. 1, or with
    /// --use-fold-data-of, the earlier fold's.
    #[arg(long)]
    lean: Option<usize>,
    /// For a table: what separates its cells (`tab`, or the character). A tab, or with
    /// --use-fold-data-of, the earlier table's.
    #[arg(long)]
    separator: Option<String>,
    /// For a table: keep lines starting with this as they are (empty for none). `#`, or with
    /// --use-fold-data-of, the earlier table's.
    #[arg(long)]
    keep: Option<String>,
    /// The screen cells a body line takes when the body is one stream.
    #[arg(long, default_value_t = 100)]
    wrap: usize,
    /// The zstd level, 1 to 22.
    #[arg(long, default_value_t = 19)]
    level: i32,
    /// Keep the tables readable text instead of deflating them: in a folded file, not an .ori,
    /// and each file alone. With --use-fold-data-of, as the earlier folded file's are.
    #[arg(long)]
    readable: bool,
    /// Say nothing on standard error about how it went.
    #[arg(short, long)]
    quiet: bool,
}

#[derive(Args)]
struct UnfoldArgs {
    #[command(flatten)]
    files: Files,
    /// The index a folded file was folded with, when it keeps it beside it (format 1).
    #[arg(long, value_name = "FILE")]
    index: Option<PathBuf>,
    /// The .orinv holding the unit of .ori files folded together, when it isn't where they name
    /// it.
    #[arg(long, value_name = "FILE")]
    orinv: Option<PathBuf>,
    /// The most an unfold makes, its files together, as it holds them all until each has
    /// unfolded: a file that would pass it is refused before it does, so a damaged or hostile
    /// one can't fill the memory. Bytes, or a number then K, M, G or T, as in 500M or 2G; or none,
    /// for no limit.
    #[arg(long, value_name = "SIZE", default_value = "none", value_parser = orimoji::size_limit)]
    max_size: usize,
}

fn main() -> ExitCode {
    malloc::give_back_large_blocks();
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("orimoji: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn Error>> {
    match cli.command {
        Command::Fold(args) => fold(args),
        Command::Unfold(args) => unfold(args),
        Command::Measure { input, alphabets } => {
            let alphabets = alphabet_list(&alphabets)?;
            print_measurements(&measure::measure(&read(input.as_ref())?, &alphabets));
            Ok(())
        }
        Command::Alphabets => {
            print_alphabets();
            Ok(())
        }
    }
}

fn fold(args: FoldArgs) -> Result<(), Box<dyn Error>> {
    let one_stream = args.files.one_stream()?;
    // What the earlier fold decided, whose data this one keeps: an option left out is what it
    // decided, and one given otherwise is refused below.
    let earlier = args.use_fold_data_of.as_deref().map(files::earlier_fold).transpose();
    let earlier = earlier.map_err(hint)?;
    let alphabet = match (&args.alphabet, &earlier) {
        (Some(name), _) => {
            Alphabet::from_name(name).ok_or_else(|| format!("`{name}` is no alphabet"))?
        }
        (None, Some(earlier)) => earlier.alphabet,
        (None, None) => Alphabet::Base64Url,
    };
    let name = match (args.squeeze.as_str(), &earlier) {
        // Keeping tables means keeping the squeeze they belong to.
        ("auto", Some(earlier)) => earlier.squeeze.clone(),
        (name, _) => name.to_string(),
    };
    let separator = match args.separator.as_deref() {
        None => None,
        Some("tab" | "\\t") => Some('\t'),
        Some(other) => {
            let mut chars = other.chars();
            let one = chars.next().filter(|_| chars.next().is_none());
            Some(one.ok_or("a separator is one character, or `tab`")?)
        }
    };
    let keep = args.keep.as_ref().map(|keep| (!keep.is_empty()).then(|| keep.clone()));
    let kept = earlier.as_ref().and_then(|earlier| earlier.table.clone()).unwrap_or_default();
    let table = TableOptions {
        separator: separator.unwrap_or(kept.separator),
        keep: keep.unwrap_or(kept.keep),
    };
    let whole = args.whole || earlier.as_ref().is_some_and(|earlier| earlier.whole);
    let lean = args.lean.or(earlier.as_ref().and_then(|earlier| earlier.lean)).unwrap_or(1);
    let squeeze = match name.as_str() {
        "auto" => Squeeze::Auto(table.clone()),
        "none" => Squeeze::None { whole },
        "pack" => Squeeze::Pack,
        "text" => Squeeze::Text,
        "table" => Squeeze::Table(table.clone()),
        "deflate" => Squeeze::Deflate { lean: (!whole).then_some(lean) },
        "zstd" => Squeeze::Zstd { level: args.level },
        other => {
            return Err(format!(
                "`{other}` is no squeeze: auto, none, pack, text, table, deflate, zstd"
            )
            .into());
        }
    };
    if let (Some(earlier), Some(path)) = (&earlier, &args.use_fold_data_of) {
        agrees_with(&args, path, earlier, alphabet, &table)?;
    }
    let shares = matches!(squeeze, Squeeze::Text | Squeeze::Table(_) | Squeeze::Auto(_));
    if args.orinv_dir.is_some() && (!shares || one_stream) {
        return Err("--orinv-dir places the .orinv of files folded together, by the text or the \
                    table squeeze or auto"
            .into());
    }
    let measure_up_to = args.measure_up_to.as_deref().map(orimoji::time_limit).transpose()?;
    // A stream folded into a file is buffered beside it, on its disk; files, beside themselves.
    let output = args.files.output.as_ref().filter(|path| path.as_os_str() != "-");
    let how = Fold {
        wrap: args.wrap,
        readable: args.readable || earlier.is_some_and(|earlier| !earlier.unit && earlier.readable),
        index: args.index,
        measure_up_to,
        buffer_folder: output.map(|path| folder_of(path).to_path_buf()),
        orinv_dir: args.orinv_dir.clone(),
        no_orinv: args.no_orinv,
        ..Fold::new(squeeze, alphabet)
    };
    let said = |input: usize, folded: usize, squeeze: &Squeeze, written: &str| {
        if !args.quiet {
            eprintln!(
                "orimoji: {input} bytes folded into {folded} ({:.0}%), with {} into {alphabet}{}{written}",
                100.0 * folded as f64 / input.max(1) as f64,
                squeeze.describe(),
                if squeeze.by_line() { ", a line for each line" } else { "" },
            );
        }
    };
    // What became of the index, how it was decided, and, of several files, how many hold their own
    // unit or index rather than share one, how many there are, and in how many groups the rest.
    let (indexing, judged, own, count, groups) = match one_stream {
        true => {
            let path = args.files.files.first().cloned().unwrap_or_else(|| PathBuf::from("-"));
            let input = read(args.files.files.first())?;
            let into = output.map_or_else(|| PathBuf::from("."), |path| folder_of(path).into());
            let data_of = args.use_fold_data_of.as_deref();
            let folded = files::fold_stream(&input, &path, &how, data_of, &into).map_err(hint)?;
            write(args.files.output.as_ref(), folded.text.as_bytes())?;
            said(input.len(), folded.text.len(), &folded.squeeze, "");
            (folded.indexing, folded.judged, 0, 1, 0)
        }
        false => {
            // The files are read by the fold itself; here, only their sizes, before any is
            // written over.
            let size_of = |path: &PathBuf| std::fs::metadata(path).map_or(0, |m| m.len() as usize);
            let input: usize = args.files.files.iter().map(size_of).sum();
            let (paths, place) = (&args.files.files, args.files.output());
            let folded = match &args.use_fold_data_of {
                Some(earlier) => files::fold_files_using_data_of(paths, earlier, &how, &place),
                None => files::fold_files(paths, &how, &place),
            }
            .map_err(hint)?;
            let unit: usize = folded.groups.iter().map(|group| size_of(&group.orinv)).sum();
            let size = folded.written.iter().map(size_of).sum::<usize>() + unit;
            let count = folded.written.len();
            let sharing: usize = folded.groups.iter().map(|group| group.files.len()).sum();
            let shared = match folded.groups.as_slice() {
                [] if count > 1 && args.no_orinv => ", each with its own unit".to_string(),
                [] if count > 1 && matches!(folded.squeeze, Squeeze::Text | Squeeze::Table(_)) => {
                    ", each with its own unit: folded together, they would take more".to_string()
                }
                [] => String::new(),
                [group] if sharing == count => {
                    format!(", their unit in {}", group.orinv.display())
                }
                [group] => format!(
                    ", {sharing} of them sharing their unit in {}, the rest each with its own: \
                     they take less alone",
                    group.orinv.display()
                ),
                groups => {
                    let each: Vec<String> = groups
                        .iter()
                        .map(|group| format!("{} in {}", group.files.len(), group.orinv.display()))
                        .collect();
                    let rest = if sharing < count { "; the rest each with its own" } else { "" };
                    format!(
                        ", in {} groups sharing a unit each: {}{rest}",
                        groups.len(),
                        each.join(", ")
                    )
                }
            };
            let written =
                format!(", {count} file{} written{shared}", if count == 1 { "" } else { "s" });
            said(input, size, &folded.squeeze, &written);
            let own = if count > 1 { count - sharing } else { 0 };
            (folded.indexing, folded.judged, own, count, folded.groups.len())
        }
    };
    if !args.quiet {
        tell_judged(judged, args.measure_up_to.as_deref());
        // Files each with its own unit keep each its own index; files sharing one share its.
        let rest = match own {
            0 => "",
            _ => "; those folded alone keep their own, where a list paid for itself",
        };
        match (indexing, own) {
            (Indexing::Off, _) => {}
            (_, own) if own > 0 && own == count => eprintln!(
                "orimoji: each file keeps its own index with its code, where a list paid for itself"
            ),
            _ if groups > 1 => eprintln!(
                "orimoji: each group keeps its own index with its code, where a list paid for \
                 itself{rest}"
            ),
            (Indexing::Index(index), _) => {
                let values = match index.len() {
                    1 => "1 value".to_string(),
                    count => format!("{count} values"),
                };
                eprintln!("orimoji: the index, {values}, is kept with the code{rest}");
            }
            // Kept data keeps its index, and has none to weigh.
            (Indexing::Unneeded, _) if args.use_fold_data_of.is_some() => eprintln!(
                "orimoji: the fold whose data this one keeps has no index, so neither has this one"
            ),
            (Indexing::Unneeded, _) => {
                eprintln!("orimoji: no list paid for itself, so there is no index{rest}")
            }
        }
    }
    Ok(())
}

/// Refuses what `args` asks that `earlier`, the fold at `path` whose data the fold keeps, decided
/// otherwise, `alphabet` and `table` being what `args` comes to: the fold can't know which the
/// person wants.
fn agrees_with(
    args: &FoldArgs,
    path: &Path,
    earlier: &EarlierFold,
    alphabet: Alphabet,
    table: &TableOptions,
) -> Result<(), String> {
    let refused = |why: String, option: &str| {
        Err(format!("{}{why}: leave out {option}, or fold afresh", path.display()))
    };
    if args.squeeze != "auto" && args.squeeze != earlier.squeeze {
        let why = format!(" was squeezed with {}, as a fold with its data is", earlier.squeeze);
        return refused(why, "-s");
    }
    if args.alphabet.is_some() && earlier.unit && alphabet != earlier.alphabet {
        let why = format!(" is in {}, which a fold with its unit is written in", earlier.alphabet);
        return refused(why, "-a");
    }
    if let Some(kept) = &earlier.table {
        if args.separator.is_some() && table.separator != kept.separator {
            let separator = match kept.separator {
                '\t' => "tabs".to_string(),
                separator => format!("`{separator}`"),
            };
            let why = format!("'s table splits its cells on {separator}, as a fold with it does");
            return refused(why, "--separator");
        }
        if args.keep.is_some() && table.keep != kept.keep {
            let why = match &kept.keep {
                Some(keep) => format!("'s table keeps lines starting with `{keep}` as they are"),
                None => "'s table keeps no line as it is".to_string(),
            };
            return refused(format!("{why}, as a fold with it does"), "--keep");
        }
    }
    let by_line = matches!(earlier.squeeze.as_str(), "none" | "deflate") && !earlier.whole;
    if args.whole && by_line {
        return refused(
            " squeezes a line at a time, as a fold with it does".to_string(),
            "--whole",
        );
    }
    match (args.lean, earlier.lean) {
        (Some(lean), Some(kept)) if lean != kept => {
            let how = Squeeze::Deflate { lean: Some(kept) }.describe();
            return refused(format!(" was folded with {how}, as a fold with it is"), "--lean");
        }
        (Some(_), None) if earlier.whole && earlier.squeeze == "deflate" => {
            let why = " deflates the whole file as one stream, as a fold with it does";
            return refused(why.to_string(), "--lean");
        }
        _ => {}
    }
    if args.readable && earlier.unit {
        let why = " keeps its tables in a unit, never readable, as a fold with it does";
        return refused(why.to_string(), "--readable");
    }
    if let (Some(_), Some(orinv)) = (&args.orinv_dir, &earlier.orinv) {
        let why =
            format!("'s unit is in {}, where the files folded with it join it", orinv.display());
        return refused(why, "--orinv-dir");
    }
    Ok(())
}

/// What a fold or an unfold refused, with what to give it, where it needs more.
fn hint(error: files::FilesError) -> Box<dyn Error> {
    match error {
        files::FilesError::Unfold { path, error: UnfoldError::NeedsIndex } => {
            format!("{}: {}: give it with --index FILE", path.display(), UnfoldError::NeedsIndex)
                .into()
        }
        files::FilesError::Unfold { path, error: error @ UnfoldError::NeedsOrinv(_) } => {
            format!("{}: {error}: give it with --orinv FILE", path.display()).into()
        }
        files::FilesError::Unfold { path, error: UnfoldError::WrongOrinv } => format!(
            "{}: {}: give the one it was folded with, with --orinv FILE",
            path.display(),
            UnfoldError::WrongOrinv
        )
        .into(),
        files::FilesError::Fold {
            path,
            error: orimoji::FoldError::Previous(UnfoldError::NeedsIndex),
        } => format!(
            "{}: the earlier fold keeps its index beside it (format 1): unfold it with --index \
             FILE, and fold it afresh",
            path.display()
        )
        .into(),
        error @ files::FilesError::TooLarge { .. } => {
            format!("{error}: give a larger --max-size, or --max-size none").into()
        }
        error => error.into(),
    }
}

/// Says how a measured fold decided its index.
fn tell_judged(judged: Judged, limit: Option<&str>) {
    match judged {
        Judged::Estimated | Judged::Weighed => {}
        Judged::Measured { indexed, unindexed } => eprintln!(
            "orimoji: measured {indexed} bytes indexed, index included, against {unindexed} without: {}",
            if unindexed <= indexed {
                "the index doesn't pay, so there is none"
            } else {
                "the index pays"
            }
        ),
        Judged::OutOfTime => eprintln!(
            "orimoji: measuring took longer than {}, so the estimates decided",
            limit.unwrap_or("its time")
        ),
    }
}

fn unfold(args: UnfoldArgs) -> Result<(), Box<dyn Error>> {
    let one_stream = args.files.one_stream()?;
    let index = args.index.as_ref().map(read_index).transpose()?;
    let (orinv, max) = (args.orinv.as_deref(), args.max_size);
    if one_stream {
        let path = args.files.files.first().cloned().unwrap_or_else(|| PathBuf::from("-"));
        let text = read_text(&path)?;
        let from = match args.files.files.first() {
            Some(path) if path.as_os_str() != "-" => folder_of(path).to_path_buf(),
            _ => PathBuf::from("."),
        };
        let unfolded =
            files::unfold_stream(&text, &path, index.as_ref(), orinv, &from, max).map_err(hint)?;
        return Ok(write(args.files.output.as_ref(), &unfolded)?);
    }
    files::unfold_files(&args.files.files, index.as_ref(), orinv, &args.files.output(), max)
        .map_err(hint)?;
    Ok(())
}

/// The folder `path` is in: `.` for a bare name.
fn folder_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn read_text(path: impl AsRef<Path>) -> Result<String, Box<dyn Error>> {
    let path = path.as_ref();
    let bytes = read(Some(&path.to_path_buf()))?;
    String::from_utf8(bytes)
        .map_err(|_| format!("{}: a folded file is UTF-8, and this isn't", path.display()).into())
}

fn read_index(path: impl AsRef<Path>) -> Result<Index, Box<dyn Error>> {
    let path = path.as_ref();
    let text =
        std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(Index::from_text(&text).map_err(|error| format!("{}: {error}", path.display()))?)
}

fn read(path: Option<&PathBuf>) -> std::io::Result<Vec<u8>> {
    match path {
        Some(path) if path.as_os_str() != "-" => std::fs::read(path),
        _ => {
            let mut bytes = Vec::new();
            std::io::stdin().read_to_end(&mut bytes)?;
            Ok(bytes)
        }
    }
}

fn write(path: Option<&PathBuf>, bytes: &[u8]) -> std::io::Result<()> {
    match path {
        Some(path) if path.as_os_str() != "-" => std::fs::write(path, bytes),
        _ => {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(bytes)?;
            stdout.flush()
        }
    }
}

fn alphabet_list(names: &[String]) -> Result<Vec<Alphabet>, String> {
    if names.iter().any(|name| name == "all") {
        return Ok(Alphabet::ALL.to_vec());
    }
    names
        .iter()
        .map(|name| Alphabet::from_name(name).ok_or_else(|| format!("`{name}` is no alphabet")))
        .collect()
}

fn print_alphabets() {
    println!(
        "{:<10} {:>6} {:>5} {:>6} {:>6} {:>6}  characters",
        "alphabet", "count", "bits", "bytes", "wasted", "cells"
    );
    for alphabet in Alphabet::ALL {
        let wasted = 1.0 - alphabet.bits_per_char() / (8.0 * alphabet.bytes_per_char());
        println!(
            "{:<10} {:>6} {:>5.2} {:>6.2} {:>5.0}% {:>6}  {}",
            alphabet.name(),
            alphabet.size(),
            alphabet.bits_per_char(),
            alphabet.bytes_per_char(),
            wasted * 100.0,
            alphabet.cells_per_char(),
            alphabet.characters()
        );
    }
}

fn print_measurements(measurements: &[Measurement]) {
    let input = &measurements[0];
    let percent =
        |part: usize, whole: usize| format!("{:.0}%", 100.0 * part as f64 / whole.max(1) as f64);
    println!(
        "{:<36} {:<10} {:>4} {:>10} {:>6} {:>10} {:>6} {:>10} {:>6}",
        "squeeze", "alphabet", "diff", "bytes", "", "width", "", "in git", ""
    );
    for m in measurements {
        let squeeze = match &m.squeeze {
            None => "(the input itself)".to_string(),
            Some(squeeze) if m.index => format!("{}, indexed", squeeze.describe()),
            Some(squeeze) => squeeze.describe(),
        };
        let alphabet = m.alphabet.map_or("", Alphabet::name);
        let diffs = m.squeeze.as_ref().is_none_or(Squeeze::by_line);
        println!(
            "{:<36} {:<10} {:>4} {:>10} {:>6} {:>10} {:>6} {:>10} {:>6}",
            squeeze,
            alphabet,
            if diffs { "yes" } else { "no" },
            m.bytes,
            percent(m.bytes, input.bytes),
            m.cells,
            percent(m.cells, input.cells),
            m.in_git,
            percent(m.in_git, input.in_git),
        );
    }
}
