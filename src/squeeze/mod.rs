//! The squeezes: what makes data smaller before an alphabet folds it.
//!
//! A squeeze works a line at a time, so that the folded file has a line for every line of the
//! original and diffs the way it does, or on the whole file at once, which is smaller but changes
//! everywhere with any edit. [`Squeeze::by_line`] says which.

pub(crate) mod deflate;
pub(crate) mod lengths;
mod pack;
mod plain;
pub(crate) mod scan;
pub(crate) mod table;
pub(crate) mod text;
mod zstd;

pub use table::TableOptions;

use crate::alphabet::Alphabet;
use crate::bits::Bits;
use crate::container::{self, Folded, Header, Line as FileLine};
use crate::deadline::Deadline;
use crate::error::{FoldError, UnfoldError};
use crate::escape::{escape, unescape};
use crate::index::Index;
use crate::parallel;
use std::ops::Range;

/// How data is made smaller before it is folded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Squeeze {
    /// The smallest line squeeze for the input: a table read with these options (where its lines
    /// are rows), text, pack, and deflate leaning on the line above are each tried, and the
    /// smallest fold is the one kept, its index counted. It takes as long as the four folds
    /// together, but none is made twice. Folding with an earlier fold's data (see
    /// [`crate::fold_using_data_of`]), it is the squeeze that fold was made with.
    Auto(TableOptions),
    /// None: the bytes as they are, a line at a time, or as one stream.
    None { whole: bool },
    /// Each character as its place among the characters the file uses, in just the bits that
    /// many choices need. Its table changes only when a new character arrives.
    Pack,
    /// Each line spelled in a Huffman code the whole file shares, with terminal escapes and runs
    /// as single symbols.
    Text,
    /// Rows of cells, each column in a model of its own: listed values, numbers, distances,
    /// lists, or spelling.
    Table(TableOptions),
    /// Deflate over the whole file (`lean: None`), or a line at a time, each leaning on `lean`
    /// lines above it.
    Deflate { lean: Option<usize> },
    /// Zstandard over the whole file, at this level (1 to 22).
    Zstd { level: i32 },
}

impl Squeeze {
    /// The name a folded file's header calls it by; `auto` for [`Squeeze::Auto`], which no header
    /// names, since it names the squeeze chosen.
    pub fn name(&self) -> &'static str {
        match self {
            Squeeze::Auto(_) => "auto",
            Squeeze::None { .. } => "none",
            Squeeze::Pack => "pack",
            Squeeze::Text => "text",
            Squeeze::Table(_) => "table",
            Squeeze::Deflate { .. } => "deflate",
            Squeeze::Zstd { .. } => "zstd",
        }
    }

    /// Whether every line folds into a line of its own, so the folded file diffs line by line.
    pub fn by_line(&self) -> bool {
        match self {
            Squeeze::None { whole } => !whole,
            Squeeze::Auto(_) | Squeeze::Pack | Squeeze::Text | Squeeze::Table(_) => true,
            Squeeze::Deflate { lean } => lean.is_some(),
            Squeeze::Zstd { .. } => false,
        }
    }

    /// Whether it reads text, and so takes only UTF-8.
    pub fn reads_text(&self) -> bool {
        matches!(self, Squeeze::Pack | Squeeze::Text | Squeeze::Table(_))
    }

    /// Whether it has tables a later fold can use (see [`crate::fold_using_data_of`]), and so can
    /// index (see [`crate::Fold::index`]): text and table, and auto, which may choose either.
    pub fn has_tables(&self) -> bool {
        matches!(self, Squeeze::Auto(_) | Squeeze::Text | Squeeze::Table(_))
    }

    /// The squeezes a fold with it tries, in order: auto's four, or just itself.
    pub(crate) fn candidates(&self) -> Vec<Squeeze> {
        match self {
            Squeeze::Auto(table) => vec![
                Squeeze::Table(table.clone()),
                Squeeze::Text,
                Squeeze::Pack,
                Squeeze::Deflate { lean: Some(1) },
            ],
            squeeze => vec![squeeze.clone()],
        }
    }

    /// The squeeze a folded file's header names, with the options the header holds. A table
    /// reads with `table`, which its own tables override, and zstd, whose level no header keeps,
    /// is level 19.
    pub(crate) fn named_in(header: &Header, table: &TableOptions) -> Result<Squeeze, UnfoldError> {
        let whole = header.has("whole");
        Ok(match header.squeeze.as_str() {
            "none" => Squeeze::None { whole },
            "pack" => Squeeze::Pack,
            "text" => Squeeze::Text,
            "table" => Squeeze::Table(table.clone()),
            "deflate" if whole => Squeeze::Deflate { lean: None },
            "deflate" => Squeeze::Deflate {
                lean: Some(header.value("lean").and_then(|lean| lean.parse().ok()).ok_or_else(
                    || UnfoldError::Header("deflate a line at a time needs `lean=<lines>`".into()),
                )?),
            },
            "zstd" => Squeeze::Zstd { level: 19 },
            other => {
                return Err(UnfoldError::Header(format!(
                    "`{other}` is no squeeze this orimoji knows"
                )));
            }
        })
    }

    /// It, in a few words.
    pub fn describe(&self) -> String {
        match self {
            Squeeze::Auto(_) => "auto, the smallest line squeeze".to_string(),
            Squeeze::None { whole: true } => "none, whole file".to_string(),
            Squeeze::None { whole: false } => "none".to_string(),
            Squeeze::Deflate { lean: None } => "deflate, whole file".to_string(),
            Squeeze::Deflate { lean: Some(0) } => "deflate, each line alone".to_string(),
            Squeeze::Deflate { lean: Some(1) } => "deflate, leaning on the line above".to_string(),
            Squeeze::Deflate { lean: Some(lean) } => {
                format!("deflate, leaning on {lean} lines above")
            }
            Squeeze::Zstd { level } => format!("zstd {level}, whole file"),
            other => other.name().to_string(),
        }
    }
}

