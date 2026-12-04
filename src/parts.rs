//! A fold as parts, for a program that keeps them in a file format of its own: the data, and no
//! file. [`fold`] gives back a line for each line of the input, and the [`Unit`] the lines unfold
//! with: the choices the fold made, the code the lines are spelled in, and the index, when one
//! paid, always together. The caller keeps the lines and the unit where it suits, the unit as one
//! block, and gives both back to [`unfold`]. [`fold_together`] folds several texts with one unit,
//! learnt over all of them; [`fold_grouped`] folds together only those that take less so, and each
//! of the rest alone; and [`fold_using_data_of`] folds a text with a unit made before.
//!
//! ```
//! use orimoji::{Alphabet, parts};
//!
//! let drawing = "⣿⣿⣿⣿⣿⣿⡇\n⣿⣿⡇ ⢸⣿⡇\n⣿⣿⣿⣿⣿⣿⡇";
//! let folded = parts::fold(drawing, Alphabet::Base64Url, false);
//! assert_eq!(folded.lines.len(), 3, "a line for each line");
//! // The unit, kept as text wherever suits the caller, and read back:
//! let unit = parts::Unit::from_text(&folded.unit.to_text())?;
//! let back = parts::unfold(&folded.lines, &unit, Alphabet::Base64Url, 1 << 20)?;
//! assert_eq!(back, drawing);
//! # Ok::<(), orimoji::UnfoldError>(())
//! ```
//!
//! It is the text squeeze, a line still a line, with what a folded file doesn't have:
//!
//! - **A compact table.** Characters as steps from the one before, and code lengths five bits
//!   each or in a code of their own: a braille drawing's characters, all close together, cost a
//!   byte or so each.
//! - **Runs weighed.** A run of a unit whose code is short costs more than the unit written again;
//!   each run is written whichever way is shorter.
//! - **Counts in a code chosen for them.** A run's count is in Elias gamma, or with its last `k`
//!   bits written as they are, or with its length in a Huffman code of its own: whichever writes
//!   this text's counts shortest.
//!
//! Wherever the fold could write something more than one way, it weighs them and takes the
//! shortest, and the choices record each decision ([`decisions`] reads them). The choices also
//! carry a fingerprint of the table and the index, so a unit whose parts don't belong together, a
//! table or choices from another fold, or an index other than the one the lines were folded with,
//! is refused rather than read wrong; and so is a damaged line, by its number. Unfolding takes a
//! limit, and refuses a fold that would come to more, before making it.
//!
//! Neither the squeeze nor the alphabet is in the unit: the caller knows what it asked for, and
//! gives the same alphabet back to unfold.

use crate::alphabet::Alphabet;
use crate::bits::{BitReader, BitWriter, Bits};
use crate::deadline::Deadline;
use crate::error::{FoldError, UnfoldError};
use crate::escape::{escape, unescape};
use crate::graph::Graph;
use crate::index::Index;
use crate::ori::Kind;
use crate::parallel;
use crate::sharing;
use crate::squeeze::TableOptions;
use crate::squeeze::lengths::LengthsCode;
use crate::squeeze::scan::{Known, Read, Scan};
use crate::squeeze::table;
use crate::squeeze::text::{self, Misread, TableChoices, TextCode};
use std::collections::HashSet;
use std::ops::Range;

/// The parts' format, the first thing the choices say: an orimoji reads its own and every earlier
/// one, and refuses a newer one by its number. Format 2 records how the table writes its code
/// lengths and its characters' steps; format 1 wrote every table one way, the first of each.
pub const FORMAT: u64 = 2;

/// How many bits the choices give the format.
const FORMAT_BITS: u32 = 4;

/// What a fold into parts needs to unfold its lines, kept as one: the choices the fold made, the
/// code the lines are spelled in, and the index, when one paid. Any of the three lost, the lines
/// can't be read, so the three are never kept apart. (The table squeeze's unit, in its `.ori`
/// files, is laid out the same: its choices, then its tables as its table, and no index, the
/// values its columns list being in its tables; see [`crate::ori::Kind`].)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    /// The choices the fold made, and the fingerprint that ties the unit together, as one line of
    /// the alphabet.
    pub choices: String,
    /// The code the lines are spelled in, as one line of the alphabet.
    pub table: String,
    /// The index, when one paid.
    pub index: Option<Index>,
}

impl Unit {
    /// The unit as text, to keep: its choices, its table, then each value of its index, escaped,
    /// a line each.
    pub fn to_text(&self) -> String {
        let mut text = format!("{}\n{}\n", self.choices, self.table);
        for value in self.index.iter().flat_map(Index::values) {
            text.push_str(&escape(value));
            text.push('\n');
        }
        text
    }

