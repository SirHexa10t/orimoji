//! Folding and unfolding files as the command line does: over themselves, or beside them under a
//! suffix. A program asks orimoji to write its files with these, and gets exactly what someone at
//! a terminal would; or it folds into values with [`crate::fold`] and [`crate::parts`], and keeps
//! them itself.
//!
//! Every file is folded (or unfolded) before any is written, so a file that fails leaves all of
//! them as they were. Each is then written whole to a temporary file beside it and renamed into
//! place, keeping the permissions of a file it replaces. An unfold, holding every file until all
//! have unfolded, takes a limit on what they come to together: the file that would pass it is
//! refused before it does. What a folded file needs to unfold is never written apart from it:
//!
//! - **The text and table squeezes** write [`crate::ori`] files. One file folds alone into its
//!   `.ori`, its unit inside it. More than one fold together where that takes less, in as many
//!   groups as have enough in common (see [`parts::fold_grouped`]): the files of a group share one
//!   unit, learnt over them, and keep it in one `.orinv`, beside the first of them and named after
//!   its folder (`chapters/chapters.orinv`; a second group's there is `chapters-2.orinv`), or in
//!   [`Fold::orinv_dir`], and each holds its lines and names its `.orinv`; each of the rest is
//!   folded alone, as if given alone, its unit inside its `.ori`. An `.orinv` other files still
//!   need is never replaced by one they can't unfold with. With [`Fold::no_orinv`], every file is
//!   folded alone, and no `.orinv` is written.
//! - **[`Squeeze::Auto`]** folds each file as the squeeze that folds it smallest does, and then
//!   folds them together where that takes less: those it folded by the table squeeze, as the
//!   table squeeze does, and the rest of the text files among them as the text squeeze does.
//! - **Every other squeeze** folds each file on its own, its index, when it keeps one, inside it.
//!
//! ```no_run
//! use orimoji::files::{self, Output};
//! use orimoji::{Alphabet, Fold, Squeeze};
//!
//! let how = Fold::new(Squeeze::Text, Alphabet::Base64Url).indexed();
//! let folded = files::fold_files(&["a.txt", "b.txt"], &how, &Output::default())?;
//! // a.txt.ori and b.txt.ori, and, if they share, their unit in the folder's .orinv:
//! for group in &folded.groups {
//!     println!("{:?} share {}", group.files, group.orinv.display());
//! }
//! // a.txt and b.txt again, refused if they would come to more than 1 GiB together:
//! files::unfold_files(&folded.written, None, None, &Output::default(), 1 << 30)?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use crate::ori::{self, Kind, OriFile};
use crate::parallel::{self, CHUNK_BYTES};
use crate::parts::{self, By, Together, Unit};
use crate::squeeze::{scan, table};
use crate::{
    Alphabet, Fold, FoldError, Index, Indexing, Judged, Squeeze, TableOptions, UnfoldError,
};
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::io::{BufRead, Read};
use std::path::{Component, Path, PathBuf};

/// The suffix a folded file of any squeeze but text and table takes beside the file it was folded
/// from.
pub const SUFFIX: &str = ".folded";

/// Where folded or unfolded files are written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Output {
    /// Beside them, under the suffix of what they are: a fold adds `.ori` for the text and table
    /// squeezes and `.folded` for any other; an unfold takes either off again, and adds
    /// `.unfolded` to a name that ends in neither.
    #[default]
    Beside,
    /// Over the files themselves.
    InPlace,
    /// Beside them, under this suffix: a fold adds it to each file's name; an unfold takes it off
    /// again, and adds `.unfolded` to a name that doesn't end in it.
    Suffix(String),
}

/// Files folded: where each was written, in their order; the groups of them folded together,
/// each sharing a unit in an `.orinv`; what became of the index; how it was decided; and the
/// squeeze.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldedFiles {
    pub written: Vec<PathBuf>,
    /// Each group of files folded together, in the order of their first files: none when each
    /// was folded on its own, its unit or index inside it. A file in no group holds its own.
    pub groups: Vec<Sharing>,
    /// For files folded together, the first group's unit's; for files each on its own, the first
    /// one's.
    pub indexing: Indexing,
    pub judged: Judged,
    /// The squeeze asked for, or the one [`Squeeze::Auto`] chose, when it chose one for them all.
    pub squeeze: Squeeze,
}

/// Files folded together, sharing one unit: the `.orinv` that holds it, and those of the files
/// written that unfold with it, in their order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sharing {
    pub orinv: PathBuf,
    pub files: Vec<PathBuf>,
}

/// Why files couldn't be folded or unfolded.
#[derive(Debug)]
#[non_exhaustive]
pub enum FilesError {
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
    Write {
        path: PathBuf,
        error: std::io::Error,
    },
    Fold {
        path: PathBuf,
        error: FoldError,
    },
    Unfold {
        path: PathBuf,
        error: UnfoldError,
    },
    /// A folded file is UTF-8 text, and this one isn't.
    NotText {
        path: PathBuf,
    },
    /// An `.orinv` is there holding another unit, which these files still unfold with: replaced,
    /// they couldn't.
    WouldOrphan {
        orinv: PathBuf,
        files: Vec<PathBuf>,
    },
    /// A file is where an `.orinv` is, or would go, and it is no `.orinv`.
    NotOrinv {
        path: PathBuf,
    },
    /// The files would unfold to more than `limit` bytes together, the most one unfold makes, as it
    /// holds them all until each has unfolded: `path` would pass it at its line `line`, after the
    /// `after` bytes the files before it came to. Refused before those bytes are made.
    TooLarge {
        path: PathBuf,
        line: usize,
        limit: usize,
        after: usize,
    },
}