/// A body line before it is folded.
pub(crate) enum Line {
    Empty,
    Bits(Bits),
    Bytes(Vec<u8>),
    /// A line kept as it is, already escaped.
    Kept(String),
}

impl Line {
    /// About the bytes it holds: what lines are shared among threads by.
    fn size(&self) -> usize {
        match self {
            Line::Empty => 0,
            Line::Bits(bits) => bits.len() / 8,
            Line::Bytes(bytes) => bytes.len(),
            Line::Kept(text) => text.len(),
        }
    }

    /// It folded into `alphabet`, after a newline, onto `out`.
    fn fold_onto(&self, out: &mut String, alphabet: Alphabet) {
        out.push('\n');
        match self {
            Line::Empty => {}
            Line::Bits(bits) => out.push_str(&alphabet.fold_bits(bits)),
            Line::Bytes(bytes) => out.push_str(&alphabet.fold_bytes(bytes)),
            Line::Kept(text) => {
                out.push(' ');
                out.push_str(text);
            }
        }
    }
}

/// A body before it is folded: a line for each line, or one stream folded in line-sized pieces.
pub(crate) enum Body {
    Lines(Vec<Line>),
    Stream(Vec<u8>),
}

/// A squeeze's tables before they are written: as text already, or as the models that write them
/// once the index their values go into is known.
pub(crate) enum Tables {
    Lines(Vec<String>),
    Text(text::TextCode),
    Table(table::Table),
}

impl Tables {
    /// The values these tables write as places in an index.
    pub(crate) fn index_values(&self) -> Vec<String> {
        match self {
            Tables::Lines(_) => Vec::new(),
            Tables::Text(code) => code.symbols(),
            Tables::Table(table) => table.index_values(),
        }
    }

    /// The table lines, the values that are in `index` written as their places.
    fn lines(&self, index: Option<&Index>) -> Vec<String> {
        match self {
            Tables::Lines(lines) => lines.clone(),
            Tables::Text(code) => {
                let mut lines = vec!["=== symbols ===".to_string()];
                lines.extend(code.table(index));
                lines
            }
            Tables::Table(table) => table.header(index),
        }
    }
}

/// What a squeeze made: its header options, its tables, and the body.
pub(crate) struct Squeezed {
    pub(crate) options: Vec<String>,
    pub(crate) tables: Tables,
    pub(crate) body: Body,
}

/// An earlier fold whose tables a fold keeps, and the index it was folded with.
pub(crate) type Kept<'a> = (&'a Folded<'a>, Option<&'a Index>);

