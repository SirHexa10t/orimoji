//! Files that keep a fold's unit with its lines, so that what they need to unfold is never lost:
//! for the squeezes whose folds have a unit, each of its [`Kind`]. The text squeeze folds into
//! [`parts`], its unit the code its lines are spelled in; the table squeeze's unit is its columns'
//! models. The other squeezes have none, and write folded files.
//!
//! A text folded alone is one `.ori`, its unit inside it:
//!
//! ```text
//! === orimoji 3 text base64url index=2 ===     the format, the squeeze, the alphabet, and how many
//! === unit ===                                 values the unit's index holds, when it has one
//! IgHKTHHM                                     the choices
//! CsqhghG1A-RVVPO00t…                          the code table
//! God                                          the index, a value a line
//! and
//! === body ===
//! _8wTxNYlmw                                   a line for each line of the text
//! ```
//!
//! A table's is laid out the same, `table` in its header: its unit is its choices and its tables,
//! the values its columns list written in them, so it has no index of its own; and a line that is
//! no row is kept in its body behind a space, readable.
//!
//! Texts folded together share one unit, kept once in an `.orinv`, its header and its unit and no
//! body. Each one's `.ori` keeps only its lines, and names the `.orinv`, as a path from its own
//! folder, and the fingerprint of the unit in it, so that it is never unfolded with another:
//!
//! ```text
//! === orimoji 3 text base64url orinv=chapters.orinv unit=3f2a91c0 ===
//! === body ===
//! _8wTxNYlmw
//! ```
//!
//! On the command line, and in [`crate::files`], a unit is only ever given as a file.

use crate::alphabet::Alphabet;
use crate::container::{self, Header};
use crate::error::{FoldError, UnfoldError};
use crate::escape::{escape, unescape};
use crate::parts::{self, Overheads, Unit};
use crate::squeeze::{Squeeze, table};

/// The suffix of a file that keeps a unit with its lines, beside the file it was folded from.
pub const SUFFIX: &str = ".ori";

/// The suffix of a file holding the unit that files folded together share.
pub const UNIT_SUFFIX: &str = ".orinv";

/// The format an `.ori` or an `.orinv` is in: the first to keep a unit with its lines. (Format 2
/// is a folded file keeping its index inside it.)
const VERSION: u32 = 3;

const UNIT: &str = "=== unit ===";
const BODY: &str = "=== body ===";

/// The squeezes whose folds have a unit, and so are kept in `.ori` files; what a unit holds is
/// each one's own to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The text squeeze's: the choices its fold made, the code its lines are spelled in, and the
    /// index, when one paid (see [`parts`]).
    Text,
    /// The table squeeze's: its choices, and its tables, which hold each column's model, the
    /// values the columns list, and the spelling they share.
    Table,
}

impl Kind {
    /// The name its files' headers give its squeeze.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Table => "table",
        }
    }

    /// The kind of unit `squeeze` folds with, if its folds have one.
    pub fn of(squeeze: &Squeeze) -> Option<Kind> {
        match squeeze {
            Squeeze::Text => Some(Kind::Text),
            Squeeze::Table(_) => Some(Kind::Table),
            _ => None,
        }
    }

    fn named(name: &str) -> Option<Kind> {
        [Kind::Text, Kind::Table].into_iter().find(|kind| kind.name() == name)
    }

    /// What `lines` folded with `unit`, a unit of this kind, hold, as [`parts::unfold`] says.
    pub(crate) fn unfold<S: AsRef<str>>(
        self,
        lines: &[S],
        unit: &Unit,
        alphabet: Alphabet,
        limit: usize,
    ) -> Result<String, UnfoldError> {
        match self {
            Kind::Text => parts::unfold(lines, unit, alphabet, limit),
            Kind::Table => table::unfold(lines, unit, alphabet, limit),
        }
    }

    /// `text` folded with `unit`, a unit of this kind made before, as
    /// [`parts::fold_using_data_of`] folds it.
    pub(crate) fn fold_using_data_of(
        self,
        text: &str,
        unit: &Unit,
        alphabet: Alphabet,
    ) -> Result<Vec<String>, FoldError> {
        match self {
            Kind::Text => parts::fold_using_data_of(text, unit, alphabet),
            Kind::Table => table::fold_using_data_of(text, unit, alphabet),
        }
    }
}