    /// The unit [`Unit::to_text`] wrote, or refused where it is cut short or a value doesn't read.
    /// Whether its parts belong together, [`unfold`] says.
    pub fn from_text(text: &str) -> Result<Self, UnfoldError> {
        let text = text.strip_suffix('\n').unwrap_or(text);
        let mut lines = text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line));
        let bad = |why: &str| UnfoldError::Unit(why.to_string());
        let (choices, table) = match (lines.next(), lines.next()) {
            (Some(choices), Some(table)) if !choices.is_empty() && !table.is_empty() => {
                (choices, table)
            }
            _ => return Err(bad("it is cut short: a unit has its choices, then its table")),
        };
        let mut values = Vec::new();
        for line in lines {
            if line.is_empty() {
                return Err(bad("an empty line among its index's values, where none is empty"));
            }
            values.push(unescape(line).map_err(|why| bad(&format!("its index: {why}")))?);
        }
        let index = match values.is_empty() {
            true => None,
            false => Some(Index::new(values)?),
        };
        Ok(Self { choices: choices.to_string(), table: table.to_string(), index })
    }

    /// The bytes its text takes.
    pub fn size(&self) -> usize {
        self.to_text().len()
    }

    /// A fingerprint of the whole unit, FNV-1a over its text: what lines kept apart from their
    /// unit name it by, so that they are never unfolded with another.
    pub fn fingerprint(&self) -> u32 {
        fnv(self.to_text().as_bytes())
    }

    /// What the fold that made it decided.
    pub fn decisions(&self, alphabet: Alphabet) -> Result<Decisions, UnfoldError> {
        decisions(&self.choices, alphabet)
    }
}

/// FNV-1a, 32 bits.
fn fnv(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5u32, |hash, &byte| (hash ^ byte as u32).wrapping_mul(0x0100_0193))
}

/// A fold as parts: a line for each line of the input, in the alphabet (an empty line for an
/// empty one, and nothing else empty), and the unit they unfold with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parts {
    pub lines: Vec<String>,
    pub unit: Unit,
}

impl Parts {
    /// The bytes the parts take kept as text: each line with a newline, and the unit's text.
    pub fn size(&self) -> usize {
        lines_size(&self.lines) + self.unit.size()
    }
}

/// Texts folded together: each one's lines, in their order, and the one unit they all unfold
/// with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Together {
    pub lines: Vec<Vec<String>>,
    pub unit: Unit,
}

impl Together {
    /// The bytes they take kept as text: every line with a newline, and the unit's text once.
    pub fn size(&self) -> usize {
        self.lines.iter().map(|lines| lines_size(lines)).sum::<usize>() + self.unit.size()
    }
}

fn lines_size(lines: &[String]) -> usize {
    lines.iter().map(|line| line.len() + 1).sum()
}

/// `input` folded into parts, in `alphabet`. Allowed to index, it folds both with an index and
/// without, and keeps whichever parts are smaller, the index counted.
pub fn fold(input: &str, alphabet: Alphabet, index: bool) -> Parts {
    let Together { mut lines, unit } = fold_together(&[input], alphabet, index);
    Parts { lines: lines.remove(0), unit }
}

/// `inputs` folded together, with one unit: one code, and one index when one pays, learnt over
/// all of them, so that every text spells a word as every other does, and the unit is kept once.
/// Allowed to index, it folds both with an index and without, and keeps whichever is smaller in
/// all, the index counted.
pub fn fold_together<S: AsRef<str>>(inputs: &[S], alphabet: Alphabet, index: bool) -> Together {
    let inputs: Vec<&str> = inputs.iter().map(AsRef::as_ref).collect();
    let read = Read::of(&lines_of(&inputs), index, Deadline::NONE).expect("no deadline to pass");
    together_read(&inputs, &read, alphabet, index)
}

/// The lines of `inputs`, one after another, the empty ones left out: what a code is learnt from.
fn lines_of<'a>(inputs: &[&'a str]) -> Vec<&'a str> {
    inputs.iter().flat_map(|input| input.split('\n')).filter(|line| !line.is_empty()).collect()
}

/// `inputs` folded together, as [`fold_together`] folds them, from `read`, what reading their
/// lines read (see [`Read`]), their words and escapes counted if they may `index`.
fn together_read(inputs: &[&str], read: &Read<'_>, alphabet: Alphabet, index: bool) -> Together {
    // One read gives the fold without an index its units, and the fold with one the words and
    // escapes it may spell as one symbol each; with none worth it, the two folds are one.
    let known = match index {
        true => Known::worth(&read.tokens),
        false => Known::none(),
    };
    if known.is_empty() {
        return together_with(inputs, &read.scan, false, alphabet);
    }
    let strings = lines_of(inputs);
    // Neither fold needs anything of the other, so both are made at once, unless they are small.
    let bytes: usize = inputs.iter().map(|input| input.len()).sum();
    let (plain, indexed) = parallel::both_if(
        bytes >= parallel::CHUNK_BYTES,
        || together_with(inputs, &read.scan, false, alphabet),
        || {
            let scan = text::read_indexed(&strings, &known, Deadline::NONE);
            together_with(inputs, &scan.expect("no deadline to pass"), true, alphabet)
        },
    );
    match &indexed.unit.index {
        Some(_) if indexed.size() < plain.size() => indexed,
        _ => plain,
    }
}