/// `input`, squeezed: with the tables of `kept` when given, and allowed to index when `index`. The
/// squeezes that can index give up past `deadline`; the others never take long enough to need to.
pub(crate) fn squeeze(
    input: &[u8],
    squeeze: &Squeeze,
    kept: Option<Kept<'_>>,
    index: bool,
    deadline: Deadline,
) -> Result<Squeezed, FoldError> {
    let text = || {
        std::str::from_utf8(input).map_err(|error| FoldError::NotText { at: error.valid_up_to() })
    };
    match squeeze {
        Squeeze::Auto(_) => {
            unreachable!("auto is resolved to one of its squeezes before squeezing")
        }
        Squeeze::None { whole } => Ok(plain::squeeze(input, *whole)),
        Squeeze::Pack => Ok(pack::squeeze(text()?)),
        Squeeze::Text => text::squeeze(text()?, kept, index, deadline),
        Squeeze::Table(options) => table::squeeze(text()?, options, kept, index, deadline),
        Squeeze::Deflate { lean } => deflate::squeeze(input, *lean),
        Squeeze::Zstd { level } => zstd::squeeze(input, *level),
    }
}

/// The folded file, with its tables deflated where that makes them smaller, unless `readable`.
/// Values its tables put in an index are written as their places in `index`, which must hold them;
/// and with `inside`, the index goes into the tables too, so that the file unfolds alone.
pub(crate) fn render(
    squeeze: &str,
    squeezed: &Squeezed,
    alphabet: Alphabet,
    wrap: usize,
    readable: bool,
    index: Option<&Index>,
    inside: bool,
) -> String {
    render_within(squeeze, squeezed, alphabet, wrap, readable, index, inside, Deadline::NONE)
        .expect("no deadline to pass")
}

/// [`render`], giving up past `deadline`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_within(
    squeeze: &str,
    squeezed: &Squeezed,
    alphabet: Alphabet,
    wrap: usize,
    readable: bool,
    index: Option<&Index>,
    inside: bool,
    deadline: Deadline,
) -> Result<String, FoldError> {
    let index = index.filter(|_| !squeezed.tables.index_values().is_empty());
    let mut options = squeezed.options.clone();
    options.extend(index.map(|index| format!("index={}", index.mark())));
    // A file that keeps its index inside it is format 2; any other, format 1, as it always was.
    let version = match (inside, index) {
        (true, Some(_)) => 2,
        _ => 1,
    };
    let header = Header { version, squeeze: squeeze.to_string(), alphabet, options };
    let mut lines = squeezed.tables.lines(index);
    if let (2, Some(index)) = (version, index) {
        lines.push(container::INDEX.to_string());
        lines.extend(index.values().iter().map(|value| index_line(value)));
    }
    let tables = match readable || lines.is_empty() {
        true => lines,
        false => {
            let packed = deflate::deflate(lines.join("\n").as_bytes(), &[])
                .expect("deflate takes any bytes");
            let mut deflated = vec![container::DEFLATED.to_string()];
            deflated.extend(stream(&packed, alphabet, wrap));
            let size = |lines: &[String]| lines.iter().map(|line| line.len() + 1).sum::<usize>();
            match size(&deflated) < size(&lines) {
                true => deflated,
                false => lines,
            }
        }
    };
    // The body goes into the file a chunk of lines at a time, each line folded alone, so the
    // chunks are folded on every core; a batch of them at a time, so that only a batch's folded
    // lines wait to join the file.
    let mut out = container::head(&header, &tables);
    match &squeezed.body {
        Body::Lines(lines) => {
            let chunks = parallel::chunks_by(lines, |line| line.size() + 1);
            let fold = |range: &std::ops::Range<usize>| {
                let mut folded = String::new();
                for (at, line) in lines[range.clone()].iter().enumerate() {
                    deadline.check_at(at)?;
                    line.fold_onto(&mut folded, alphabet);
                }
                Ok::<_, FoldError>(folded)
            };
            parallel::map_batched(&chunks, fold, |folded| {
                out.push_str(&folded?);
                Ok(())
            })?;
        }
        Body::Stream(bytes) => {
            for piece in stream(bytes, alphabet, wrap) {
                out.push('\n');
                out.push_str(&piece);
            }
        }
    }
    out.push('\n');
    deadline.check()?;
    Ok(out)
}