/// An `.ori` or an `.orinv`, read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OriFile {
    /// A text folded alone: its lines, and the unit inside the file.
    Whole { kind: Kind, alphabet: Alphabet, unit: Unit, lines: Vec<String> },
    /// The lines of a text folded together with others: the `.orinv` holding their unit, as a
    /// path from the file's own folder, and the fingerprint of that unit.
    Apart { kind: Kind, alphabet: Alphabet, orinv: String, fingerprint: u32, lines: Vec<String> },
    /// A unit alone: an `.orinv`.
    Unit { kind: Kind, alphabet: Alphabet, unit: Unit },
}

impl OriFile {
    /// The kind of unit it holds, or its lines unfold with.
    pub fn kind(&self) -> Kind {
        match self {
            OriFile::Whole { kind, .. }
            | OriFile::Apart { kind, .. }
            | OriFile::Unit { kind, .. } => *kind,
        }
    }
}

/// The text of an `.ori` holding `lines` and the `unit` they unfold with, a unit of `kind`.
pub fn whole(kind: Kind, lines: &[String], unit: &Unit, alphabet: Alphabet) -> String {
    let mut out = header_with_unit(kind, unit, alphabet);
    out.push_str(BODY);
    out.push('\n');
    push_lines(&mut out, lines);
    out
}

/// The text of an `.ori` holding `lines` folded together with other files', whose `unit`, a unit
/// of `kind`, is in the `.orinv` at `orinv`, a path from the `.ori`'s own folder.
pub fn apart(kind: Kind, lines: &[String], orinv: &str, unit: &Unit, alphabet: Alphabet) -> String {
    // The header's options are words: a space in the path is written as the escape of one.
    let orinv = escape(orinv).replace(' ', "\\u{20}");
    let options = vec![format!("orinv={orinv}"), format!("unit={:08x}", unit.fingerprint())];
    let header = Header { version: VERSION, squeeze: kind.name().to_string(), alphabet, options };
    let mut out = header.line();
    out.push('\n');
    out.push_str(BODY);
    out.push('\n');
    push_lines(&mut out, lines);
    out
}

/// The text of an `.orinv` holding `unit`, a unit of `kind`.
pub fn unit_file(kind: Kind, unit: &Unit, alphabet: Alphabet) -> String {
    header_with_unit(kind, unit, alphabet)
}

/// What `.ori` files of `kind` cost besides their lines and units, for a grouped fold to weigh: a
/// file alone, its header and markers; a file that shares, its header naming the `.orinv` at
/// `orinv` and the unit's fingerprint, and its marker; and the `.orinv`'s header and marker, once.
/// An index's count in a header isn't counted.
pub(crate) fn overheads(kind: Kind, alphabet: Alphabet, orinv: &str) -> Overheads {
    let header = |options: Vec<String>| {
        let squeeze = kind.name().to_string();
        Header { version: VERSION, squeeze, alphabet, options }.line().len() + 1
    };
    let marker = |line: &str| line.len() + 1;
    let named = escape(orinv).replace(' ', "\\u{20}");
    Overheads {
        alone: header(Vec::new()) + marker(UNIT) + marker(BODY),
        sharing: header(vec![format!("orinv={named}"), format!("unit={:08x}", 0)]) + marker(BODY),
        shared_unit: header(Vec::new()) + marker(UNIT),
    }
}

/// The header, then the unit section.
fn header_with_unit(kind: Kind, unit: &Unit, alphabet: Alphabet) -> String {
    let options =
        unit.index.iter().map(|index| format!("index={}", index.len())).collect::<Vec<_>>();
    let header = Header { version: VERSION, squeeze: kind.name().to_string(), alphabet, options };
    format!("{}\n{UNIT}\n{}", header.line(), unit.to_text())
}

/// Each line, then a newline: so the file ends in one, and an empty text is one empty line.
fn push_lines(out: &mut String, lines: &[String]) {
    for line in lines {
        out.push_str(line);
        out.push('\n');
    }
}

/// The kind of an `.ori` or an `.orinv` its header names: of `header`, if it is one's.
fn kind_in(header: &Header) -> Option<Kind> {
    (header.version == VERSION).then(|| Kind::named(&header.squeeze)).flatten()
}

/// The `.orinv` a file of lines apart names, as a path from its folder, and the fingerprint of
/// the unit in it: from the file's first line alone, which is all a search through a folder reads.
pub(crate) fn names(first: &str) -> Option<(String, u32)> {
    let header = container::header_of(first).ok()?;
    kind_in(&header)?;
    let orinv = unescape(header.value("orinv")?).ok()?;
    let print = header.value("unit")?;
    let fingerprint = u32::from_str_radix(print, 16).ok().filter(|_| print.len() == 8)?;
    Some((orinv, fingerprint))
}