impl fmt::Display for FilesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FilesError::Read { path, error } => write!(f, "{}: {error}", path.display()),
            FilesError::Write { path, error } => write!(f, "{}: {error}", path.display()),
            FilesError::Fold { path, error } => write!(f, "{}: {error}", path.display()),
            FilesError::Unfold { path, error } => write!(f, "{}: {error}", path.display()),
            FilesError::NotText { path } => {
                write!(f, "{}: a folded file is UTF-8, and this isn't", path.display())
            }
            FilesError::WouldOrphan { orinv, files } => {
                let files: Vec<String> =
                    files.iter().map(|file| file.display().to_string()).collect();
                write!(
                    f,
                    "{} holds the unit {} unfold with, so it isn't replaced: fold them too, fold \
                     with that unit (--use-fold-data-of), or put this one elsewhere (--orinv-dir)",
                    orinv.display(),
                    files.join(", ")
                )
            }
            FilesError::NotOrinv { path } => {
                write!(f, "{}: this file holds no unit, so it is no .orinv", path.display())
            }
            FilesError::TooLarge { path, line, limit, after: 0 } => {
                let path = path.display();
                write!(f, "{path}: line {line}: it would unfold to more than {limit} bytes")
            }
            FilesError::TooLarge { path, line, limit, after } => write!(
                f,
                "{}: line {line}: it would unfold to more than {limit} bytes with the files before \
                 it ({after} bytes)",
                path.display()
            ),
        }
    }
}

impl std::error::Error for FilesError {}

/// Folds the files at `paths`, writing each where `output` says, as the command line does: by the
/// text or the table squeeze, into `.ori` files, together where that takes less; by auto, each as
/// the squeeze that folds it smallest folds it, and then together as the text and table squeezes
/// fold them, where that takes less; by any other, each on its own, its index inside it.
pub fn fold_files<P: AsRef<Path>>(
    paths: &[P],
    how: &Fold,
    output: &Output,
) -> Result<FoldedFiles, FilesError> {
    let paths: Vec<PathBuf> = paths.iter().map(|path| path.as_ref().to_path_buf()).collect();
    fold_afresh(&paths, how, output)
}

/// Folds the files at `paths` with the data of the earlier fold at `previous`, so that the lines
/// they share with what it folded fold the same. For the text and table squeezes, `previous` is
/// an `.ori` or an `.orinv`, and the files are folded with its unit, in its alphabet, which `how`
/// must name: with an `.orinv`'s, or with that of an `.ori` naming one, they name it too, and join
/// the files that share it; with the unit of a whole `.ori`, one file holds it inside, and more
/// than one get an `.orinv` of their own holding it. With [`Fold::no_orinv`], each holds a copy of
/// it inside instead. For any other squeeze, `previous` is a folded file holding its index inside
/// it, if it has one. The squeeze must be the one `previous` was folded with, or auto, which takes
/// that one. [`earlier_fold`] says what `previous` decided, for `how` to agree with.
pub fn fold_files_using_data_of<P: AsRef<Path>>(
    paths: &[P],
    previous: &Path,
    how: &Fold,
    output: &Output,
) -> Result<FoldedFiles, FilesError> {
    let paths: Vec<PathBuf> = paths.iter().map(|path| path.as_ref().to_path_buf()).collect();
    let text = read_text(previous)?;
    match ori::is_ori(&text) {
        true => fold_kept(&paths, how, output, kept(previous, &text, how)?),
        false => fold_each_using_data_of(&paths, how, output, &text),
    }
}

/// A unit to keep: its kind, the unit, its alphabet, and the `.orinv` it is in, when it is in one.
struct Kept {
    kind: Kind,
    unit: Unit,
    alphabet: Alphabet,
    orinv: Option<PathBuf>,
}

/// The unit of the `.ori` or `.orinv` at `path`, whose text is `text`, to fold with as `how`
/// says: refused where `how` asks for a squeeze other than the one it belongs to, or auto, or for
/// an alphabet other than the one it is written in.
fn kept(path: &Path, text: &str, how: &Fold) -> Result<Kept, FilesError> {
    let refused = |error| FilesError::Fold { path: path.to_path_buf(), error };
    let kept = unit_kept(path, text)?;
    match &how.squeeze {
        Squeeze::Auto(_) => {}
        squeeze if Kind::of(squeeze) == Some(kept.kind) => {}
        _ => return Err(refused(FoldError::PreviousSqueeze(kept.kind.name().to_string()))),
    }
    match how.alphabet == kept.alphabet {
        true => Ok(kept),
        false => Err(refused(FoldError::PreviousAlphabet(kept.alphabet))),
    }
}

/// The unit of the `.ori` or `.orinv` at `path`, whose text is `text`: inside it, or in the
/// `.orinv` it names.
fn unit_kept(path: &Path, text: &str) -> Result<Kept, FilesError> {
    let refused = |error| FilesError::Fold { path: path.to_path_buf(), error };
    Ok(match ori::read(text).map_err(|error| refused(FoldError::Previous(error)))? {
        OriFile::Unit { kind, unit, alphabet } => {
            Kept { kind, unit, alphabet, orinv: Some(path.to_path_buf()) }
        }
        OriFile::Whole { kind, unit, alphabet, .. } => Kept { kind, unit, alphabet, orinv: None },
        OriFile::Apart { orinv, .. } => {
            let orinv = folder_of(path).join(orinv);
            let (kind, unit, alphabet) = read_unit(&orinv)?;
            Kept { kind, unit, alphabet, orinv: Some(orinv) }
        }
    })
}