/// Bytes folded in pieces that each make a line about `wrap` cells wide, one piece at a time: an
/// empty line for no bytes at all.
fn stream(bytes: &[u8], alphabet: Alphabet, wrap: usize) -> impl Iterator<Item = String> + '_ {
    let chars = (wrap / alphabet.cells_per_char()).max(1);
    let piece = ((chars as f64 * alphabet.bits_per_char() / 8.0) as usize).max(1);
    let empty = bytes.is_empty().then(String::new);
    empty.into_iter().chain(bytes.chunks(piece).map(move |piece| alphabet.fold_bytes(piece)))
}

/// A value of an index kept inside a folded file, as its line in the tables: escaped, and a first
/// `=` written as its code point, so that no value reads as a section's line, `=== … ===`.
fn index_line(value: &str) -> String {
    let line = escape(value);
    match line.strip_prefix('=') {
        Some(rest) => format!("\\u{{3d}}{rest}"),
        None => line,
    }
}

/// The index `folded` needs: none if it needs none; the one inside it, in format 2; or the one
/// given, refused if it needs one and `given` isn't it.
pub(crate) fn needed(
    folded: &Folded<'_>,
    given: Option<&Index>,
) -> Result<Option<Index>, UnfoldError> {
    let Some(mark) = folded.header.value("index") else { return Ok(None) };
    let sections = container::sections(&folded.tables);
    let inside = sections.iter().find(|(name, _)| format!("=== {name} ===") == container::INDEX);
    let index = match (inside, given) {
        (Some((_, lines)), _) => {
            let values: Vec<String> = lines
                .iter()
                .map(|line| unescape(line.text))
                .collect::<Result<_, _>>()
                .map_err(UnfoldError::Index)?;
            Index::new(values)?
        }
        (None, Some(index)) => index.clone(),
        (None, None) => return Err(UnfoldError::NeedsIndex),
    };
    match index.fits(mark) {
        true => Ok(Some(index)),
        false => Err(UnfoldError::WrongIndex),
    }
}

/// What `folded` holds, given the index it needs if it keeps it beside it: refused
/// ([`UnfoldError::TooLarge`]) where it would come to more than `limit` bytes, before those bytes
/// are made.
pub(crate) fn unsqueeze(
    folded: &Folded<'_>,
    index: Option<&Index>,
    limit: usize,
) -> Result<Vec<u8>, UnfoldError> {
    let index = needed(folded, index)?;
    let index = index.as_ref();
    match folded.header.squeeze.as_str() {
        "none" => plain::unsqueeze(folded, limit),
        "pack" => pack::unsqueeze(folded, limit),
        "text" => text::unsqueeze(folded, index, limit),
        "table" => table::unsqueeze(folded, index, limit),
        "deflate" => deflate::unsqueeze(folded, limit),
        "zstd" => zstd::unsqueeze(folded, limit),
        other => Err(UnfoldError::Header(format!("`{other}` is no squeeze this orimoji knows"))),
    }
}

/// A body line's bits.
pub(crate) fn bits_of(folded: &Folded<'_>, line: &FileLine<'_>) -> Result<Bits, UnfoldError> {
    folded
        .header
        .alphabet
        .unfold_bits(line.text)
        .map_err(|error| UnfoldError::Alphabet { line: line.number, error })
}

/// A body line's bytes.
pub(crate) fn bytes_of(folded: &Folded<'_>, line: &FileLine<'_>) -> Result<Vec<u8>, UnfoldError> {
    folded
        .header
        .alphabet
        .unfold_bytes(line.text)
        .map_err(|error| UnfoldError::Alphabet { line: line.number, error })
}

/// The options a whole-file squeeze writes: that it is one, and the size of what it folded, which
/// bounds and checks the unfold.
pub(crate) fn whole(input: &[u8]) -> Vec<String> {
    vec!["whole".to_string(), format!("size={}", input.len())]
}

/// The size a whole-file squeeze says it folded.
pub(crate) fn size(folded: &Folded<'_>) -> Result<usize, UnfoldError> {
    let size = folded.header.value("size").and_then(|size| size.parse().ok());
    size.ok_or_else(|| UnfoldError::Header("a whole-file squeeze needs `size=<bytes>`".into()))
}