/// Whether `text` is an `.ori` or an `.orinv`, by its first line.
pub fn is_ori(text: &str) -> bool {
    kind_of(text).is_some()
}

/// The kind of unit an `.ori` or an `.orinv` holds, or its lines unfold with, by its first line:
/// `None` for any other text.
pub fn kind_of(text: &str) -> Option<Kind> {
    kind_in(&container::header_of(text).ok()?)
}

/// What an `.ori` or an `.orinv` holds, or refused, by line, where it holds what no writer
/// writes.
pub fn read(text: &str) -> Result<OriFile, UnfoldError> {
    let header = container::header_of(text)?;
    let Some(kind) = kind_in(&header) else {
        return Err(UnfoldError::Header(format!(
            "format {} of the {} squeeze, where an .ori is format {VERSION} of text or table",
            header.version, header.squeeze
        )));
    };
    let alphabet = header.alphabet;
    let text = text.strip_suffix('\n').unwrap_or(text);
    let mut lines = text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).skip(1);
    let table =
        |number: usize, problem: &str| UnfoldError::Table { line: number, problem: problem.into() };
    let body = |lines: &mut dyn Iterator<Item = &str>| -> Vec<String> {
        let body: Vec<String> = lines.map(str::to_string).collect();
        match body.is_empty() {
            true => vec![String::new()],
            false => body,
        }
    };
    match (header.value("orinv"), header.value("unit")) {
        (Some(orinv), Some(print)) => {
            let orinv =
                unescape(orinv).map_err(|why| UnfoldError::Header(format!("orinv: {why}")))?;
            let fingerprint = u32::from_str_radix(print, 16).ok().filter(|_| print.len() == 8);
            let fingerprint = fingerprint.ok_or_else(|| {
                UnfoldError::Header(format!("`{print}` is no unit's fingerprint"))
            })?;
            if lines.next() != Some(BODY) {
                return Err(table(2, "the lines of a file folded with others start at once"));
            }
            Ok(OriFile::Apart { kind, alphabet, orinv, fingerprint, lines: body(&mut lines) })
        }
        (None, None) => {
            if lines.next() != Some(UNIT) {
                return Err(table(2, "a unit, where the unit should be"));
            }
            let values: usize = match header.value("index") {
                None => 0,
                Some(count) => count.parse().map_err(|_| {
                    UnfoldError::Header(format!("`index={count}` counts no values"))
                })?,
            };
            let mut unit_text = String::new();
            for at in 0..2 + values {
                let line = lines.next().ok_or_else(|| table(3 + at, "the unit is cut short"))?;
                unit_text.push_str(line);
                unit_text.push('\n');
            }
            let unit = Unit::from_text(&unit_text)?;
            match lines.next() {
                None => Ok(OriFile::Unit { kind, alphabet, unit }),
                Some(BODY) => Ok(OriFile::Whole { kind, alphabet, unit, lines: body(&mut lines) }),
                Some(_) => Err(table(5 + values, "more in the unit than its header counts")),
            }
        }
        _ => Err(UnfoldError::Header(
            "a file folded with others names both its .orinv and its unit's fingerprint".into(),
        )),
    }
}

/// The line of an `.ori` the first of its lines is on: after the header, the unit's marker, its
/// choices, its table, its index's values, and the body's marker.
fn first_line(file: &OriFile) -> usize {
    match file {
        OriFile::Whole { unit, .. } => 6 + unit.index.as_ref().map_or(0, |index| index.len()),
        OriFile::Apart { .. } => 3,
        OriFile::Unit { .. } => 0,
    }
}

/// What an `.ori` holds: its text, given the `unit` its lines unfold with when the file keeps them
/// apart from it, in an `.orinv`. Refused if it needs a unit and has none, or another; if its
/// lines are damaged, by the line in the file; or if the text would come to more than `limit`
/// bytes, before those bytes are made.
pub fn unfold(text: &str, unit: Option<&Unit>, limit: usize) -> Result<String, UnfoldError> {
    let file = read(text)?;
    let first = first_line(&file);
    let (lines, unit, alphabet) = match &file {
        OriFile::Whole { alphabet, unit, lines, .. } => (lines, unit, *alphabet),
        OriFile::Apart { alphabet, orinv, fingerprint, lines, .. } => match unit {
            None => return Err(UnfoldError::NeedsOrinv(orinv.clone())),
            Some(unit) if unit.fingerprint() == *fingerprint => (lines, unit, *alphabet),
            Some(_) => return Err(UnfoldError::WrongOrinv),
        },
        OriFile::Unit { .. } => {
            return Err(UnfoldError::Unit(
                "an .orinv holds a unit and no lines: unfold the .ori files that name it".into(),
            ));
        }
    };
    let unfolded = file.kind().unfold(lines, unit, alphabet, limit);
    unfolded.map_err(|error| in_file(error, first))
}