/// What an earlier fold decided that a fold with its data keeps: see [`earlier_fold`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct EarlierFold {
    /// The squeeze it was folded with, by name.
    pub squeeze: String,
    /// The alphabet it is written in.
    pub alphabet: Alphabet,
    /// Whether its data is a unit, an `.ori`'s or an `.orinv`'s, which a fold with it is written
    /// in the alphabet of, into an `.ori`, never with readable tables; rather than the tables of a
    /// folded file.
    pub unit: bool,
    /// The `.orinv` its unit is in, which files folded with it join where it is: the file itself,
    /// or the one an `.ori` names.
    pub orinv: Option<PathBuf>,
    /// How a table's rows split, for a table's: what a fold with its models splits them by.
    pub table: Option<TableOptions>,
    /// Whether a folded file's tables are text as they are, not deflated: kept readable, or too
    /// small for deflating to pay, which, the kept tables being the same, comes to the same.
    pub readable: bool,
    /// Whether it squeezed the whole file as one stream (none, deflate), rather than a line at a
    /// time.
    pub whole: bool,
    /// For deflate a line at a time: how many lines above each line leaned on.
    pub lean: Option<usize>,
}

/// What the earlier fold at `path` decided that a fold with its data keeps, for a caller to
/// weigh what it asks against before folding: refused where the fold doesn't read, as folding
/// with its data would be.
pub fn earlier_fold(path: &Path) -> Result<EarlierFold, FilesError> {
    let text = read_text(path)?;
    let unread =
        |error| FilesError::Fold { path: path.to_path_buf(), error: FoldError::Previous(error) };
    if ori::is_ori(&text) {
        let Kept { kind, unit, alphabet, orinv } = unit_kept(path, &text)?;
        let table = match kind {
            Kind::Table => Some(table::options_of(&unit, alphabet).map_err(unread)?),
            Kind::Text => None,
        };
        let squeeze = kind.name().to_string();
        let (unit, readable, whole, lean) = (true, false, false, None);
        return Ok(EarlierFold { squeeze, alphabet, unit, orinv, table, readable, whole, lean });
    }
    let folded = crate::container::parse(&text).map_err(unread)?;
    let table = match folded.header.squeeze.as_str() {
        "table" => {
            let index = crate::squeeze::needed(&folded, None).map_err(unread)?;
            Some(table::options_in(&folded, index.as_ref()).map_err(unread)?)
        }
        _ => None,
    };
    let readable = text.lines().nth(1) != Some(crate::container::DEFLATED);
    let header = &folded.header;
    let whole = header.has("whole");
    let lean = match (header.squeeze.as_str(), whole) {
        ("deflate", false) => header.value("lean").and_then(|lean| lean.parse().ok()),
        _ => None,
    };
    let (squeeze, alphabet, unit, orinv) = (header.squeeze.clone(), header.alphabet, false, None);
    Ok(EarlierFold { squeeze, alphabet, unit, orinv, table, readable, whole, lean })
}

/// The unit in the `.orinv` at `path`, its kind, and its alphabet.
fn read_unit(path: &Path) -> Result<(Kind, Unit, Alphabet), FilesError> {
    let text = read_text(path)?;
    match ori::read(&text) {
        Ok(OriFile::Unit { kind, unit, alphabet }) => Ok((kind, unit, alphabet)),
        Ok(_) => Err(FilesError::NotOrinv { path: path.to_path_buf() }),
        Err(error) => Err(FilesError::Unfold { path: path.to_path_buf(), error }),
    }
}

/// The files at `paths` folded with the unit `kept`, into `.ori` files: one, with the unit of a
/// whole `.ori`, holding it inside; otherwise each naming the `.orinv` that holds it, the one it
/// was kept in, or, for the unit of a whole `.ori`, one of their own; or, as [`Fold::no_orinv`]
/// asks, each holding it inside.
fn fold_kept(
    paths: &[PathBuf],
    how: &Fold,
    output: &Output,
    kept: Kept,
) -> Result<FoldedFiles, FilesError> {
    let Kept { kind, unit, alphabet, orinv } = kept;
    let written: Vec<PathBuf> =
        paths.iter().map(|path| folded_name(path, output, ori::SUFFIX)).collect();
    let mut lines = Vec::with_capacity(paths.len());
    for path in paths {
        let failed = |error| FilesError::Fold { path: path.clone(), error };
        let text = String::from_utf8(read(path)?)
            .map_err(|error| failed(FoldError::NotText { at: error.utf8_error().valid_up_to() }))?;
        lines.push(kind.fold_using_data_of(&text, &unit, alphabet).map_err(failed)?);
    }
    let indexing = unit_indexing(kind, how.index, &unit, alphabet);
    let (placed, units) = match (&orinv, lines.len()) {
        (_, 0) => (Vec::new(), Vec::new()),
        (None, 1) => {
            (vec![Placed::Whole(ori::whole(kind, &lines[0], &unit, alphabet))], Vec::new())
        }
        _ if how.no_orinv => {
            let whole =
                |lines: Vec<String>| Placed::Whole(ori::whole(kind, &lines, &unit, alphabet));
            (lines.into_iter().map(whole).collect(), Vec::new())
        }
        _ => {
            let placed = lines.into_iter().map(|lines| Placed::Shares { group: 0, lines });
            (placed.collect(), vec![(kind, unit)])
        }
    };
    // The .orinv kept holds the unit of the files that name it, when there are any.
    let orinv = orinv.filter(|_| !units.is_empty());
    let groups = place(&written, placed, &units, orinv, how.orinv_dir.as_deref(), alphabet)?;
    let squeeze = squeeze_of(kind, &how.squeeze);
    Ok(FoldedFiles { written, groups, indexing, judged: Judged::Estimated, squeeze })
}

/// A file folded, to write: its lines, which unfold with the unit of a group, or its whole text.
enum Placed {
    Shares { group: usize, lines: Vec<String> },
    Whole(String),
}