/// What keeping texts costs besides their lines and units, for [`fold_grouped`] to weigh: a text
/// folded alone, a text that shares a unit, and the shared unit, once. Nothing, by default; a
/// file costs its header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Overheads {
    pub alone: usize,
    pub sharing: usize,
    pub shared_unit: usize,
}

/// Texts folded where each takes least: the unit each group of texts folded together shares, in
/// the order of their first texts, and each text, in their order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grouped {
    /// The unit of each group: none when every text folds alone.
    pub units: Vec<Unit>,
    pub texts: Vec<Member>,
}

/// A text of a [`Grouped`] fold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Member {
    /// Its lines, which unfold with the unit of its group, by its place in [`Grouped::units`].
    Sharing { group: usize, lines: Vec<String> },
    /// Folded alone, as [`fold`] folds it: its lines and a unit of its own.
    Alone(Parts),
}

impl Grouped {
    /// The bytes they take kept as text, each line with a newline and each unit's text once, and
    /// what `overheads` says keeping them costs besides.
    pub fn size(&self, overheads: Overheads) -> usize {
        let units: usize = self.units.iter().map(|unit| unit.size() + overheads.shared_unit).sum();
        let texts: usize = self
            .texts
            .iter()
            .map(|member| match member {
                Member::Sharing { lines, .. } => lines_size(lines) + overheads.sharing,
                Member::Alone(parts) => parts.size() + overheads.alone,
            })
            .sum();
        units + texts
    }
}

/// How many sets a group's weighing folds together at most, each a smaller one than the last.
const MOST_SETS: usize = 4;

/// `inputs` folded where each takes least: those with enough in common fold together, in as many
/// groups as there are such, each with one unit learnt over its texts, and each of the rest alone,
/// with a unit of its own, as [`fold`] folds it. Texts unlike the rest of a group pay for sharing
/// its code: their own lines are spelled in a code that suits them worse, and their symbols crowd
/// everyone else's; they save the part of their unit the rest would keep anyway.
///
/// Which texts to group is proposed by a graph first, nothing folded: each text a node holding its
/// keys, the characters its table would spell and the words its index would list, as sets of bits;
/// two texts joined where their sets, ANDed, hold at least a quarter of all the keys the two have;
/// and a group a connected component, its texts joined one to another, not each to all. Then each
/// group is weighed by folding: every text is folded alone, and the group together; what each of
/// its texts would save by leaving is estimated (the group's counts less its own are the rest's,
/// so it is weighed against the others, not against a group it is part of), those that would save
/// leave, and the rest are folded together again, while that takes less. A group is kept as
/// whichever takes least of its texts alone and every set tried, by their sizes as folded, and as
/// `overheads` says keeping each costs: no estimate decides it. The texts a group turns away are
/// grouped again among themselves, by the edges they keep: a text is offered every group it is
/// joined to, but one that weighed it and turned it away.
pub fn fold_grouped<S: AsRef<str>>(
    inputs: &[S],
    alphabet: Alphabet,
    index: bool,
    overheads: Overheads,
) -> Grouped {
    let texts: Vec<&str> = inputs.iter().map(AsRef::as_ref).collect();
    // Each text read once, all at once: for its fold alone, for the graph, and for every group it
    // is weighed in.
    let reads = Read::each(&texts, index);
    let places: Vec<usize> = (0..texts.len()).collect();
    let alone: Vec<Parts> = parallel::map(&places, |&at| {
        let Together { mut lines, unit } = together_read(&[texts[at]], &reads[at], alphabet, index);
        Parts { lines: lines.remove(0), unit }
    });
    let sizes: Vec<usize> = alone.iter().map(|parts| parts.size() + overheads.alone).collect();
    let mut members: Vec<Member> = alone.into_iter().map(Member::Alone).collect();
    let mut units = Vec::new();
    for (group, (sharing, together)) in
        groups(By::Text, &texts, &reads, alphabet, index, overheads, &sizes).into_iter().enumerate()
    {
        for (at, lines) in sharing.into_iter().zip(together.lines) {
            members[at] = Member::Sharing { group, lines };
        }
        units.push(together.unit);
    }
    Grouped { units, texts: members }
}

/// How texts fold into parts, for grouping them: by the text squeeze, or by the table squeeze,
/// reading them with these options.
#[derive(Clone, Copy, Debug)]
pub(crate) enum By<'a> {
    Text,
    Table(&'a TableOptions),
}