/// A refusal of a line, at its line in the file, the lines starting on `first`.
fn in_file(error: UnfoldError, first: usize) -> UnfoldError {
    let at = |line: usize| first + line - 1;
    match error {
        UnfoldError::Corrupt { line, problem } => UnfoldError::Corrupt { line: at(line), problem },
        UnfoldError::Alphabet { line, error } => UnfoldError::Alphabet { line: at(line), error },
        UnfoldError::TooLarge { line, limit } => UnfoldError::TooLarge { line: at(line), limit },
        error => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deadline::Deadline;
    use crate::squeeze::TableOptions;

    fn unit_and_lines(text: &str, index: bool) -> (Unit, Vec<String>) {
        let folded = parts::fold(text, Alphabet::Base64Url, index);
        (folded.unit, folded.lines)
    }

    /// `text` folded by the table squeeze: its unit and its lines.
    fn table_unit_and_lines(text: &str, index: bool) -> (Unit, Vec<String>) {
        let options = TableOptions::default();
        let (together, _) =
            table::fold_together(&[text], &options, Alphabet::Base64Url, index, Deadline::NONE)
                .unwrap();
        (together.unit, together.lines.into_iter().next().unwrap())
    }

    fn indexed() -> String {
        (0..12)
            .map(|i| format!("\u{1b}[38;2;226;57;57m█ Simulator {}\u{1b}[0m and more", i % 3))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Rows of a table, a comment and an empty line among them.
    fn rows() -> String {
        let mut rows = vec!["# id\tstudio\ttags".to_string()];
        rows.extend((0..40).map(|i| {
            format!("{}\t{}\t{}", 10 * i, ["Valve", "Bethesda", "Gearbox"][i % 3], "a,b,c")
        }));
        rows.push(String::new());
        rows.join("\n")
    }

    /// A whole `.ori` reads back as its unit and its lines, with an index and without, and
    /// unfolds alone; a table's too.
    #[test]
    fn a_whole_ori_holds_its_unit_and_unfolds_alone() {
        for (text, index) in [("⣿⣿⡇\n\n⢸⣿", false), (indexed().as_str(), true), ("", false)]
        {
            let (unit, lines) = unit_and_lines(text, index);
            assert_eq!(unit.index.is_some(), index, "{text:?}");
            let file = whole(Kind::Text, &lines, &unit, Alphabet::Base64Url);
            assert_eq!(kind_of(&file), Some(Kind::Text));
            let read = read(&file).unwrap();
            let alphabet = Alphabet::Base64Url;
            assert_eq!(read, OriFile::Whole { kind: Kind::Text, alphabet, unit, lines });
            assert_eq!(unfold(&file, None, usize::MAX).ok().as_deref(), Some(text));
        }
        for index in [false, true] {
            let (unit, lines) = table_unit_and_lines(&rows(), index);
            assert_eq!(unit.index, None, "a table's values are in its tables");
            let file = whole(Kind::Table, &lines, &unit, Alphabet::Base64Url);
            assert!(file.starts_with("=== orimoji 3 table base64url ===\n=== unit ===\n"));
            assert!(file.contains("\n # id\\tstudio\\ttags\n"), "a comment is kept readable");
            assert_eq!(kind_of(&file), Some(Kind::Table));
            assert_eq!(unfold(&file, None, usize::MAX).ok(), Some(rows()));
        }
    }

    /// An `.ori` of lines apart names its `.orinv` and its unit's fingerprint, and unfolds with
    /// that unit only; the `.orinv` holds the unit and no lines.
    #[test]
    fn lines_apart_unfold_with_their_unit_only() {
        let (unit, lines) = unit_and_lines(&indexed(), true);
        let file =
            apart(Kind::Text, &lines, "../books/my chapters.orinv", &unit, Alphabet::Base64Url);
        let first = file.lines().next().unwrap();
        assert!(first.contains("orinv=../books/my\\u{20}chapters.orinv"), "{first}");
        match read(&file).unwrap() {
            OriFile::Apart { orinv, fingerprint, .. } => {
                assert_eq!(orinv, "../books/my chapters.orinv");
                assert_eq!(fingerprint, unit.fingerprint());
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(unfold(&file, Some(&unit), usize::MAX).ok(), Some(indexed()));
        assert!(matches!(unfold(&file, None, usize::MAX), Err(UnfoldError::NeedsOrinv(_))));
        let (other, _) = unit_and_lines("something else", false);
        assert!(matches!(unfold(&file, Some(&other), usize::MAX), Err(UnfoldError::WrongOrinv)));
        let (table_unit, _) = table_unit_and_lines(&rows(), true);
        assert!(matches!(
            unfold(&file, Some(&table_unit), usize::MAX),
            Err(UnfoldError::WrongOrinv)
        ));
        let orinv = unit_file(Kind::Text, &unit, Alphabet::Base64Url);
        let alphabet = Alphabet::Base64Url;
        assert_eq!(read(&orinv).unwrap(), OriFile::Unit { kind: Kind::Text, alphabet, unit });
        assert!(matches!(unfold(&orinv, None, usize::MAX), Err(UnfoldError::Unit(_))));
    }

    /// A damaged line is refused at its line in the file, counting the header and the unit; a
    /// table's too.
    #[test]
    fn a_damaged_line_is_refused_at_its_line_in_the_file() {
        let (unit, mut lines) = unit_and_lines(&indexed(), true);
        lines[2].push('_');
        let file = whole(Kind::Text, &lines, &unit, Alphabet::Base64Url);
        let at = file.lines().position(|line| line == lines[2]).unwrap() + 1;
        match unfold(&file, None, usize::MAX) {
            Err(UnfoldError::Corrupt { line, .. }) => assert_eq!(line, at),
            other => panic!("{other:?}"),
        }
        let (unit, mut lines) = table_unit_and_lines(&rows(), true);
        lines[3].push('_');
        let file = whole(Kind::Table, &lines, &unit, Alphabet::Base64Url);
        let at = file.lines().position(|line| line == lines[3]).unwrap() + 1;
        match unfold(&file, None, usize::MAX) {
            Err(UnfoldError::Corrupt { line, .. }) => assert_eq!(line, at),
            other => panic!("{other:?}"),
        }
    }

    /// What no writer of an `.ori` writes is refused: a unit cut short, more in the unit than the
    /// header counts, the lines of a file apart not starting at once, a file naming its `.orinv`
    /// but not its unit, a fingerprint that is none, a table unit whose table was changed.
    #[test]
    fn what_no_writer_of_an_ori_writes_is_refused() {
        let (unit, lines) = unit_and_lines(&indexed(), true);
        let file = whole(Kind::Text, &lines, &unit, Alphabet::Base64Url);
        let values = unit.index.as_ref().map_or(0, |index| index.len());
        let counted = format!("index={values}");
        let cut = file.replacen(&counted, &format!("index={}", values + 1), 1);
        let more = file.replacen(&counted, &format!("index={}", values - 1), 1);
        let apart_file = apart(Kind::Text, &lines, "x.orinv", &unit, Alphabet::Base64Url);
        let unbodied = apart_file.replacen("=== body ===\n", "", 1);
        let half = apart_file.replacen(&format!(" unit={:08x}", unit.fingerprint()), "", 1);
        let bad_print =
            apart_file.replacen(&format!("unit={:08x}", unit.fingerprint()), "unit=xyz", 1);
        let (table_unit, table_lines) = table_unit_and_lines(&rows(), true);
        let mut changed = table_unit.clone();
        let last = changed.table.pop().unwrap();
        changed.table.push(if last == 'A' { 'B' } else { 'A' });
        let changed = whole(Kind::Table, &table_lines, &changed, Alphabet::Base64Url);
        for damaged in [cut, more, unbodied, half, bad_print, changed] {
            assert!(read(&damaged).is_err() || unfold(&damaged, Some(&unit), usize::MAX).is_err());
        }
    }

    /// A table's `.ori` refuses to unfold past the limit it is given, before making more.
    #[test]
    fn a_table_unfolds_within_its_limit() {
        let (unit, lines) = table_unit_and_lines(&rows(), true);
        let file = whole(Kind::Table, &lines, &unit, Alphabet::Base64Url);
        let size = rows().len();
        assert_eq!(unfold(&file, None, size).ok(), Some(rows()));
        assert!(matches!(unfold(&file, None, size - 1), Err(UnfoldError::TooLarge { .. })));
        assert!(matches!(unfold(&file, None, 10), Err(UnfoldError::TooLarge { .. })));
    }
}