/// Writes each file folded to its place in `written`: those of a group as `.ori` files naming the
/// `.orinv` that holds its unit, of `units`, each with its kind, and the rest whole. The `.orinv` of each group goes
/// beside its first file, or in `dir`, named after that file's folder, unless `kept`, an `.orinv`
/// kept as it is, holds the only one. Each `.orinv` is written first, unless it holds its unit
/// already; another unit there is replaced only if no file but these unfolds with it.
fn place(
    written: &[PathBuf],
    placed: Vec<Placed>,
    units: &[(Kind, Unit)],
    kept: Option<PathBuf>,
    dir: Option<&Path>,
    alphabet: Alphabet,
) -> Result<Vec<Sharing>, FilesError> {
    let firsts: Vec<&Path> = (0..units.len())
        .map(|wanted| {
            let first = written.iter().zip(&placed).find(
                |(_, placed)| matches!(placed, Placed::Shares { group, .. } if *group == wanted),
            );
            first.map(|(target, _)| target.as_path()).expect("a group has files")
        })
        .collect();
    let orinvs = match &kept {
        Some(kept) => vec![kept.clone()],
        None => orinv_paths(&firsts, dir)?,
    };
    let mut groups: Vec<Sharing> =
        orinvs.iter().map(|orinv| Sharing { orinv: orinv.clone(), files: Vec::new() }).collect();
    let files: Vec<(PathBuf, String)> = written
        .iter()
        .zip(placed)
        .map(|(target, placed)| match placed {
            Placed::Shares { group, lines } => {
                groups[group].files.push(target.clone());
                let orinv = relative(folder_of(target), &orinvs[group]);
                let (kind, unit) = &units[group];
                (target.clone(), ori::apart(*kind, &lines, &orinv, unit, alphabet))
            }
            Placed::Whole(text) => (target.clone(), text),
        })
        .collect();
    if kept.is_none() {
        for (orinv, (kind, unit)) in orinvs.iter().zip(units) {
            let unit_file = ori::unit_file(*kind, unit, alphabet);
            if !already_there(orinv, &unit_file, written)? {
                write(orinv, unit_file.as_bytes())?;
            }
        }
    }
    for (target, text) in &files {
        write(target, text.as_bytes())?;
    }
    Ok(groups)
}

/// Where the `.orinv` of each group goes, the first file of each folded to `firsts[i]`: as
/// [`orinv_path`] says, and a name an earlier group took in the same place numbered,
/// `chapters-2.orinv` after `chapters.orinv`.
fn orinv_paths(firsts: &[&Path], dir: Option<&Path>) -> Result<Vec<PathBuf>, FilesError> {
    let mut taken: Vec<PathBuf> = Vec::new();
    let mut paths = Vec::with_capacity(firsts.len());
    for first in firsts {
        let path = orinv_path(first, dir)?;
        let folder = folder_of(&path).to_path_buf();
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned());
        let name = name.unwrap_or_default();
        let stem = name.strip_suffix(ori::UNIT_SUFFIX).unwrap_or(&name).to_string();
        // The same place, however its folder is spelt.
        let place = canonical(&folder).unwrap_or_else(|| folder.clone());
        let mut number = 1;
        let mut chosen = path;
        while taken.contains(&place.join(chosen.file_name().unwrap_or_default())) {
            number += 1;
            chosen = folder.join(format!("{stem}-{number}{}", ori::UNIT_SUFFIX));
        }
        taken.push(place.join(chosen.file_name().unwrap_or_default()));
        paths.push(chosen);
    }
    Ok(paths)
}

/// Whether the `.orinv` at `path` holds `unit_file` already, and so needn't be written. Another
/// unit there is replaced only if no file but those being written now unfolds with it.
fn already_there(path: &Path, unit_file: &str, writing: &[PathBuf]) -> Result<bool, FilesError> {
    let existing = match std::fs::read_to_string(path) {
        Ok(existing) => existing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(FilesError::Read { path: path.to_path_buf(), error }),
    };
    if existing == unit_file {
        return Ok(true);
    }
    let Ok(OriFile::Unit { unit, .. }) = ori::read(&existing) else {
        return Err(FilesError::NotOrinv { path: path.to_path_buf() });
    };
    let files = orphans(path, unit.fingerprint(), writing);
    match files.is_empty() {
        true => Ok(false),
        false => Err(FilesError::WouldOrphan { orinv: path.to_path_buf(), files }),
    }
}