impl By<'_> {
    /// The kind of unit its folds have.
    pub(crate) fn kind(self) -> Kind {
        match self {
            By::Text => Kind::Text,
            By::Table(_) => Kind::Table,
        }
    }

    /// `texts` folded together, and what their unit spells as one symbol each, besides
    /// characters: the text squeeze's index, or the values a table's models list. `None` where
    /// they don't fold so, as texts with no row don't by the table squeeze. The text squeeze
    /// learns its code from `reads`, what reading each text read, added up.
    fn together(
        self,
        texts: &[&str],
        reads: &[&Read<'_>],
        alphabet: Alphabet,
        index: bool,
    ) -> Option<(Together, Vec<String>)> {
        match self {
            By::Text => {
                let together = together_read(texts, &Read::sum(reads), alphabet, index);
                let known = together.unit.index.iter().flat_map(Index::values).cloned().collect();
                Some((together, known))
            }
            By::Table(options) => {
                table::fold_together(texts, options, alphabet, index, Deadline::NONE).ok()
            }
        }
    }
}

/// The groups of `texts` that fold together `by` a squeeze, each into a unit of its own, as
/// [`fold_grouped`] groups them: each by its texts' places, with their fold together, the groups
/// in the order of their first texts. `reads` is what reading each text read (see
/// [`Read::each`]), and `alone[i]` what text `i` takes alone, everything keeping it costs
/// included, however the caller would keep it alone.
///
/// The graph of the texts proposes the groups (see [`crate::graph`]), and each is weighed by
/// folding: those of its texts that take less alone leave it, and those turned away are grouped
/// again among themselves, by the edges they keep. A text is so offered every group it is joined
/// to, but one that weighed it and turned it away.
#[allow(clippy::too_many_arguments)]
pub(crate) fn groups(
    by: By<'_>,
    texts: &[&str],
    reads: &[Read<'_>],
    alphabet: Alphabet,
    index: bool,
    overheads: Overheads,
    alone: &[usize],
) -> Vec<(Vec<usize>, Together)> {
    let graph = Graph::of(reads);
    let all: Vec<usize> = (0..texts.len()).collect();
    let mut waiting = graph.groups(&all);
    let mut found = Vec::new();
    while let Some(component) = waiting.pop() {
        let member_texts: Vec<&str> = component.iter().map(|&at| texts[at]).collect();
        let member_reads: Vec<&Read<'_>> = component.iter().map(|&at| &reads[at]).collect();
        let member_alone: Vec<usize> = component.iter().map(|&at| alone[at]).collect();
        // Where none of them takes less together than alone, each folds alone.
        let Some((sharing, together)) =
            group(by, &member_texts, &member_reads, alphabet, index, overheads, &member_alone)
        else {
            continue;
        };
        let sharing: Vec<usize> = sharing.into_iter().map(|at| component[at]).collect();
        let turned_away: Vec<usize> =
            component.iter().copied().filter(|at| !sharing.contains(at)).collect();
        waiting.extend(graph.groups(&turned_away));
        found.push((sharing, together));
    }
    found.sort_by_key(|(sharing, _)| sharing[0]);
    found
}

/// Which of `texts` fold together `by` a squeeze into one unit where that takes least, weighed by
/// folding, and their fold together; `None` where each takes least alone, in `alone[i]` bytes,
/// everything keeping it costs included. `reads` is what reading each text read.
#[allow(clippy::too_many_arguments)]
pub(crate) fn group(
    by: By<'_>,
    texts: &[&str],
    reads: &[&Read<'_>],
    alphabet: Alphabet,
    index: bool,
    overheads: Overheads,
    alone: &[usize],
) -> Option<(Vec<usize>, Together)> {
    // The fold that takes least so far: which texts share, and their fold together; every text
    // alone, to begin with.
    let mut least = alone.iter().sum::<usize>();
    let mut best: Option<(Vec<usize>, Together)> = None;
    let mut sharing: Vec<usize> = (0..texts.len()).collect();
    // The set to try if leaving all at once takes more: all but the one that saves most.
    let mut fallback: Option<Vec<usize>> = None;
    for round in 0..MOST_SETS {
        if sharing.len() < 2 {
            match fallback.take() {
                Some(next) => {
                    sharing = next;
                    continue;
                }
                None => break,
            }
        }
        let members: Vec<&str> = sharing.iter().map(|&at| texts[at]).collect();
        let member_reads: Vec<&Read<'_>> = sharing.iter().map(|&at| reads[at]).collect();
        let Some((together, known)) = by.together(&members, &member_reads, alphabet, index) else {
            break;
        };
        let apart: usize =
            (0..texts.len()).filter(|at| !sharing.contains(at)).map(|at| alone[at]).sum();
        let size =
            together.size() + overheads.shared_unit + sharing.len() * overheads.sharing + apart;
        let smaller = size < least;
        if !smaller && round > 0 {
            match fallback.take() {
                Some(next) => {
                    sharing = next;
                    continue;
                }
                None => break,
            }
        }
        let savings = {
            let known: HashSet<&str> = known.iter().map(String::as_str).collect();
            let set = sharing::Set {
                texts: members,
                known,
                table_bits: together.unit.table.chars().count() as f64 * alphabet.bits_per_char(),
                lines: together.lines.iter().map(|lines| lines_size(lines)).collect(),
            };
            let alone: Vec<usize> = sharing.iter().map(|&at| alone[at]).collect();
            sharing::savings(&set, &alone, overheads.sharing, alphabet)
        };
        if smaller {
            least = size;
            best = Some((sharing.clone(), together));
        }
        let mut leaving: Vec<(usize, f64)> = sharing
            .iter()
            .zip(savings)
            .filter(|&(_, saving)| saving > 0.0)
            .map(|(&at, saving)| (at, saving))
            .collect();
        if leaving.is_empty() {
            break;
        }
        leaving.sort_by(|a, b| b.1.total_cmp(&a.1));
        fallback = (leaving.len() > 1)
            .then(|| sharing.iter().copied().filter(|&at| at != leaving[0].0).collect());
        sharing.retain(|at| !leaving.iter().any(|(leaver, _)| leaver == at));
    }
    best
}

/// `input` folded with a `unit` made before: every line it shares with what that unit was made
/// for folds to the same line, and the unit stays as it was. What its code lacks is spelled out
/// instead, a little larger. Fold afresh now and then, to bring the unit up to date.
pub fn fold_using_data_of(
    input: &str,
    unit: &Unit,
    alphabet: Alphabet,
) -> Result<Vec<String>, FoldError> {
    let code = code_of(unit, alphabet).map_err(FoldError::Previous)?;
    Ok(spelled(&code, &[input], alphabet).remove(0))
}

/// What `lines` folded with `unit` hold, back in their text, joined by newlines. Refused if the
/// unit's choices, table and index don't belong together, if a line is damaged (by its number,
/// counting from 1), or if the text would come to more than `limit` bytes, before those bytes
/// are made. On every core, as each line is spelled on its own; what it makes and refuses is the
/// same on any number.
pub fn unfold<S: AsRef<str>>(
    lines: &[S],
    unit: &Unit,
    alphabet: Alphabet,
    limit: usize,
) -> Result<String, UnfoldError> {
    let code = code_of(unit, alphabet)?;
    let lines: Vec<&str> = lines.iter().map(AsRef::as_ref).collect();
    let unfold = |range: Range<usize>, (): &mut (), out: &mut String, limit: usize| {
        for at in range {
            let number = at + 1;
            if at > 0 {
                if out.len() >= limit {
                    return Err(UnfoldError::TooLarge { line: number, limit });
                }
                out.push('\n');
            }
            let line = lines[at];
            if line.is_empty() {
                continue;
            }
            let bits = alphabet
                .unfold_bits(line)
                .map_err(|error| UnfoldError::Alphabet { line: number, error })?;
            let mut reader = bits.reader();
            let corrupt =
                |problem: &str| UnfoldError::Corrupt { line: number, problem: problem.into() };
            match code.read_within(&mut reader, limit - out.len()) {
                Err(Misread::TooLarge) => {
                    return Err(UnfoldError::TooLarge { line: number, limit });
                }
                Err(Misread::Corrupt) => return Err(corrupt("these bits spell no line")),
                Ok(_) if !exactly(line, &bits, &reader, alphabet) => {
                    let problem = "more after the line's end than the zeros that fill it out";
                    return Err(corrupt(problem));
                }
                Ok(text) if text.is_empty() => {
                    let problem = "a line that spells nothing, where an empty line is empty";
                    return Err(corrupt(problem));
                }
                Ok(text) => out.push_str(&text),
            }
        }
        Ok(())
    };
    let starts = |chunks: &[Range<usize>], _| vec![Some(()); chunks.len()];
    parallel::unfold_chunks(&lines, |line| line.len() + 1, limit, (), starts, unfold)
}

/// Whether lines folded with these `choices` need an index to unfold.
pub fn needs_index(choices: &str, alphabet: Alphabet) -> Result<bool, UnfoldError> {
    Ok(Choices::read(choices, alphabet)?.index.is_some())
}

/// What a fold into parts decided, as its choices record it: every way it could write something
/// one of several ways, and the way it took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decisions {
    /// The parts' format.
    pub format: u64,
    /// How many low bits of a run's count are written as they are.
    pub count_low_bits: u32,
    /// Whether a run's count has its length in bits in a Huffman code of its own, rather than in
    /// unary.
    pub counts_coded: bool,
    /// How many low bits of a character's step from the one before, in the table, are written as
    /// they are.
    pub step_low_bits: u32,
    /// How the table writes its code lengths: `"fixed"`, five bits each, or `"huffman"`, in a code
    /// of their own.
    pub lengths: &'static str,
    /// How many of the index's values the lines were folded with, if they need an index.
    pub index_values: Option<u64>,
}

/// What the fold that wrote these `choices` decided.
pub fn decisions(choices: &str, alphabet: Alphabet) -> Result<Decisions, UnfoldError> {
    let choices = Choices::read(choices, alphabet)?;
    Ok(Decisions {
        format: choices.format,
        count_low_bits: choices.k,
        counts_coded: choices.coded,
        step_low_bits: choices.table.step_bits,
        lengths: choices.table.lengths.name(),
        index_values: choices.index,
    })
}

/// `inputs` folded with one code learnt over all their lines, as `scan` read them, indexing if
/// `index`.
fn together_with(inputs: &[&str], scan: &Scan<'_>, index: bool, alphabet: Alphabet) -> Together {
    let code = TextCode::learnt_for_parts(scan);
    let unit = unit_of(&code, index, alphabet, code.table_choices());
    Together { lines: spelled(&code, inputs, alphabet), unit }
}

/// The unit of `code`: its choices, its table written as `table_choices` say, and, when `index`,
/// its longer texts as its index.
fn unit_of(code: &TextCode, index: bool, alphabet: Alphabet, table_choices: TableChoices) -> Unit {
    let values = code.symbols();
    let index = (index && !values.is_empty())
        .then(|| Index::new(values).expect("a code's symbols are distinct"));
    let mut writer = BitWriter::new();
    code.write_compact(&mut writer, index.as_ref(), table_choices);
    let table = alphabet.fold_bits(&writer.finish());
    let (k, coded) = code.count_choices();
    let mark = index.as_ref().map(|index| (index.len() as u64, index.fingerprint_of(index.len())));
    let values = mark.map(|(count, _)| count);
    let choices =
        Choices { format: FORMAT, k, coded, table: table_choices, index: values, fingerprint: 0 };
    let fingerprint = choices.fingerprint(mark.map(|(_, print)| print), &table);
    Unit { choices: Choices { fingerprint, ..choices }.write(alphabet), table, index }
}

/// Each line of each of `inputs` spelled in `code`, in `alphabet`; an empty line as an empty one.
/// The lines of all of them are spelled as one list, so that many small texts share the threads
/// as one large one does.
fn spelled(code: &TextCode, inputs: &[&str], alphabet: Alphabet) -> Vec<Vec<String>> {
    let lines: Vec<Vec<&str>> = inputs.iter().map(|input| input.split('\n').collect()).collect();
    let all: Vec<&str> = lines.iter().flatten().copied().collect();
    let spelled = parallel::each_line(&all, Deadline::NONE, |line| match line.is_empty() {
        true => String::new(),
        false => {
            let mut writer = BitWriter::new();
            code.write(&mut writer, line);
            alphabet.fold_bits(&writer.finish())
        }
    });
    let mut spelled = spelled.expect("no deadline to pass").into_iter();
    lines.iter().map(|lines| spelled.by_ref().take(lines.len()).collect()).collect()
}

/// The code `unit` holds, once its choices say its table and index are the ones they were made
/// with.
fn code_of(unit: &Unit, alphabet: Alphabet) -> Result<TextCode, UnfoldError> {
    let choices = Choices::read(&unit.choices, alphabet)?;
    let print = match (choices.index, &unit.index) {
        (None, None) => None,
        (None, Some(_)) => {
            return Err(UnfoldError::Unit("an index, for lines that need none".to_string()));
        }
        (Some(_), None) => return Err(UnfoldError::NeedsIndex),
        (Some(count), Some(index)) if count <= index.len() as u64 => {
            Some(index.fingerprint_of(count as usize))
        }
        (Some(_), Some(_)) => return Err(UnfoldError::WrongIndex),
    };
    if choices.fingerprint(print, &unit.table) != choices.fingerprint {
        return Err(UnfoldError::PartsDontFit);
    }
    let table = &unit.table;
    let bits =
        alphabet.unfold_bits(table).map_err(|error| UnfoldError::CodeTable(error.to_string()))?;
    let mut reader = bits.reader();
    let index = unit.index.as_ref();
    let code = TextCode::read_compact(&mut reader, index, choices.k, choices.coded, choices.table)
        .map_err(UnfoldError::CodeTable)?;
    match exactly(table, &bits, &reader, alphabet) {
        true => Ok(code),
        false => Err(UnfoldError::CodeTable(
            "more after the code than the zeros that fill it out".to_string(),
        )),
    }
}

/// Whether `text` is exactly the bits `reader` has read of `bits` folded: what a writer wrote,
/// with nothing after it but the zeros that fill out its last character. So a part with anything
/// more, even a character of zeros, is refused as one no writer wrote.
fn exactly(text: &str, bits: &Bits, reader: &BitReader<'_>, alphabet: Alphabet) -> bool {
    alphabet.fold_bits(&bits.prefix(reader.position())) == text
}

/// What the choices say: their format, how counts are written, how the table is written, how
/// much of an index the lines need, and the fingerprint of it all and of the table.
#[derive(Clone, Copy, Debug)]
struct Choices {
    format: u64,
    /// The count's low bits written as they are.
    k: u32,
    /// Whether the count's buckets have a code of their own.
    coded: bool,
    /// How the table writes its code lengths and its characters' steps.
    table: TableChoices,
    /// How many of the index's values the lines were folded with, if they need one.
    index: Option<u64>,
    fingerprint: u32,
}

/// How many bits the choices give the low bits of a run's count.
const COUNT_BITS: u32 = 3;

/// How many bits the choices give the low bits of a character's step.
const STEP_BITS: u32 = 4;

/// How many bits the choices give the way the table writes its code lengths.
const LENGTHS_BITS: u32 = 2;

impl Choices {
    /// The bits: the format in four, `k` in three, whether counts are coded in one, the step's
    /// low bits in four, the way of writing code lengths in two, whether there is an index in one,
    /// how much of the index in Elias gamma, and the fingerprint in 32. Format 1 had neither the
    /// step's low bits nor the way of writing lengths.
    fn write(&self, alphabet: Alphabet) -> String {
        let mut writer = BitWriter::new();
        writer.write(self.format, FORMAT_BITS);
        writer.write(self.k as u64, COUNT_BITS);
        writer.bit(self.coded);
        if self.format >= 2 {
            writer.write(self.table.step_bits as u64, STEP_BITS);
            writer.write(self.table.lengths.number(), LENGTHS_BITS);
        }
        writer.bit(self.index.is_some());
        if let Some(count) = self.index {
            writer.gamma(count);
        }
        writer.write(self.fingerprint as u64, 32);
        alphabet.fold_bits(&writer.finish())
    }

    fn read(text: &str, alphabet: Alphabet) -> Result<Self, UnfoldError> {
        let bad = |why: &str| UnfoldError::Choices(why.to_string());
        let bits = alphabet.unfold_bits(text).map_err(|error| bad(&error.to_string()))?;
        let mut reader = bits.reader();
        let short = || bad("they are cut short");
        let format = match reader.read(FORMAT_BITS).ok_or_else(short)? {
            0 => return Err(bad("no format is numbered 0")),
            format if format <= FORMAT => format,
            newer => {
                let why = format!("parts format {newer}, newer than this orimoji reads ({FORMAT})");
                return Err(bad(&why));
            }
        };
        let k = reader.read(COUNT_BITS).ok_or_else(short)? as u32;
        let coded = reader.bit().ok_or_else(short)?;
        let table = match format {
            1 => TableChoices::FIRST,
            _ => {
                let step_bits = reader.read(STEP_BITS).ok_or_else(short)? as u32;
                let number = reader.read(LENGTHS_BITS).ok_or_else(short)?;
                let lengths = LengthsCode::numbered(number).ok_or_else(|| {
                    bad(&format!("code lengths written a way this orimoji doesn't know ({number})"))
                })?;
                TableChoices { lengths, step_bits }
            }
        };
        let index = match reader.bit().ok_or_else(short)? {
            true => Some(reader.gamma().ok_or_else(short)?),
            false => None,
        };
        let fingerprint = reader.read(32).ok_or_else(short)? as u32;
        match exactly(text, &bits, &reader, alphabet) {
            true => Ok(Self { format, k, coded, table, index, fingerprint }),
            false => Err(bad("more after them than the zeros that fill them out")),
        }
    }

    /// FNV-1a over what the choices say, the fingerprint of the index's values they count (if
    /// any), and the table, as written.
    fn fingerprint(&self, index: Option<u32>, table: &str) -> u32 {
        let table_said = match self.format {
            1 => String::new(),
            _ => format!("{} {} ", self.table.step_bits, self.table.lengths.number()),
        };
        let said = format!(
            "{} {} {} {table_said}{}.{:08x}\n",
            self.format,
            self.k,
            self.coded as u8,
            self.index.unwrap_or(0),
            index.unwrap_or(0)
        );
        let mut hash = 0x811c_9dc5u32;
        for &byte in said.as_bytes().iter().chain(table.as_bytes()) {
            hash = (hash ^ byte as u32).wrapping_mul(0x0100_0193);
        }
        hash
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::squeeze::text::MOST_STEP_BITS;

    fn texts() -> Vec<String> {
        let runs: String = (0..40).map(|i| format!("{}|", "x".repeat(3 + i * 37 % 400))).collect();
        vec![
            "⣿⣿⣿⣿⣿⣿⡇ ⢸⣿⣿\n⣿⣿⡇      ⢸⣿⣿⣿⣿\n\n⠀⠀⠀⠀⠀⠀⠀⠀⣿⣿".to_string(),
            "白猫骑士物语 / White Cat Knight\nעברית מימין לשמאל\n🎮👾 ███░░".to_string(),
            runs,
            (0..12)
                .map(|i| format!("\u{1b}[38;2;226;57;57m█ Simulator {i}"))
                .collect::<Vec<_>>()
                .join("\n"),
        ]
    }

    /// Every decision, forced one way and then another, writes parts that unfold to the text they
    /// folded, and choices that say so: each run count code, each way of writing code lengths, and
    /// low bits for the steps from none to the most.
    #[test]
    fn every_decision_writes_parts_that_unfold_and_choices_that_say_so() {
        for text in texts() {
            let strings: Vec<&str> = text.split('\n').filter(|line| !line.is_empty()).collect();
            for index in [false, true] {
                let learnt = TextCode::learn_for_parts(&strings, index);
                for k in 0..=crate::squeeze::text::MOST_LOW_BITS {
                    for coded in [false, true] {
                        for lengths in LengthsCode::ALL {
                            for step_bits in [0, 5, MOST_STEP_BITS] {
                                let table = TableChoices { lengths, step_bits };
                                let code = learnt.clone().with_counts(k, coded);
                                let unit = unit_of(&code, index, Alphabet::Base64Url, table);
                                let lines = spelled(&code, &[&text], Alphabet::Base64Url).remove(0);
                                let back = unfold(&lines, &unit, Alphabet::Base64Url, 1 << 24);
                                assert_eq!(
                                    back.ok().as_ref(),
                                    Some(&text),
                                    "{k} {coded} {table:?}"
                                );
                                let decided = unit.decisions(Alphabet::Base64Url).unwrap();
                                assert_eq!(
                                    decided,
                                    Decisions {
                                        format: FORMAT,
                                        count_low_bits: k,
                                        counts_coded: coded,
                                        step_low_bits: step_bits,
                                        lengths: lengths.name(),
                                        index_values: unit
                                            .index
                                            .as_ref()
                                            .map(|index| index.len() as u64),
                                    }
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// A way of writing code lengths this orimoji doesn't know is refused by its number, and
    /// format 0, which no orimoji wrote, as damage.
    #[test]
    fn choices_naming_a_way_this_orimoji_does_not_know_are_refused() {
        let choices = |format: u64, lengths: u64| {
            let mut writer = BitWriter::new();
            writer.write(format, FORMAT_BITS);
            writer.write(0, COUNT_BITS);
            writer.bit(false);
            writer.write(0, STEP_BITS);
            writer.write(lengths, LENGTHS_BITS);
            writer.bit(false);
            writer.write(0, 32);
            Alphabet::Base64Url.fold_bits(&writer.finish())
        };
        for (choices, says) in [
            (choices(2, 3), "a way this orimoji doesn't know (3)"),
            (choices(2, 2), "a way this orimoji doesn't know (2)"),
            (choices(0, 0), "no format is numbered 0"),
        ] {
            match decisions(&choices, Alphabet::Base64Url) {
                Err(UnfoldError::Choices(why)) => assert!(why.contains(says), "{why}"),
                other => panic!("{says}: {other:?}"),
            }
        }
        assert!(decisions(&choices(2, 1), Alphabet::Base64Url).is_ok(), "the ways it knows read");
    }
    /// A text joined to texts of two kinds makes them one component of the graph: one of the
    /// chapters with eight rows of the listing, joined to that chapter and to the listing's halves.
    /// The folds still find a group of each kind: the group weighed first turns the other kind
    /// away, and those turned away group again among themselves, by the edges they keep.
    #[test]
    fn a_text_joined_to_two_kinds_leaves_a_group_of_each() {
        let example = |name: &str| {
            let path = format!("{}/examples/data/{name}", env!("CARGO_MANIFEST_DIR"));
            std::fs::read_to_string(path).expect("an example")
        };
        let chapter = |n: usize| example(&format!("biblical_text_multiple/chapter_{n:02}.txt"));
        let listing = example("steam-games-excerpt.tsv");
        let rows: Vec<&str> = listing.lines().collect();
        let half = rows.len() / 2;
        let first = rows.iter().position(|row| !row.starts_with('#')).expect("a row");
        let fourth = chapter(4);
        let eight = rows[first..first + 8].iter().copied();
        let bridge: Vec<&str> = fourth.lines().chain(eight).collect();
        let mut texts: Vec<String> = (1..=4).map(chapter).collect();
        texts.push(rows[..half].join("\n") + "\n");
        texts.push(rows[half..].join("\n") + "\n");
        texts.push(bridge.join("\n") + "\n");
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let all: Vec<usize> = (0..texts.len()).collect();
        let components = Graph::of(&Read::each(&refs, true)).groups(&all);
        assert_eq!((components.len(), &components[0]), (1, &all), "one component");
        let grouped = fold_grouped(&texts, Alphabet::Base64Url, true, Overheads::default());
        let group = |at: usize| match &grouped.texts[at] {
            Member::Sharing { group, .. } => Some(*group),
            Member::Alone(_) => None,
        };
        let chapters = group(0).expect("the chapters share");
        assert!((1..4).all(|at| group(at) == Some(chapters)), "{grouped:?}");
        let listing = group(4).expect("the listing's halves share");
        assert_eq!(group(5), Some(listing));
        assert_ne!(chapters, listing, "a group of each kind");
        for (member, text) in grouped.texts.iter().zip(&texts) {
            let back = match member {
                Member::Sharing { group, lines } => {
                    unfold(lines, &grouped.units[*group], Alphabet::Base64Url, 1 << 24)
                }
                Member::Alone(parts) => {
                    unfold(&parts.lines, &parts.unit, Alphabet::Base64Url, 1 << 24)
                }
            };
            assert!(back.ok().as_ref() == Some(text), "every text comes back");
        }
    }
}