/// The size a whole-file squeeze says it folded, refused on the header's line where it is more
/// than `limit`: before anything is unfolded.
pub(crate) fn size_within(folded: &Folded<'_>, limit: usize) -> Result<usize, UnfoldError> {
    let size = size(folded)?;
    match size <= limit {
        true => Ok(size),
        false => Err(UnfoldError::TooLarge { line: 1, limit }),
    }
}

/// What a whole-file squeeze unfolded, if it is the size its header says.
pub(crate) fn sized(folded: &Folded<'_>, unfolded: Vec<u8>) -> Result<Vec<u8>, UnfoldError> {
    let size = size(folded)?;
    match unfolded.len() == size {
        true => Ok(unfolded),
        false => Err(corrupt(
            &folded.body[0],
            &format!("{} bytes came out, where {size} went in", unfolded.len()),
        )),
    }
}

/// The bytes of a body that is one stream in pieces: each chunk of pieces out of its alphabet on
/// every core, a batch of chunks at a time, put together in order.
pub(crate) fn stream_of(folded: &Folded<'_>) -> Result<Vec<u8>, UnfoldError> {
    let pieces = |range: &Range<usize>| {
        let mut pieces = Vec::new();
        for line in &folded.body[range.clone()] {
            pieces.extend_from_slice(&bytes_of(folded, line)?);
        }
        Ok::<_, UnfoldError>(pieces)
    };
    let mut stream = Vec::new();
    parallel::map_batched(&chunks_of(folded), pieces, |pieces| {
        stream.extend_from_slice(&pieces?);
        Ok(())
    })?;
    Ok(stream)
}

/// A body's lines cut into an unfold's chunks, by the bytes they take in the file.
pub(crate) fn chunks_of(folded: &Folded<'_>) -> Vec<Range<usize>> {
    parallel::chunks_to_unfold(&folded.body, |line| line.text.len() + 1)
}