/// The files that unfold with the unit of `fingerprint` in the `.orinv` at `orinv` and aren't
/// among `writing`: those in its folder and in the folders of `writing`. (Files sharing it from
/// further away aren't looked for.)
fn orphans(orinv: &Path, fingerprint: u32, writing: &[PathBuf]) -> Vec<PathBuf> {
    let Some(target) = canonical(orinv) else { return Vec::new() };
    let writing: BTreeSet<PathBuf> = writing.iter().filter_map(|path| canonical(path)).collect();
    let folders: BTreeSet<PathBuf> = std::iter::once(folder_of(orinv).to_path_buf())
        .chain(writing.iter().map(|path| folder_of(path).to_path_buf()))
        .filter_map(|folder| canonical(&folder))
        .collect();
    let mut found = Vec::new();
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(&folder) else { continue };
        for path in entries.flatten().map(|entry| entry.path()) {
            let Some((named, print)) = first_line(&path).and_then(|line| ori::names(&line)) else {
                continue;
            };
            let same = canonical(&folder.join(named)).is_some_and(|named| named == target);
            let written_now = canonical(&path).is_some_and(|path| writing.contains(&path));
            if same && print == fingerprint && !written_now {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// The first line of the file at `path`, if it is a file and its first line is a short one.
fn first_line(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok().filter(|_| path.is_file())?;
    let mut line = String::new();
    std::io::BufReader::new(file.take(4096)).read_line(&mut line).ok()?;
    Some(line.trim_end_matches(['\n', '\r']).to_string())
}

/// The name of the `.orinv` of files folded together, the first that shares it written to
/// `first`: that one's folder's name, or `folded` for a folder that has none, as the root has none.
fn orinv_name(first: &Path) -> String {
    let name = std::fs::canonicalize(folder_of(first))
        .ok()
        .and_then(|folder| folder.file_name().map(|name| name.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "folded".to_string());
    format!("{name}{}", ori::UNIT_SUFFIX)
}

/// Where the `.orinv` of files folded together goes, the first that shares it written to `first`:
/// in `dir`, or beside that one, named after its folder.
fn orinv_path(first: &Path, dir: Option<&Path>) -> Result<PathBuf, FilesError> {
    let dir = match dir {
        Some(dir) => {
            std::fs::create_dir_all(dir)
                .map_err(|error| FilesError::Write { path: dir.to_path_buf(), error })?;
            dir.to_path_buf()
        }
        None => folder_of(first).to_path_buf(),
    };
    Ok(dir.join(orinv_name(first)))
}

/// `to`, as a path from the folder `from`, `/` between its parts.
fn relative(from: &Path, to: &Path) -> String {
    let name = to.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let (Ok(from), Ok(folder)) =
        (std::fs::canonicalize(from), std::fs::canonicalize(folder_of(to)))
    else {
        return to.to_string_lossy().replace('\\', "/");
    };
    let parts = |path: &Path| -> Vec<String> {
        path.components()
            .filter_map(|part| match part {
                Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect()
    };
    let (from, folder) = (parts(&from), parts(&folder));
    let common = from.iter().zip(&folder).take_while(|(a, b)| a == b).count();
    let mut path: Vec<String> = vec!["..".to_string(); from.len() - common];
    path.extend(folder[common..].iter().cloned());
    path.push(name);
    path.join("/")
}

/// `path` with every link and `..` resolved: itself if it is there, or the folder it would be in
/// and its name.
fn canonical(path: &Path) -> Option<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(path) => Some(path),
        Err(_) => Some(std::fs::canonicalize(folder_of(path)).ok()?.join(path.file_name()?)),
    }
}

/// The files at `paths`, each folded alone, as if given alone, its unit or index inside it; then,
/// by the text and table squeezes and by auto, those that take less sharing a unit folded
/// together, in as many groups as have enough in common, each group's unit in an `.orinv`; unless
/// [`Fold::no_orinv`] asks for each alone. Tables kept readable are each folded alone, since a
/// shared unit is folded whole.
fn fold_afresh(paths: &[PathBuf], how: &Fold, output: &Output) -> Result<FoldedFiles, FilesError> {
    let may_group = matches!(how.squeeze, Squeeze::Auto(_) | Squeeze::Text | Squeeze::Table(_))
        && paths.len() > 1
        && !how.readable
        && !how.no_orinv;
    // Each file alone, and, where they may group, its text, kept until the groups are known.
    let fold_alone = |path: &PathBuf| -> Result<(crate::Folded, Option<String>), FilesError> {
        let input = read(path)?;
        // Buffered on the disk the folds go to, which a system's temporary folder may not be.
        let beside = folder_of(&folded_name(path, output, SUFFIX)).to_path_buf();
        let buffer_folder = how.buffer_folder.clone().or(Some(beside));
        let how = Fold { index_inside: true, buffer_folder, ..how.clone() };
        let folded = crate::fold(&input, &how)
            .map_err(|error| FilesError::Fold { path: path.clone(), error })?;
        Ok((folded, may_group.then(|| String::from_utf8(input).ok()).flatten()))
    };
    // Files of a chunk or less are folded all at once, each on a thread of its own, as each is
    // read on one; larger ones one at a time, each read on every thread. A fold that measures
    // against a time limit has the machine to itself.
    let small: Vec<bool> = paths
        .iter()
        .map(|path| {
            let size = std::fs::metadata(path).map(|meta| meta.len());
            how.measure_up_to.is_none() && size.is_ok_and(|size| size <= CHUNK_BYTES as u64)
        })
        .collect();
    let smalls: Vec<&PathBuf> =
        paths.iter().zip(&small).filter(|&(_, &small)| small).map(|(path, _)| path).collect();
    let mut smalls = parallel::map(&smalls, |path| fold_alone(path)).into_iter();
    let mut alone: Vec<crate::Folded> = Vec::with_capacity(paths.len());
    let mut texts: Vec<Option<String>> = Vec::with_capacity(paths.len());
    for (path, small) in paths.iter().zip(small) {
        let (folded, text) = match small {
            true => smalls.next().expect("a small file was folded"),
            false => fold_alone(path),
        }?;
        alone.push(folded);
        texts.push(text);
    }
    let groups = match may_group {
        true => grouped(paths, &texts, &alone, how, output),
        false => Vec::new(),
    };
    drop(texts);
    // The first group's, or, when none shares, the first file's.
    let (indexing, judged) = match groups.first() {
        Some((kind, _, together)) => {
            let judged = match (kind, how.index) {
                (Kind::Text, true) => Judged::Weighed,
                _ => Judged::Estimated,
            };
            (unit_indexing(*kind, how.index, &together.unit, how.alphabet), judged)
        }
        None => match alone.first() {
            Some(folded) => (folded.indexing.clone(), folded.judged),
            None => (Indexing::Off, Judged::Estimated),
        },
    };
    // Each file's group, and its place in it, if it is in one.
    let mut group_of = vec![None; paths.len()];
    for (group, (_, sharing, _)) in groups.iter().enumerate() {
        for (place, &at) in sharing.iter().enumerate() {
            group_of[at] = Some((group, place));
        }
    }
    let (mut units, mut lines) = (Vec::new(), Vec::new());
    for (kind, _, Together { lines: each, unit }) in groups {
        units.push((kind, unit));
        lines.push(each);
    }
    let (mut written, mut placed, mut chosen) = (Vec::new(), Vec::new(), Vec::new());
    for ((path, folded), group) in paths.iter().zip(alone).zip(group_of) {
        match group {
            Some((group, place)) => {
                written.push(folded_name(path, output, ori::SUFFIX));
                let lines = std::mem::take(&mut lines[group][place]);
                placed.push(Placed::Shares { group, lines });
                chosen.push(squeeze_of(units[group].0, &folded.squeeze));
            }
            None => {
                let suffix = if ori::is_ori(&folded.text) { ori::SUFFIX } else { SUFFIX };
                written.push(folded_name(path, output, suffix));
                placed.push(Placed::Whole(folded.text));
                chosen.push(folded.squeeze);
            }
        }
    }
    // The squeeze auto chose, when it chose one for them all.
    let squeeze = match chosen.first() {
        Some(first) if chosen.iter().all(|squeeze| squeeze.name() == first.name()) => first.clone(),
        _ => how.squeeze.clone(),
    };
    let groups = place(&written, placed, &units, None, how.orinv_dir.as_deref(), how.alphabet)?;
    Ok(FoldedFiles { written, groups, indexing, judged, squeeze })
}

/// How a file folded alone by `chosen` may fold together with others, folding as `asked` says: by
/// the text or the table squeeze, when it is asked for; under auto, by the table squeeze where
/// auto chose it, and otherwise by the text squeeze; and not at all by any other.
fn grouping<'a>(asked: &'a Squeeze, chosen: &Squeeze) -> Option<By<'a>> {
    match (asked, chosen) {
        (Squeeze::Text, _) => Some(By::Text),
        (Squeeze::Table(options), _) | (Squeeze::Auto(options), Squeeze::Table(_)) => {
            Some(By::Table(options))
        }
        (Squeeze::Auto(_), _) => Some(By::Text),
        _ => None,
    }
}

/// The groups of the files at `paths` that take less sharing a unit than as they were folded
/// alone, into `alone`: of those whose `texts` were kept, each with the files that may group the
/// same way (see [`grouping`]), weighed against what each takes alone. Each group with its kind,
/// the files' places, and their fold together, in the order of their first files.
fn grouped(
    paths: &[PathBuf],
    texts: &[Option<String>],
    alone: &[crate::Folded],
    how: &Fold,
    output: &Output,
) -> Vec<(Kind, Vec<usize>, Together)> {
    let ways: Vec<Option<By<'_>>> =
        alone.iter().map(|folded| grouping(&how.squeeze, &folded.squeeze)).collect();
    let mut found: Vec<(Kind, Vec<usize>, Together)> = Vec::new();
    for kind in [Kind::Text, Kind::Table] {
        let candidates: Vec<usize> = (0..paths.len())
            .filter(|&at| texts[at].is_some() && ways[at].is_some_and(|by| by.kind() == kind))
            .collect();
        if candidates.len() < 2 {
            continue;
        }
        let by = ways[candidates[0]].expect("a candidate groups some way");
        // Weighed as if the first of them shares, and so names the .orinv.
        let first = folded_name(&paths[candidates[0]], output, ori::SUFFIX);
        let overheads = ori::overheads(kind, how.alphabet, &orinv_name(&first));
        let sizes: Vec<usize> = candidates.iter().map(|&at| alone[at].text.len()).collect();
        let members: Vec<&str> = candidates.iter().filter_map(|&at| texts[at].as_deref()).collect();
        let reads = scan::Read::each(&members, how.index);
        for (sharing, together) in
            parts::groups(by, &members, &reads, how.alphabet, how.index, overheads, &sizes)
        {
            found.push((kind, sharing.into_iter().map(|at| candidates[at]).collect(), together));
        }
    }
    found.sort_by_key(|(_, sharing, _)| sharing[0]);
    found
}

/// The files at `paths`, each folded on its own with the data of `previous`, a folded file of the
/// first two formats, its index inside it.
fn fold_each_using_data_of(
    paths: &[PathBuf],
    how: &Fold,
    output: &Output,
    previous: &str,
) -> Result<FoldedFiles, FilesError> {
    let how = Fold { index_inside: true, ..how.clone() };
    let (mut written, mut placed) = (Vec::new(), Vec::new());
    for path in paths {
        let input = read(path)?;
        let text = crate::fold_using_data_of(&input, previous, None, &how)
            .map_err(|error| FilesError::Fold { path: path.clone(), error })?;
        written.push(folded_name(path, output, SUFFIX));
        placed.push(Placed::Whole(text));
    }
    let groups = place(&written, placed, &[], None, None, how.alphabet)?;
    let (indexing, judged, squeeze) = (Indexing::Off, Judged::Estimated, how.squeeze.clone());
    Ok(FoldedFiles { written, groups, indexing, judged, squeeze })
}

/// What became of the index of files sharing `unit`, a unit of `kind` in `alphabet`: a text's
/// is its index, and a table's the values its tables list.
fn unit_indexing(kind: Kind, index: bool, unit: &Unit, alphabet: Alphabet) -> Indexing {
    match kind {
        Kind::Text => match (index, unit.index.clone()) {
            (_, Some(index)) => Indexing::Index(index),
            (true, None) => Indexing::Unneeded,
            (false, None) => Indexing::Off,
        },
        Kind::Table => {
            let listed = table::listed(unit, alphabet).unwrap_or_default();
            crate::indexing_of(index || !listed.is_empty(), listed)
        }
    }
}

/// The squeeze whose folds have units of `kind`, with the options of `asked` where it has any.
fn squeeze_of(kind: Kind, asked: &Squeeze) -> Squeeze {
    match (kind, asked) {
        (Kind::Text, _) => Squeeze::Text,
        (Kind::Table, Squeeze::Table(options) | Squeeze::Auto(options)) => {
            Squeeze::Table(options.clone())
        }
        (Kind::Table, _) => Squeeze::Table(TableOptions::default()),
    }
}

/// One stream folded, as the command line folds standard input, or a single file to `--output`:
/// its text, and what became of its index, how it was decided, and its squeeze.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldedStream {
    pub text: String,
    pub indexing: Indexing,
    pub judged: Judged,
    pub squeeze: Squeeze,
}

/// `input`, read from `path` (`-` for standard input), folded as the command line folds one
/// stream, to be written in the folder `into`: as [`crate::fold`] folds it, the text and table
/// squeezes into a whole `.ori`. With the data of the earlier fold at `data_of`: of a folded file,
/// as [`crate::fold_using_data_of`] does; the unit of an `.ori` or an `.orinv`, into an `.ori`
/// holding the unit of a whole `.ori` inside, or naming the `.orinv` the unit is in, as a path
/// from `into`, unless [`Fold::no_orinv`] asks for a copy of it inside.
pub fn fold_stream(
    input: &[u8],
    path: &Path,
    how: &Fold,
    data_of: Option<&Path>,
    into: &Path,
) -> Result<FoldedStream, FilesError> {
    let failed = |error| FilesError::Fold { path: path.to_path_buf(), error };
    let how = Fold { index_inside: true, ..how.clone() };
    let Some(earlier) = data_of else {
        let crate::Folded { text, indexing, judged, squeeze } =
            crate::fold(input, &how).map_err(failed)?;
        return Ok(FoldedStream { text, indexing, judged, squeeze });
    };
    let previous = read_text(earlier)?;
    if !ori::is_ori(&previous) {
        let text = crate::fold_using_data_of(input, &previous, None, &how).map_err(failed)?;
        let (indexing, judged) = (Indexing::Off, Judged::Estimated);
        return Ok(FoldedStream { text, indexing, judged, squeeze: how.squeeze.clone() });
    }
    let Kept { kind, unit, alphabet, orinv } = kept(earlier, &previous, &how)?;
    let input = std::str::from_utf8(input)
        .map_err(|error| failed(FoldError::NotText { at: error.valid_up_to() }))?;
    let lines = kind.fold_using_data_of(input, &unit, alphabet).map_err(failed)?;
    let text = match orinv {
        Some(orinv) if !how.no_orinv => {
            ori::apart(kind, &lines, &relative(into, &orinv), &unit, alphabet)
        }
        _ => ori::whole(kind, &lines, &unit, alphabet),
    };
    let indexing = unit_indexing(kind, how.index, &unit, alphabet);
    let squeeze = squeeze_of(kind, &how.squeeze);
    Ok(FoldedStream { text, indexing, judged: Judged::Estimated, squeeze })
}

/// `text`, read from `path` (`-` for standard input), unfolded as the command line unfolds one
/// stream: a folded file of format 1 keeping its index beside it, with `index`; an `.ori` whose
/// lines are apart from their unit, with the `.orinv` at `orinv` when given, and otherwise the one
/// it names, as a path from the folder `from`. Refused ([`FilesError::TooLarge`]) where it would
/// come to more than `limit` bytes, before those bytes are made.
pub fn unfold_stream(
    text: &str,
    path: &Path,
    index: Option<&Index>,
    orinv: Option<&Path>,
    from: &Path,
    limit: usize,
) -> Result<Vec<u8>, FilesError> {
    let refused = |error| refusal(path, error, limit, 0);
    if !ori::is_ori(text) {
        return crate::unfold_within(text, index, limit).map_err(refused);
    }
    let unit = match ori::read(text).map_err(refused)? {
        OriFile::Apart { kind, orinv: named, .. } => Some(match orinv {
            Some(given) => {
                let (its, unit, _) = read_unit(given)?;
                of_kind(path, kind, its, unit)?
            }
            None => {
                let (its, unit) = named_unit(path, &from.join(named))?;
                of_kind(path, kind, its, unit)?
            }
        }),
        _ => None,
    };
    Ok(ori::unfold(text, unit.as_ref(), limit).map_err(refused)?.into_bytes())
}

/// What refused the unfold of the file at `path`, after the `after` bytes the files before it came
/// to, `limit` being the most they come to together.
fn refusal(path: &Path, error: UnfoldError, limit: usize, after: usize) -> FilesError {
    match error {
        UnfoldError::TooLarge { line, .. } => {
            FilesError::TooLarge { path: path.to_path_buf(), line, limit, after }
        }
        error => FilesError::Unfold { path: path.to_path_buf(), error },
    }
}

/// The folder `path` is in: `.` for a bare name.
fn folder_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Unfolds the files at `paths`, writing each where `output` says, and gives back where each was
/// written. A folded file of format 1 that keeps its index beside it unfolds with `index`; an
/// `.ori` whose lines are apart from their unit, with the `.orinv` at `orinv` when given, and the
/// one it names otherwise. Every file is held until all have unfolded, so they come to no more
/// than `limit` bytes together: the file that would pass it is refused
/// ([`FilesError::TooLarge`]) before it does, and nothing is written.
pub fn unfold_files<P: AsRef<Path>>(
    paths: &[P],
    index: Option<&Index>,
    orinv: Option<&Path>,
    output: &Output,
    limit: usize,
) -> Result<Vec<PathBuf>, FilesError> {
    let given = orinv.map(read_unit).transpose()?.map(|(kind, unit, _)| (kind, unit));
    let mut units: HashMap<PathBuf, (Kind, Unit)> = HashMap::new();
    let mut unfolded = Vec::with_capacity(paths.len());
    let mut after = 0;
    for path in paths {
        let path = path.as_ref();
        let text = read_text(path)?;
        let room = limit - after;
        let refused = move |error| refusal(path, error, limit, after);
        let bytes = match ori::is_ori(&text) {
            false => crate::unfold_within(&text, index, room).map_err(refused)?,
            true => {
                let unit = match (ori::read(&text).map_err(refused)?, &given) {
                    (OriFile::Apart { kind, .. }, Some((its, unit))) => {
                        Some(of_kind(path, kind, *its, unit.clone())?)
                    }
                    (OriFile::Apart { kind, orinv, .. }, None) => {
                        let named = folder_of(path).join(&orinv);
                        let key = canonical(&named).unwrap_or_else(|| named.clone());
                        if !units.contains_key(&key) {
                            units.insert(key.clone(), named_unit(path, &named)?);
                        }
                        let (its, unit) = units[&key].clone();
                        Some(of_kind(path, kind, its, unit)?)
                    }
                    _ => None,
                };
                ori::unfold(&text, unit.as_ref(), room).map_err(refused)?.into_bytes()
            }
        };
        after += bytes.len();
        unfolded.push((unfolded_name(path, output), bytes));
    }
    for (target, bytes) in &unfolded {
        write(target, bytes)?;
    }
    Ok(unfolded.into_iter().map(|(target, _)| target).collect())
}

/// The unit of the `.ori` at `path`, in the `.orinv` it names, at `named`, and its kind: refused
/// as missing when nothing is there, so that it can be given instead.
fn named_unit(path: &Path, named: &Path) -> Result<(Kind, Unit), FilesError> {
    match read_unit(named) {
        Err(FilesError::Read { error, .. }) if error.kind() == std::io::ErrorKind::NotFound => {
            let error = UnfoldError::NeedsOrinv(named.display().to_string());
            Err(FilesError::Unfold { path: path.to_path_buf(), error })
        }
        read => read.map(|(kind, unit, _)| (kind, unit)),
    }
}

/// `unit`, of the kind `its`, for the lines of the `.ori` at `path`, which unfold with a unit of
/// `kind`: refused as another's where the two differ.
fn of_kind(path: &Path, kind: Kind, its: Kind, unit: Unit) -> Result<Unit, FilesError> {
    match its == kind {
        true => Ok(unit),
        false => {
            Err(FilesError::Unfold { path: path.to_path_buf(), error: UnfoldError::WrongOrinv })
        }
    }
}

/// Where a fold of `path` goes, `suffix` being its kind's.
fn folded_name(path: &Path, output: &Output, suffix: &str) -> PathBuf {
    match output {
        Output::InPlace => path.to_path_buf(),
        Output::Beside => with_name(path, |name| format!("{name}{suffix}")),
        Output::Suffix(suffix) => with_name(path, |name| format!("{name}{suffix}")),
    }
}

/// Where an unfold of `path` goes.
fn unfolded_name(path: &Path, output: &Output) -> PathBuf {
    let without = |name: &str, suffixes: &[&str]| {
        let stem = suffixes
            .iter()
            .filter(|suffix| !suffix.is_empty())
            .find_map(|suffix| name.strip_suffix(suffix).filter(|stem| !stem.is_empty()));
        stem.map_or_else(|| format!("{name}.unfolded"), str::to_string)
    };
    match output {
        Output::InPlace => path.to_path_buf(),
        Output::Beside => with_name(path, |name| without(name, &[ori::SUFFIX, SUFFIX])),
        Output::Suffix(suffix) => with_name(path, |name| without(name, &[suffix.as_str()])),
    }
}

fn with_name(path: &Path, rename: impl Fn(&str) -> String) -> PathBuf {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(rename(&name))
}

fn read(path: &Path) -> Result<Vec<u8>, FilesError> {
    std::fs::read(path).map_err(|error| FilesError::Read { path: path.to_path_buf(), error })
}

fn read_text(path: &Path) -> Result<String, FilesError> {
    String::from_utf8(read(path)?).map_err(|_| FilesError::NotText { path: path.to_path_buf() })
}

/// Writes `bytes` to a temporary file beside `path` and renames it into place, keeping the
/// permissions of a file it replaces.
fn write(path: &Path, bytes: &[u8]) -> Result<(), FilesError> {
    let failed = |error| FilesError::Write { path: path.to_path_buf(), error };
    let temporary = with_name(path, |name| format!(".{name}.orimoji-{}", std::process::id()));
    std::fs::write(&temporary, bytes).map_err(failed)?;
    let kept = std::fs::metadata(path).map(|metadata| metadata.permissions());
    let placed = kept
        .map_or(Ok(()), |permissions| std::fs::set_permissions(&temporary, permissions))
        .and_then(|()| std::fs::rename(&temporary, path));
    if let Err(error) = placed {
        let _ = std::fs::remove_file(&temporary);
        return Err(failed(error));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_suffix_is_added_by_a_fold_and_taken_off_by_an_unfold() {
        let beside = Output::default();
        let suffix = Output::Suffix(SUFFIX.to_string());
        let folded = |path, output| folded_name(Path::new(path), output, ori::SUFFIX);
        let unfolded = |path, output| unfolded_name(Path::new(path), output);
        assert_eq!(folded("dir/a.txt", &beside), Path::new("dir/a.txt.ori"));
        assert_eq!(folded("dir/a.txt", &suffix), Path::new("dir/a.txt.folded"));
        assert_eq!(unfolded("dir/a.txt.ori", &beside), Path::new("dir/a.txt"));
        assert_eq!(unfolded("dir/a.txt.folded", &beside), Path::new("dir/a.txt"));
        assert_eq!(unfolded("dir/a.txt.folded", &suffix), Path::new("dir/a.txt"));
        assert_eq!(unfolded("dir/a.txt", &suffix), Path::new("dir/a.txt.unfolded"));
        assert_eq!(unfolded(".ori", &beside), Path::new(".ori.unfolded"));
        assert_eq!(folded("a", &Output::InPlace), Path::new("a"));
    }

    #[test]
    fn a_path_from_one_folder_to_another_climbs_and_descends() {
        let root = std::env::temp_dir().join(format!("orimoji-relative-{}", std::process::id()));
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join("c")).unwrap();
        assert_eq!(relative(&root.join("a/b"), &root.join("c/x.orinv")), "../../c/x.orinv");
        assert_eq!(relative(&root.join("c"), &root.join("c/x.orinv")), "x.orinv");
        assert_eq!(relative(&root.join("a"), &root.join("a/b/x.orinv")), "b/x.orinv");
        std::fs::remove_dir_all(root).unwrap();
    }
}