/// A body of a line for each line, each turned back into its bytes by `unsqueeze`: refused at the
/// line that would take it past `limit` bytes. On every core, as each line unfolds on its own.
pub(crate) fn lines_of(
    folded: &Folded<'_>,
    limit: usize,
    unsqueeze: impl Fn(&FileLine<'_>, Vec<u8>) -> Result<Vec<u8>, UnfoldError> + Sync,
) -> Result<Vec<u8>, UnfoldError> {
    unfold_lines(folded, limit, |range, out: &mut Vec<u8>, limit| {
        for at in range {
            let line = &folded.body[at];
            if at > 0 {
                newline_fits(out.len(), line, limit)?;
                out.push(b'\n');
            }
            if !line.text.is_empty() {
                let bytes = unsqueeze(line, bytes_of(folded, line)?)?;
                if bytes.len() > limit - out.len() {
                    return Err(too_large(line, limit));
                }
                out.extend(bytes);
            }
        }
        Ok(())
    })
}

/// A body whose lines each unfold on their own, unfolded on every core (see
/// [`parallel::unfold_chunks`]): `unfold` is one core's way, for the body lines at some places,
/// onto the text it is given, refused where the text would pass the limit it is given.
pub(crate) fn unfold_lines<U: parallel::Unfolded>(
    folded: &Folded<'_>,
    limit: usize,
    unfold: impl Fn(Range<usize>, &mut U, usize) -> Result<(), UnfoldError> + Sync,
) -> Result<U, UnfoldError> {
    parallel::unfold_chunks(
        &folded.body,
        |line| line.text.len() + 1,
        limit,
        (),
        |chunks, _| vec![Some(()); chunks.len()],
        |range, (), out, limit| unfold(range, out, limit),
    )
}

/// Whether the newline before `line` fits after `len` bytes within `limit`: refused at `line`
/// where it doesn't.
pub(crate) fn newline_fits(
    len: usize,
    line: &FileLine<'_>,
    limit: usize,
) -> Result<(), UnfoldError> {
    match len < limit {
        true => Ok(()),
        false => Err(too_large(line, limit)),
    }
}

/// Refused at `line`: the text would come to more than `limit` bytes.
pub(crate) fn too_large(line: &FileLine<'_>, limit: usize) -> UnfoldError {
    UnfoldError::TooLarge { line: line.number, limit }
}

pub(crate) fn corrupt(line: &FileLine<'_>, problem: &str) -> UnfoldError {
    UnfoldError::Corrupt { line: line.number, problem: problem.to_string() }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bits::BitWriter;
    use crate::parallel::Taken;

    /// A text of every kind of line the squeezes tell apart: rows of a table (an id that mostly
    /// counts up and now and then down, a number or now and then a word where one would be, a
    /// value of a few, a list of tags, empty or not, and a word), comments, lines of another
    /// number of cells, empty lines, and long lines.
    pub(crate) fn every_kind_of_line(count: usize) -> String {
        let colours = ["red", "green", "blue", "amber"];
        let mut id = 5000u64;
        let mut text = String::new();
        for n in 0..count {
            match n % 37 {
                5 => text.push_str(&format!("# a comment on row {n}")),
                11 => {}
                17 => text.push_str(&format!("two\tcells {n}")),
                29 => text.push_str(&"a long line ".repeat(30 + n % 50)),
                _ => {
                    id = match n % 13 {
                        0 => id - 3,
                        _ => id + 1 + (n as u64 * 7) % 5,
                    };
                    let number = match n % 23 {
                        0 => "n/a".to_string(),
                        _ => (n as u64 * 2_654_435_761 % (1 << 32)).to_string(),
                    };
                    let tags: Vec<String> =
                        (0..n % 5).map(|k| format!("tag{}", (n * 13 + k * 7) % 31)).collect();
                    let (colour, tags) = (colours[n % 4], tags.join(","));
                    let (word, year, stars) = (n % 61, 1990 + n / 40, 1 + n * 7 % 5);
                    text.push_str(&format!(
                        "{id}\t{number}\t{colour}\t{tags}\tword{word}\t{year}\t{stars}"
                    ));
                }
            }
            text.push('\n');
        }
        text
    }

    /// The lines of a folded file's body, or of an `.ori`'s, as the file holds them.
    fn body_of(folded: &str) -> Vec<&str> {
        match crate::ori::is_ori(folded) {
            true => folded.lines().skip_while(|&line| line != "=== body ===").skip(1).collect(),
            false => container::parse(folded).unwrap().body.iter().map(|line| line.text).collect(),
        }
    }

    /// `folded` damaged a seventh, three sevenths and six sevenths of the way down its body: at
    /// the first line there with two characters that differ, a character no alphabet has put in
    /// its middle, or two of its characters swapped; or that line left out.
    fn damaged(folded: &str) -> Vec<String> {
        let lines: Vec<&str> = folded.lines().collect();
        let first = lines.len() - body_of(folded).len();
        let with = |at: usize, line: Option<String>| {
            let mut damaged: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
            match line {
                Some(line) => damaged[at] = line,
                None => drop(damaged.remove(at)),
            }
            damaged.iter().map(|line| format!("{line}\n")).collect::<String>()
        };
        let mut all = Vec::new();
        for sevenths in [1, 3, 6] {
            let from = first + (lines.len() - first) * sevenths / 7;
            let Some((at, chars, swap)) = (from..lines.len()).find_map(|at| {
                let chars: Vec<char> = lines[at].chars().collect();
                let mut places = chars.len() / 2..chars.len().saturating_sub(1);
                let swap = places.find(|&i| chars[i] != chars[i + 1]);
                swap.map(|swap| (at, chars, swap))
            }) else {
                continue;
            };
            let mut odd = chars.clone();
            odd[chars.len() / 2] = '\u{7f}';
            let mut swapped = chars;
            swapped.swap(swap, swap + 1);
            all.push(with(at, Some(odd.into_iter().collect())));
            all.push(with(at, Some(swapped.into_iter().collect())));
            all.push(with(at, None));
        }
        assert_eq!(all.len(), 9, "three damages at each of three places");
        all
    }

    /// An unfold's outcome, briefly: how many bytes it made, or why it was refused.
    fn brief(outcome: &Result<Vec<u8>, String>) -> String {
        match outcome {
            Ok(bytes) => format!("{} bytes", bytes.len()),
            Err(refused) => refused.clone(),
        }
    }

    /// Folded `how`, `text` unfolds on many threads into what one core makes of it, each chunk
    /// from the state the chunks above it leave, so that none is unfolded again; and within any
    /// limit, and damaged anywhere, it is refused at the line one core refuses, as one core
    /// refuses it.
    fn unfolds_on_many_threads_as_on_one(how: &crate::Fold, text: &str) {
        let readable = match how.readable {
            true => ", readable",
            false => "",
        };
        let way = format!("{} in {}{readable}", how.squeeze.describe(), how.alphabet);
        let folded = crate::fold(text.as_bytes(), how).unwrap().text;
        let body = body_of(&folded);
        // About 40 chunks, which on 2 to 8 threads are a few batches.
        let chunk = body.iter().map(|line| line.len() + 1).sum::<usize>() / 40;
        let (chunks, _) = parallel::as_if(2, chunk, || {
            parallel::chunks_to_unfold(&body, |line| line.len() + 1).len()
        });
        assert!(chunks >= 30, "{way}: {chunks} chunks");
        let on = |threads, folded: &str, limit| {
            let unfold = || crate::unfold_within(folded, None, limit);
            let (unfolded, taken) = parallel::as_if(threads, chunk, unfold);
            (unfolded.map_err(|error| format!("{error:?}")), taken)
        };
        let (one, taken) = on(1, &folded, usize::MAX);
        assert!(one.as_deref() == Ok(text.as_bytes()), "{way}: {}", brief(&one));
        assert_eq!(taken, Taken::default(), "{way}: one thread unfolds as one core");
        // Lines that lean on the lines above them, and whole streams, inflate in order.
        let in_order = matches!(how.squeeze, Squeeze::Deflate { lean } if lean != Some(0))
            || !how.squeeze.by_line();
        let every = match in_order {
            true => Taken::default(),
            false => Taken { at_once: chunks, again: 0 },
        };
        for threads in [2, 3, 8] {
            let (many, taken) = on(threads, &folded, usize::MAX);
            assert!(many == one, "{way} on {threads} threads: {}", brief(&many));
            assert_eq!(taken, every, "{way} on {threads} threads: each chunk taken as made");
        }
        // Limits all along the text, on the edges of its lines too.
        let size = text.len();
        let mut limits = vec![0, 1, size / 3, size - 1, size, size + 1];
        let lines = text.lines().count();
        for edge in text.match_indices('\n').map(|(at, _)| at).step_by(lines / 6) {
            limits.extend([edge.saturating_sub(1), edge, edge + 1]);
        }
        for limit in limits {
            let (one, many) = (on(1, &folded, limit).0, on(3, &folded, limit).0);
            assert!(many == one, "{way} within {limit}: {} against {}", brief(&many), brief(&one));
        }
        // Damaged, past a limit or not.
        let mut refused = 0;
        for damaged in damaged(&folded) {
            for limit in [usize::MAX, size / 2] {
                let (one, many) = (on(1, &damaged, limit).0, on(3, &damaged, limit).0);
                assert!(many == one, "{way} damaged: {} against {}", brief(&many), brief(&one));
                refused += usize::from(one.is_err());
            }
        }
        assert!(refused > 0, "{way}: damage is refused somewhere");
    }

    /// A fold `squeeze` makes in `alphabet`, allowed to index, readable where `readable` says.
    fn way(squeeze: Squeeze, alphabet: Alphabet, readable: bool) -> crate::Fold {
        crate::Fold { readable, ..crate::Fold::new(squeeze, alphabet).indexed() }
    }

    /// Squeezes whose lines unfold each on its own unfold on many threads as on one core, in
    /// alphabets of each kind: cut into slices of bits, read in blocks, and read as one number.
    #[test]
    fn lines_that_unfold_alone_unfold_on_many_threads_as_on_one() {
        let text = every_kind_of_line(1500);
        for how in [
            way(Squeeze::None { whole: false }, Alphabet::Base64Url, false),
            way(Squeeze::None { whole: false }, Alphabet::Base94, false),
            way(Squeeze::Pack, Alphabet::Base64Url, false),
            way(Squeeze::Pack, Alphabet::Z85, false),
            way(Squeeze::Deflate { lean: Some(0) }, Alphabet::Base64Url, false),
        ] {
            unfolds_on_many_threads_as_on_one(&how, &text);
        }
    }

    /// Lines that lean on the lines above them, and whole streams, unfold on many threads as on
    /// one core: their characters read on many, what they inflate to in order.
    #[test]
    fn lines_that_lean_and_streams_unfold_on_many_threads_as_on_one() {
        let text = every_kind_of_line(1500);
        let mut ways = vec![
            way(Squeeze::Deflate { lean: Some(1) }, Alphabet::Base64Url, false),
            way(Squeeze::Deflate { lean: Some(3) }, Alphabet::Z85, false),
            way(Squeeze::Deflate { lean: None }, Alphabet::Base64Url, false),
            way(Squeeze::None { whole: true }, Alphabet::Cjk, false),
        ];
        if cfg!(feature = "zstd") {
            ways.push(way(Squeeze::Zstd { level: 3 }, Alphabet::Base64Url, false));
        }
        for how in ways {
            unfolds_on_many_threads_as_on_one(&how, &text);
        }
    }

    /// The text squeeze's lines unfold on many threads as on one core, in an `.ori` and in a
    /// folded file.
    #[test]
    fn text_unfolds_on_many_threads_as_on_one() {
        let text = every_kind_of_line(1500);
        for how in [
            way(Squeeze::Text, Alphabet::Base64Url, false),
            way(Squeeze::Text, Alphabet::Base64Url, true),
            way(Squeeze::Text, Alphabet::Base94, false),
        ] {
            unfolds_on_many_threads_as_on_one(&how, &text);
        }
    }

    /// A table's rows unfold on many threads as on one core, each chunk from the numbers the rows
    /// above it leave, in an `.ori` and in a folded file.
    #[test]
    fn tables_unfold_on_many_threads_as_on_one() {
        let text = every_kind_of_line(1500);
        let table = || Squeeze::Table(TableOptions::default());
        for how in [
            way(table(), Alphabet::Base64Url, false),
            way(table(), Alphabet::Base64Url, true),
            way(table(), Alphabet::Z85, false),
            way(table(), Alphabet::Cjk, true),
        ] {
            unfolds_on_many_threads_as_on_one(&how, &text);
        }
    }

    /// A body of many chunks folds into the file on every core as it would a line at a time on
    /// one, whatever its lines hold, and gives up past its deadline.
    #[test]
    fn a_body_of_many_chunks_folds_as_on_one_core() {
        let lines: Vec<Line> = (0..40_000u64)
            .map(|n| match n % 4 {
                0 => Line::Empty,
                1 => Line::Bytes(n.to_le_bytes().repeat(5)),
                2 => {
                    let mut writer = BitWriter::new();
                    writer.write(n, 37);
                    Line::Bits(writer.finish())
                }
                _ => Line::Kept(format!("kept {n}")),
            })
            .collect();
        assert!(parallel::chunks_by(&lines, |line| line.size() + 1).len() > 2);
        let squeezed = Squeezed {
            options: Vec::new(),
            tables: Tables::Lines(Vec::new()),
            body: Body::Lines(lines),
        };
        let Body::Lines(lines) = &squeezed.body else { unreachable!() };
        for alphabet in [Alphabet::Base64Url, Alphabet::Cjk] {
            // One core's way: a line at a time, onto the file's head.
            let header =
                Header { version: 1, squeeze: "none".into(), alphabet, options: Vec::new() };
            let mut one = container::head(&header, &[]);
            for line in lines {
                one.push('\n');
                match line {
                    Line::Empty => {}
                    Line::Bits(bits) => one.push_str(&alphabet.fold_bits(bits)),
                    Line::Bytes(bytes) => one.push_str(&alphabet.fold_bytes(bytes)),
                    Line::Kept(text) => one.push_str(&format!(" {text}")),
                }
            }
            one.push('\n');
            assert!(
                render("none", &squeezed, alphabet, 100, true, None, false) == one,
                "{alphabet}"
            );
            let spent = Deadline::after(std::time::Duration::ZERO);
            let given_up =
                render_within("none", &squeezed, alphabet, 100, true, None, false, spent);
            assert!(matches!(given_up, Err(FoldError::OutOfTime)));
        }
    }
}
