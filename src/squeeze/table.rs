//! The table squeeze, for text in columns, like a tab-separated listing of a catalogue: a row a
//! line, and each column in a model of its own, chosen for it and shared by the whole file.
//!
//! A column's cells are coded one of a few ways, whichever costs the fewest bytes, tables included:
//!
//! - **Values,** when the fold is asked to index: the cells that repeat, as a Huffman-coded word
//!   list, the "words from a fixed list" of docs/theory.md learnt from the file. A value is listed only if
//!   it saves at least twice the space its table line takes, and a list is dropped if it takes over
//!   half the space it saves. A cell off the list is coded by the column's fallback.
//! - **Fallbacks:** `spell`, the cell spelled out in a character code the file shares; `number`,
//!   for counts and ids, as its bit length and then its bits; or `delta`, the same for how far it
//!   is from the number above it, which suits a sorted column (an edit then changes its row and the
//!   next one).
//! - **Lists:** a cell of items joined by `,` or `;` is coded an item at a time, so that tag lists
//!   share their tags.
//!
//! Every list also has `<esc>`, so that a fold can keep an older fold's tables: a value they don't
//! hold then falls back instead of rebuilding them, and every row that didn't change folds to the
//! same line it did before.
//!
//! Lines that aren't rows (comments, lines with another number of cells) are kept as they are,
//! readable, behind a space, which no alphabet has.
//!
//! Its models are its unit (see [`crate::ori`]): kept with its rows in an `.ori`, or once in an
//! `.orinv` for files folded together, learnt over all their rows. A unit is its choices and its
//! tables as one line, deflated, each value a column or the spelling lists written where it is
//! listed: kept together, a list of values apart from the tables, referred to by place, would only
//! cost more.

use super::text::{Misread, TextCode};
use super::{Body, Kept, Line, Squeezed, Tables};
use crate::alphabet::Alphabet;
use crate::bits::{BitReader, BitWriter};
use crate::container::{self, Folded, Line as FileLine, TableLine};
use crate::deadline::Deadline;
use crate::error::{FoldError, UnfoldError};
use crate::escape::{escape, unescape};
use crate::huffman::{self, Decoder, Encoder};
use crate::index::{Index, read_entry, write_entry};
use crate::parallel;
use crate::parts::{Together, Unit};
use std::collections::HashMap;
use std::ops::Range;

/// How a table squeeze reads its input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableOptions {
    /// What separates a row's cells: a tab by default.
    pub separator: char,
    /// Lines starting with this are kept as they are instead of folded, as a table's comments
    /// are: `#` by default.
    pub keep: Option<String>,
}

impl Default for TableOptions {
    fn default() -> Self {
        Self { separator: '\t', keep: Some("#".to_string()) }
    }
}

/// Number codes: bit lengths 0 to 64, then [`SPELL`].
const CLASSES: usize = 66;
/// The number code for "not a number here: spelled".
const SPELL: usize = 65;
/// What a body bit costs in bytes, the alphabet not yet known: a base64 character holds 6.
const BYTES_PER_BIT: f64 = 1.0 / 6.0;
/// What a spelled character is guessed to cost, before the spelling is learnt: a whole number of
/// bits, so that a column's guesses add up the same in any order.
const SPELL_BITS: u64 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Spell,
    Number,
    Delta,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Spell => "spell",
            Kind::Number => "number",
            Kind::Delta => "delta",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    Esc,
    End,
    Value(String),
}

#[derive(Debug)]
struct Values {
    entries: Vec<Entry>,
    index: HashMap<String, usize>,
    encoder: Encoder,
    decoder: Decoder,
    esc: usize,
    end: Option<usize>,
}

impl Values {
    fn new(entries: Vec<Entry>, lengths: Vec<u32>) -> Option<Self> {
        let decoder = Decoder::new(&lengths)?;
        let encoder = Encoder::new(lengths)?;
        let esc = entries.iter().position(|entry| *entry == Entry::Esc)?;
        let end = entries.iter().position(|entry| *entry == Entry::End);
        let index = entries
            .iter()
            .enumerate()
            .filter_map(|(at, entry)| match entry {
                Entry::Value(value) => Some((value.clone(), at)),
                _ => None,
            })
            .collect();
        Some(Self { entries, index, encoder, decoder, esc, end })
    }
}

#[derive(Debug)]
struct Numbers {
    encoder: Encoder,
    decoder: Decoder,
}

enum Class {
    Number(u64),
    Spell,
}

impl Numbers {
    fn new(lengths: Vec<u32>) -> Option<Self> {
        (lengths.len() == CLASSES).then_some(())?;
        Some(Self { decoder: Decoder::new(&lengths)?, encoder: Encoder::new(lengths)? })
    }

    fn write(&self, writer: &mut BitWriter, number: u64) {
        let class = bit_length(number);
        self.encoder.write(writer, class);
        if class >= 2 {
            writer.write(number, class as u32 - 1);
        }
    }

    fn read(&self, reader: &mut BitReader<'_>) -> Option<Class> {
        Some(match self.decoder.read(reader)? {
            SPELL => Class::Spell,
            0 => Class::Number(0),
            class => Class::Number((1 << (class - 1)) | reader.read(class as u32 - 1)?),
        })
    }
}

#[derive(Debug)]
struct Column {
    list: Option<char>,
    values: Option<Values>,
    kind: Kind,
    numbers: Option<Numbers>,
}

/// What reading a unit found: a value, or a list's end.
enum Read {
    Unit(String),
    End,
}

/// A unit as its bits code it, before a distance is taken from the number before it.
enum Coded<'a> {
    /// A value its column lists.
    Listed(&'a str),
    /// Spelled out.
    Spelled(String),
    /// A number.
    Number(u64),
    /// A number's distance from the number before it, as [`zigzag`] folds it.
    Distance(u64),
    /// A list's end.
    End,
}

/// What the rows of a chunk leave as the number a column carries down to the row below, told
/// without the number above them: the last number they set, or the number above if they set
/// none, moved by the distances read since.
#[derive(Clone, Copy, Default)]
struct Carry {
    set: Option<u64>,
    moved: i128,
}

impl Carry {
    /// A unit read, which sets the number where it is one.
    fn track(&mut self, unit: &str) {
        if let Some(number) = number(unit) {
            *self = Carry { set: Some(number), moved: 0 };
        }
    }

    /// A distance read, as [`zigzag`] `folded` it; `None` where the moves come to more than it can
    /// hold, as no number could.
    fn moved_by(&mut self, folded: u64) -> Option<()> {
        self.moved = self.moved.checked_add(distance(folded))?;
        Some(())
    }

    /// The number below the rows, from `above` them: `None` where it is no number, as no row
    /// would leave.
    fn below(self, above: u64) -> Option<u64> {
        u64::try_from(i128::from(self.set.unwrap_or(above)) + self.moved).ok()
    }
}

impl Column {
    fn write_cell(&self, writer: &mut BitWriter, cell: &str, above: &mut u64, spell: &TextCode) {
        match self.list {
            None => self.write_unit(writer, cell, above, spell),
            Some(separator) => {
                let mut before = 0;
                for item in units(cell, Some(separator)) {
                    self.write_unit(writer, item, &mut before, spell);
                }
                let values = self.values.as_ref().expect("a list has values");
                values.encoder.write(writer, values.end.expect("a list's values have <end>"));
            }
        }
    }

    fn write_unit(&self, writer: &mut BitWriter, unit: &str, before: &mut u64, spell: &TextCode) {
        if let Some(values) = &self.values {
            if let Some(&entry) = values.index.get(unit) {
                values.encoder.write(writer, entry);
                track(unit, before);
                return;
            }
            values.encoder.write(writer, values.esc);
        }
        match &self.numbers {
            None => spell.write(writer, unit),
            Some(numbers) => match numeric(unit, self.kind, *before) {
                Some(number) => numbers.write(writer, number),
                None => {
                    numbers.encoder.write(writer, SPELL);
                    spell.write(writer, unit);
                }
            },
        }
        track(unit, before);
    }

    /// What [`Column::write_cell`] wrote, refused where the bits spell no cell, or where it would
    /// come to more than `room` bytes, before those bytes are made.
    fn read_cell(
        &self,
        reader: &mut BitReader<'_>,
        above: &mut u64,
        spell: &TextCode,
        room: usize,
    ) -> Result<String, Misread> {
        let Some(separator) = self.list else {
            return match self.read_unit(reader, above, spell, room)? {
                Read::Unit(unit) => Ok(unit),
                Read::End => Err(Misread::Corrupt),
            };
        };
        let (mut cell, mut before, mut first) = (String::new(), 0, true);
        loop {
            // Every item but the first comes after a separator.
            let joint = if first { 0 } else { separator.len_utf8() };
            match self.read_unit(
                reader,
                &mut before,
                spell,
                room.saturating_sub(cell.len() + joint),
            )? {
                Read::End => return Ok(cell),
                Read::Unit(item) if cell.len() + joint + item.len() > room => {
                    return Err(Misread::TooLarge);
                }
                Read::Unit(item) => {
                    if !first {
                        cell.push(separator);
                    }
                    cell.push_str(&item);
                    first = false;
                }
            }
        }
    }

    fn read_unit(
        &self,
        reader: &mut BitReader<'_>,
        before: &mut u64,
        spell: &TextCode,
        room: usize,
    ) -> Result<Read, Misread> {
        let unit = match self.read_coded(reader, spell, room)? {
            Coded::End => return Ok(Read::End),
            Coded::Listed(value) => {
                track(value, before);
                return Ok(Read::Unit(value.to_string()));
            }
            Coded::Spelled(text) => text,
            Coded::Number(number) => number.to_string(),
            Coded::Distance(distance) => {
                unzigzag(distance, *before).ok_or(Misread::Corrupt)?.to_string()
            }
        };
        if unit.len() > room {
            return Err(Misread::TooLarge);
        }
        track(&unit, before);
        Ok(Read::Unit(unit))
    }

    /// A unit as its bits code it, read without the number before it (which [`Column::read_unit`]
    /// then takes a distance from): refused where the bits don't read, or where a value or a
    /// spelling would come to more than `room` bytes.
    // Always made a part of `read_unit` (and of `Table::carry_row`): as a call of its own, which
    // two callers made it, every row unfolded 2 to 5% slower on one core.
    #[inline(always)]
    fn read_coded<'a>(
        &'a self,
        reader: &mut BitReader<'_>,
        spell: &TextCode,
        room: usize,
    ) -> Result<Coded<'a>, Misread> {
        if let Some(values) = &self.values {
            match &values.entries[values.decoder.read(reader).ok_or(Misread::Corrupt)?] {
                Entry::Value(value) if value.len() > room => return Err(Misread::TooLarge),
                Entry::Value(value) => return Ok(Coded::Listed(value)),
                Entry::End => return Ok(Coded::End),
                Entry::Esc => {}
            }
        }
        Ok(match &self.numbers {
            None => Coded::Spelled(spell.read_within(reader, room)?),
            Some(numbers) => match numbers.read(reader).ok_or(Misread::Corrupt)? {
                Class::Spell => Coded::Spelled(spell.read_within(reader, room)?),
                Class::Number(number) if self.kind == Kind::Delta => Coded::Distance(number),
                Class::Number(number) => Coded::Number(number),
            },
        })
    }

    /// The units of `cell` this column spells out, as [`Column::write_cell`] would.
    fn spelled<'a>(&self, cell: &'a str, above: &mut u64, out: &mut Vec<&'a str>) {
        let mut own = 0;
        let before = match self.list {
            Some(_) => &mut own,
            None => above,
        };
        for unit in units(cell, self.list) {
            let listed = self.values.as_ref().is_some_and(|values| values.index.contains_key(unit));
            if !listed && (self.numbers.is_none() || numeric(unit, self.kind, *before).is_none()) {
                out.push(unit);
            }
            track(unit, before);
        }
    }

    fn describe(&self) -> String {
        let mut words = Vec::new();
        if let Some(separator) = self.list {
            words.extend(["list".to_string(), escape(&separator.to_string())]);
        }
        if self.values.is_some() {
            words.push("values".to_string());
        }
        words.push(self.kind.name().to_string());
        words.join("\t")
    }
}

/// The number a unit is, as a column of `kind` writes it: itself, or its distance from `before`.
fn numeric(unit: &str, kind: Kind, before: u64) -> Option<u64> {
    let number = number(unit)?;
    match kind {
        Kind::Delta => zigzag(number, before),
        _ => Some(number),
    }
}

/// `text` as a number, if it is one spelled the one way numbers are: digits, no leading zero.
fn number(text: &str) -> Option<u64> {
    let digits = text.as_bytes();
    let canonical = !digits.is_empty()
        && digits.len() <= 20
        && digits.iter().all(u8::is_ascii_digit)
        && (digits.len() == 1 || digits[0] != b'0');
    canonical.then(|| text.parse().ok()).flatten()
}

fn track(unit: &str, before: &mut u64) {
    if let Some(number) = number(unit) {
        *before = number;
    }
}

/// How far `number` is from `before`, folded so small distances either way are small numbers.
fn zigzag(number: u64, before: u64) -> Option<u64> {
    let distance = number as i128 - before as i128;
    u64::try_from(match distance >= 0 {
        true => distance * 2,
        false => -distance * 2 - 1,
    })
    .ok()
}

fn unzigzag(folded: u64, before: u64) -> Option<u64> {
    u64::try_from(before as i128 + distance(folded)).ok()
}

/// The distance [`zigzag`] folded.
fn distance(folded: u64) -> i128 {
    match folded % 2 {
        0 => (folded / 2) as i128,
        _ => -((folded / 2) as i128) - 1,
    }
}

fn bit_length(number: u64) -> usize {
    (64 - number.leading_zeros()) as usize
}

/// A cell's units: the cell itself, or its items, none for an empty cell.
fn units(cell: &str, list: Option<char>) -> impl Iterator<Item = &str> {
    let (whole, items) = match list {
        None => (Some(cell), None),
        Some(_) if cell.is_empty() => (None, None),
        Some(separator) => (None, Some(cell.split(separator))),
    };
    whole.into_iter().chain(items.into_iter().flatten())
}

/// A column model, chosen and counted, before it is built.
struct Plan {
    list: Option<char>,
    kind: Kind,
    dictionary: Vec<(String, u64)>,
    misses: u64,
    ends: u64,
    classes: [u64; CLASSES],
}

/// A plan and its cost in bytes: the body and the tables, but for its list of values; then that
/// list on its own.
struct Costed {
    plan: Plan,
    body: f64,
    list: f64,
}

impl Costed {
    fn total(&self) -> f64 {
        self.body + self.list
    }
}

/// The cheapest model for these cells, in row order. With `index`, a model may list the column's
/// common values, as long as the list takes at most half the space it saves.
#[cfg(test)]
fn plan(cells: &[&str], index: bool) -> Plan {
    plan_within(&[cells], index, Deadline::NONE).expect("no deadline to pass")
}

/// [`plan`], for a column's cells read in parts (one after the other, in row order, as a table is
/// read a chunk of rows at a time), giving up past `deadline`.
fn plan_within(cells: &[&[&str]], index: bool, deadline: Deadline) -> Result<Plan, FoldError> {
    let mut weighed = Vec::new();
    for list in lists(cells) {
        weighed.extend(weigh(cells, list, index, deadline)?);
    }
    Ok(cheapest(weighed))
}

/// The ways a column's cells may be split: whole, and into items by each of `,` and `;` that any
/// cell holds.
fn lists(cells: &[&[&str]]) -> Vec<Option<char>> {
    let holds = |s| cells.iter().flat_map(|part| part.iter()).any(|cell| cell.contains(s));
    let mut lists = vec![None];
    lists.extend([',', ';'].into_iter().filter(|&s| holds(s)).map(Some));
    lists
}

/// The models worth weighing for `cells` split by `list`, each with its cost, in the order they
/// are weighed: by kind, a model that lists the column's common values before the one that
/// doesn't, where it may `index` and the list takes at most half the space it saves. Given up past
/// `deadline`.
fn weigh(
    cells: &[&[&str]],
    list: Option<char>,
    index: bool,
    deadline: Deadline,
) -> Result<Vec<Costed>, FoldError> {
    let units = Units::of(cells, list);
    let (total, numbers) = (units.total(), units.numbers());
    let kinds = match total > 0 && numbers * 2 >= total {
        true => &[Kind::Spell, Kind::Number, Kind::Delta][..],
        false => &[Kind::Spell][..],
    };
    let mut weighed = Vec::new();
    for &kind in kinds {
        deadline.check()?;
        let plain = units.evaluate(kind, &[]);
        if index {
            let dictionary = units.listable(kind);
            if !dictionary.is_empty() {
                let listed = units.evaluate(kind, &dictionary);
                if listed.list <= (plain.body - listed.body) / 2.0 {
                    weighed.push(listed);
                }
            }
        }
        weighed.push(plain);
    }
    Ok(weighed)
}

/// The cheapest of the models weighed, the first of those that cost the same.
fn cheapest(weighed: impl IntoIterator<Item = Costed>) -> Plan {
    let mut best: Option<Costed> = None;
    for costed in weighed {
        if best.as_ref().is_none_or(|least| costed.total() < least.total()) {
            best = Some(costed);
        }
    }
    best.expect("there is always the plain model").plan
}

/// A column's cells read as units once, as a model that splits them into `list`'s items (or not)
/// reads them, for every model of them to be weighed without reading the text again: each distinct
/// unit, with how often it comes, the number it is, and how many characters spelling it takes (an
/// end included); and every unit in order, by its distinct unit's place, with where each cell's
/// units begin. Weighing a model is then adding up arrays; only coding by distance needs the
/// order, and the rest add up each distinct unit once, times how often it comes.
struct Units<'a> {
    list: Option<char>,
    texts: Vec<&'a str>,
    counts: Vec<u64>,
    numbers: Vec<Option<u64>>,
    spelled: Vec<u64>,
    order: Vec<u32>,
    cells: Vec<u32>,
}

impl<'a> Units<'a> {
    /// The units of `cells`, read in parts one after the other, split by `list`.
    fn of(cells: &[&[&'a str]], list: Option<char>) -> Self {
        let mut places: HashMap<&'a str, u32> = HashMap::new();
        let (mut texts, mut counts) = (Vec::new(), Vec::new());
        let rows = cells.iter().map(|part| part.len()).sum::<usize>();
        let mut order = Vec::with_capacity(rows);
        let mut starts = Vec::with_capacity(rows + 1);
        for &cell in cells.iter().flat_map(|part| part.iter()) {
            starts.push(order.len() as u32);
            for unit in units(cell, list) {
                let place = *places.entry(unit).or_insert_with(|| {
                    texts.push(unit);
                    counts.push(0);
                    texts.len() as u32 - 1
                });
                counts[place as usize] += 1;
                order.push(place);
            }
        }
        starts.push(order.len() as u32);
        let numbers = texts.iter().map(|text| number(text)).collect();
        let spelled = texts.iter().map(|text| text.chars().count() as u64 + 1).collect();
        Self { list, texts, counts, numbers, spelled, order, cells: starts }
    }

    /// How many units the cells have.
    fn total(&self) -> u64 {
        self.order.len() as u64
    }

    /// How many of them are numbers.
    fn numbers(&self) -> u64 {
        let numbers = self.counts.iter().zip(&self.numbers).filter(|(_, number)| number.is_some());
        numbers.map(|(&count, _)| count).sum()
    }

    /// The units worth listing for a model of `kind`: those that save at least twice the space
    /// their table line takes, by their places, in their text's order.
    fn listable(&self, kind: Kind) -> Vec<u32> {
        let total = self.total();
        let mut listable: Vec<u32> = (0..self.texts.len() as u32)
            .filter(|&place| {
                let (text, count) = (self.texts[place as usize], self.counts[place as usize]);
                count >= 2 && worth_listing(text, count, total, kind)
            })
            .collect();
        listable.sort_unstable_by_key(|&place| self.texts[place as usize]);
        listable
    }

    /// What a model of `kind` would cost the cells, listing the units at the places `dictionary`
    /// holds.
    fn evaluate(&self, kind: Kind, dictionary: &[u32]) -> Costed {
        let mut listed = vec![false; self.texts.len()];
        for &place in dictionary {
            listed[place as usize] = true;
        }
        // Units missed by the list, characters spelled (each unit's end counted as one), and bits
        // of numbers past their lengths: whole numbers, added up the same in any order.
        let (mut misses, mut spelled, mut numbered) = (0u64, 0u64, 0u64);
        let mut classes = [0u64; CLASSES];
        let mut add = |place: usize, number: Option<u64>, many: u64| {
            misses += many;
            match (kind, number) {
                (Kind::Spell, _) => spelled += many * self.spelled[place],
                (_, Some(number)) => {
                    classes[bit_length(number)] += many;
                    numbered += many * bit_length(number).saturating_sub(1) as u64;
                }
                (_, None) => {
                    classes[SPELL] += many;
                    spelled += many * self.spelled[place];
                }
            }
        };
        match kind {
            // Each unit as far from the number before it: the column's cells in order.
            Kind::Delta => {
                let mut above = 0u64;
                for cell in self.cells.windows(2) {
                    let mut own = 0u64;
                    let before = match self.list {
                        Some(_) => &mut own,
                        None => &mut above,
                    };
                    for &place in &self.order[cell[0] as usize..cell[1] as usize] {
                        let place = place as usize;
                        let number = self.numbers[place];
                        if !listed[place] {
                            add(place, number.and_then(|number| zigzag(number, *before)), 1);
                        }
                        if let Some(number) = number {
                            *before = number;
                        }
                    }
                }
            }
            // Each unit as itself, wherever it is: each distinct one once, as often as it comes.
            _ => {
                for place in (0..self.texts.len()).filter(|&place| !listed[place]) {
                    add(place, self.numbers[place], self.counts[place]);
                }
            }
        }
        let mut bits = (spelled * SPELL_BITS + numbered) as f64;
        let list = self.list;
        let ends = if list.is_some() { self.cells.len() as u64 - 1 } else { 0 };
        if list.is_some() || !dictionary.is_empty() {
            let mut weights = vec![misses + 1];
            weights.extend(list.map(|_| ends.max(1)));
            weights.extend(dictionary.iter().map(|&place| self.counts[place as usize]));
            bits += coded_bits(&weights);
        }
        if kind != Kind::Spell {
            bits += coded_bits(&classes.map(|count| count + 1));
        }
        let entries: f64 =
            dictionary.iter().map(|&place| entry_bytes(self.texts[place as usize])).sum();
        let tables = if kind == Kind::Spell { 0.0 } else { 200.0 } + 30.0;
        let dictionary = dictionary
            .iter()
            .map(|&place| (self.texts[place as usize].to_string(), self.counts[place as usize]))
            .collect();
        let plan = Plan { list, kind, dictionary, misses, ends, classes };
        Costed { plan, body: bits * BYTES_PER_BIT + tables, list: entries }
    }
}

/// The bytes a value's table line takes: its code length, a tab, the value, a newline.
fn entry_bytes(unit: &str) -> f64 {
    escape(unit).len() as f64 + 4.0
}

/// Whether listing `unit` saves at least twice the space its table line takes.
fn worth_listing(unit: &str, count: u64, total: u64, kind: Kind) -> bool {
    let fallback = match (kind, number(unit)) {
        (Kind::Spell, _) | (_, None) => spell_bits(unit),
        (_, Some(number)) => 4.0 + bit_length(number).saturating_sub(1) as f64,
    };
    let listed = (total as f64 / count as f64).log2() + 1.0;
    count as f64 * (fallback - listed) * BYTES_PER_BIT >= 2.0 * entry_bytes(unit)
}

fn spell_bits(unit: &str) -> f64 {
    ((unit.chars().count() + 1) as u64 * SPELL_BITS) as f64
}

/// The bits a Huffman code for these counts spends on them.
fn coded_bits(counts: &[u64]) -> f64 {
    let lengths = huffman::lengths(counts);
    counts.iter().zip(&lengths).map(|(&count, &length)| count as f64 * length as f64).sum()
}

fn build(plan: Plan) -> Column {
    let values = (plan.list.is_some() || !plan.dictionary.is_empty()).then(|| {
        let mut entries = vec![Entry::Esc];
        let mut weights = vec![plan.misses + 1];
        if plan.list.is_some() {
            entries.push(Entry::End);
            weights.push(plan.ends.max(1));
        }
        for (value, count) in plan.dictionary {
            entries.push(Entry::Value(value));
            weights.push(count);
        }
        Values::new(entries, huffman::lengths(&weights))
            .expect("Huffman lengths make a prefix code")
    });
    let numbers = (plan.kind != Kind::Spell).then(|| {
        Numbers::new(huffman::lengths(&plan.classes.map(|count| count + 1))).expect("a prefix code")
    });
    Column { list: plan.list, values, kind: plan.kind, numbers }
}

/// A table's models: how its rows split, how each column is coded, and the spelling they share.
#[derive(Debug)]
pub(crate) struct Table {
    separator: char,
    keep: Option<String>,
    columns: Vec<Column>,
    spell: TextCode,
}

impl Table {
    /// How its rows split: its separator, and the start of the lines it keeps as they are.
    fn options(&self) -> TableOptions {
        TableOptions { separator: self.separator, keep: self.keep.clone() }
    }

    /// The cells of `line`, if it is a row.
    fn row<'a>(&self, line: &'a str) -> Option<Vec<&'a str>> {
        row(line, self.separator, self.keep.as_deref(), self.columns.len())
    }

    /// The models that code `lines` in the fewest bytes, reading them with `options`, its columns
    /// listing values where they may `index`. Given up past `deadline`.
    ///
    /// Each column's model is chosen from its own cells alone, so all are chosen at once; and the
    /// lines are read a chunk at a time, each chunk on whichever thread is free.
    fn learn(
        lines: &[&str],
        options: &TableOptions,
        index: bool,
        deadline: Deadline,
    ) -> Result<Self, FoldError> {
        let (separator, keep) = (options.separator, options.keep.as_deref());
        let chunks = parallel::chunks(lines);
        // A table is as wide as most of its lines, by how many cells they split into.
        let widths = parallel::map(&chunks, |range| {
            let mut widths: HashMap<usize, usize> = HashMap::new();
            let lines = lines[range.clone()].iter();
            for line in
                lines.filter(|line| !line.is_empty() && !keep.is_some_and(|k| line.starts_with(k)))
            {
                *widths.entry(line.split(separator).count()).or_default() += 1;
            }
            widths
        });
        let mut all: HashMap<usize, usize> = HashMap::new();
        for (width, rows) in widths.into_iter().flatten() {
            *all.entry(width).or_default() += rows;
        }
        let width = all
            .into_iter()
            .max_by_key(|&(width, rows)| (rows, width))
            .ok_or(FoldError::NotATable)?
            .0;
        // The rows' cells, a chunk of lines at a time, and each chunk's a column at a time: the
        // cells a column's model is chosen from lie side by side, read where they are.
        let read = parallel::map(&chunks, |range| {
            let mut cells: Vec<Vec<&str>> = vec![Vec::new(); width];
            let lines = lines[range.clone()].iter();
            for row in lines.filter_map(|line| row(line, separator, keep, width)) {
                for (column, cell) in cells.iter_mut().zip(row) {
                    column.push(cell);
                }
            }
            cells
        });
        // Columns are weighed each on its own thread, where the table is large enough to be read
        // in more than one chunk.
        let places: Vec<usize> = (0..width).collect();
        let columns = parallel::map_if(chunks.len() > 1, &places, |&at| {
            let cells: Vec<&[&str]> = read.iter().map(|chunk| &chunk[at][..]).collect();
            plan_within(&cells, index, deadline).map(build)
        });
        let columns: Vec<Column> = columns.into_iter().collect::<Result<_, _>>()?;
        // What the columns spell out, in the rows' order, each chunk from the numbers above it.
        let lasts = parallel::map(&read, |cells| {
            columns.iter().zip(cells).map(|(column, cells)| last(column, cells.iter())).collect()
        });
        let chunks: Vec<(&Vec<Vec<&str>>, Vec<u64>)> =
            read.iter().zip(starts(lasts, width)).collect();
        let spelled = parallel::map(&chunks, |(cells, start)| {
            let (mut above, mut spelled) = (start.clone(), Vec::new());
            for row in 0..cells[0].len() {
                for (at, column) in cells.iter().enumerate() {
                    columns[at].spelled(column[row], &mut above[at], &mut spelled);
                }
            }
            spelled
        });
        // The chunks' units joined, each chunk freed as it is added, for the spelling to be
        // learnt from them where they lie.
        let mut units = Vec::with_capacity(spelled.iter().map(Vec::len).sum());
        for chunk in spelled {
            units.extend(chunk);
        }
        let spell = TextCode::learn_within(units, index, deadline)?;
        Ok(Self { separator, keep: options.keep.clone(), columns, spell })
    }

    /// Each of `lines` coded, a row as its bits, and made into what `out` makes of it: a chunk of
    /// lines at a time, each from the numbers the rows above it leave. Given up past `deadline`.
    fn encode<R: Send>(
        &self,
        lines: &[&str],
        deadline: Deadline,
        out: impl Fn(Line) -> R + Sync,
    ) -> Result<Vec<R>, FoldError> {
        let chunks = parallel::chunks(lines);
        let lasts = parallel::map(&chunks, |range| {
            let rows: Vec<Vec<&str>> =
                lines[range.clone()].iter().filter_map(|line| self.row(line)).collect();
            let columns = self.columns.iter().enumerate();
            columns.map(|(at, column)| last(column, rows.iter().map(|row| &row[at]))).collect()
        });
        let chunks: Vec<(Range<usize>, Vec<u64>)> =
            chunks.into_iter().zip(starts(lasts, self.columns.len())).collect();
        let coded = parallel::map(&chunks, |(range, start)| {
            let mut above = start.clone();
            let mut coded = Vec::with_capacity(range.len());
            for (at, line) in lines[range.clone()].iter().enumerate() {
                deadline.check_at(at)?;
                coded.push(out(self.encode_line(line, &mut above)));
            }
            Ok(coded)
        });
        let mut body = Vec::with_capacity(lines.len());
        for chunk in coded {
            body.extend(chunk?);
        }
        Ok(body)
    }

    /// `line` coded, a row as its bits from the numbers `above` it, which it leaves for the next.
    fn encode_line(&self, line: &str, above: &mut [u64]) -> Line {
        if line.is_empty() {
            return Line::Empty;
        }
        let Some(cells) = self.row(line) else {
            return Line::Kept(escape(line));
        };
        let mut writer = BitWriter::new();
        for (column, cell) in cells.iter().enumerate() {
            self.columns[column].write_cell(&mut writer, cell, &mut above[column], &self.spell);
        }
        Line::Bits(writer.finish())
    }

    /// The values its lists and spelling put in an index.
    pub(crate) fn index_values(&self) -> Vec<String> {
        let listed = self.columns.iter().filter_map(|column| column.values.as_ref());
        let mut values: Vec<String> = listed
            .flat_map(|values| values.entries.iter())
            .filter_map(|entry| match entry {
                Entry::Value(value) => Some(value.clone()),
                _ => None,
            })
            .collect();
        values.extend(self.spell.symbols());
        values
    }

    /// The tables, the values that are in `index` written as their places.
    pub(crate) fn header(&self, index: Option<&Index>) -> Vec<String> {
        let mut out = vec![
            "=== table ===".to_string(),
            format!("separator\t{}", escape(&self.separator.to_string())),
        ];
        out.extend(self.keep.iter().map(|keep| format!("keep\t{}", escape(keep))));
        for (at, column) in self.columns.iter().enumerate() {
            out.push(format!("column\t{}\t{}", at + 1, column.describe()));
        }
        for (at, column) in self.columns.iter().enumerate() {
            if let Some(numbers) = &column.numbers {
                out.push(format!("=== column {} numbers ===", at + 1));
                out.push(
                    numbers
                        .encoder
                        .lengths()
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            }
            if let Some(values) = &column.values {
                out.push(format!("=== column {} values ===", at + 1));
                for (entry, length) in values.entries.iter().zip(values.encoder.lengths()) {
                    out.push(match entry {
                        Entry::Esc => format!("{length}\t<esc>"),
                        Entry::End => format!("{length}\t<end>"),
                        Entry::Value(value) => format!("{length}\t{}", write_entry(value, index)),
                    });
                }
            }
        }
        out.push("=== spell ===".to_string());
        out.extend(self.spell.table(index));
        out
    }

    /// The row a body line's bits spell, its cells joined by the separator: refused, with the
    /// column that doesn't read, where the bits spell no row, or where the row would come to more
    /// than `room` bytes, before those bytes are made.
    fn read_row(
        &self,
        reader: &mut BitReader<'_>,
        above: &mut [u64],
        room: usize,
    ) -> Result<String, (usize, Misread)> {
        let mut row = String::new();
        for (at, column) in self.columns.iter().enumerate() {
            if at > 0 {
                if row.len() + self.separator.len_utf8() > room {
                    return Err((at, Misread::TooLarge));
                }
                row.push(self.separator);
            }
            let room = room - row.len();
            let cell = column.read_cell(reader, &mut above[at], &self.spell, room);
            row.push_str(&cell.map_err(|misread| (at, misread))?);
        }
        Ok(row)
    }

    /// What a row's bits do to the numbers its columns carry down, read without those numbers,
    /// each unit in `room` bytes at most: refused where they don't so read.
    fn carry_row(
        &self,
        reader: &mut BitReader<'_>,
        carries: &mut [Carry],
        room: usize,
    ) -> Result<(), Misread> {
        for (column, carry) in self.columns.iter().zip(carries) {
            if column.list.is_some() {
                // A list's items are coded from the item before, never from the row above, so
                // they are only read past, up to the list's end. (Not with `read_cell`, which is
                // then made a call of its own in `read_row`, and every row is read slower.)
                let (mut before, spell) = (0, &self.spell);
                while let Read::Unit(_) = column.read_unit(reader, &mut before, spell, room)? {}
                continue;
            }
            match column.read_coded(reader, &self.spell, room)? {
                Coded::End => return Err(Misread::Corrupt),
                Coded::Listed(value) => carry.track(value),
                Coded::Spelled(text) => carry.track(&text),
                Coded::Number(number) => *carry = Carry { set: Some(number), moved: 0 },
                Coded::Distance(folded) => carry.moved_by(folded).ok_or(Misread::Corrupt)?,
            }
        }
        Ok(())
    }

    /// The numbers above each chunk's rows, in each column, as unfolding the rows above finds
    /// them: read from their bits (which `bits` gives for the line at a place: none for a line
    /// that holds no row, `Err` where they don't read) without the numbers above those, on every
    /// core, each unit in `room` bytes at most. `None` from the first chunk whose rows above
    /// don't so read, as they would be found wrong unfolded.
    fn starts<E>(
        &self,
        chunks: &[Range<usize>],
        room: usize,
        bits: impl Fn(usize) -> Result<Option<crate::bits::Bits>, E> + Sync,
    ) -> Vec<Option<Vec<u64>>> {
        if chunks.is_empty() {
            return Vec::new();
        }
        let width = self.columns.len();
        let above_last = &chunks[..chunks.len() - 1];
        let carries = parallel::map(above_last, |range| {
            let mut carries = vec![Carry::default(); width];
            for at in range.clone() {
                let Some(bits) = bits(at).ok()? else { continue };
                self.carry_row(&mut bits.reader(), &mut carries, room).ok()?;
            }
            Some(carries)
        });
        let mut above = Some(vec![0u64; width]);
        let mut starts = Vec::with_capacity(chunks.len());
        starts.push(above.clone());
        for carries in carries {
            above = above.zip(carries).and_then(|(above, carries)| {
                above.into_iter().zip(carries).map(|(above, carry)| carry.below(above)).collect()
            });
            starts.push(above.clone());
        }
        starts
    }

    fn read(folded: &Folded<'_>, index: Option<&Index>) -> Result<Self, UnfoldError> {
        Self::from_lines(&folded.tables, index)
    }

    /// The table its table lines describe, as [`Table::header`] wrote them.
    fn from_lines(tables: &[TableLine], index: Option<&Index>) -> Result<Self, UnfoldError> {
        let sections = container::sections(tables);
        let section =
            |name: &str| sections.iter().find(|(found, _)| *found == name).map(|(_, lines)| lines);
        let first = tables.first().map_or(1, |line| line.number);
        let missing = |what: &str| UnfoldError::Table {
            line: first,
            problem: format!("no `{what}` section"),
        };
        let (mut separator, mut keep, mut descriptions) = (None, None, Vec::new());
        for line in section("table").ok_or_else(|| missing("table"))? {
            let problem = |problem: String| UnfoldError::Table { line: line.number, problem };
            let words: Vec<&str> = line.text.split('\t').collect();
            match words[..] {
                ["separator", text] => {
                    separator = Some(
                        single(&unescape(text).map_err(problem)?)
                            .ok_or_else(|| problem("a separator is one character".into()))?,
                    )
                }
                ["keep", text] => keep = Some(unescape(text).map_err(problem)?),
                ["column", number, ref model @ ..] => {
                    if number.parse() != Ok(descriptions.len() + 1) {
                        return Err(problem(format!("column {number} is out of order")));
                    }
                    descriptions.push((
                        line,
                        describe(model).ok_or_else(|| {
                            problem("a column model this orimoji can't read".into())
                        })?,
                    ));
                }
                _ => return Err(problem(format!("`{}` means nothing in a table", line.text))),
            }
        }
        let separator = separator.ok_or_else(|| missing("separator"))?;
        let mut columns = Vec::with_capacity(descriptions.len());
        for (at, (line, (list, has_values, kind))) in descriptions.into_iter().enumerate() {
            let problem = |problem: &str| UnfoldError::Table {
                line: line.number,
                problem: problem.to_string(),
            };
            let values = match has_values {
                false => None,
                true => {
                    let name = format!("column {} values", at + 1);
                    Some(read_values(
                        section(&name).ok_or_else(|| missing(&name))?,
                        list.is_some(),
                        index,
                    )?)
                }
            };
            if list.is_some() && values.is_none() {
                return Err(problem("a list column needs values, for its <end>"));
            }
            let numbers = match kind {
                Kind::Spell => None,
                _ => {
                    let name = format!("column {} numbers", at + 1);
                    let lines = section(&name).ok_or_else(|| missing(&name))?;
                    let lengths: Option<Vec<u32>> = lines.first().and_then(|line| {
                        line.text.split(' ').map(|length| length.parse().ok()).collect()
                    });
                    Some(
                        lengths
                            .and_then(Numbers::new)
                            .ok_or_else(|| problem("its numbers are no code"))?,
                    )
                }
            };
            columns.push(Column { list, values, kind, numbers });
        }
        let spell = TextCode::from_table(section("spell").ok_or_else(|| missing("spell"))?, index)?;
        Ok(Self { separator, keep, columns, spell })
    }
}

/// The number `column` has last among `cells`, its cells in some rows, where it carries one down
/// to the row below (a list's items are each coded from the item before instead), or `None` where
/// it has none.
fn last<S: AsRef<str>>(column: &Column, cells: impl DoubleEndedIterator<Item = S>) -> Option<u64> {
    match column.list {
        Some(_) => None,
        None => cells.rev().find_map(|cell| number(cell.as_ref())),
    }
}

/// The numbers above each chunk of rows, in each column, as the chunks before it leave them, from
/// the number each chunk has last in each column (see [`last`]); 0, above the first row.
fn starts(lasts: Vec<Vec<Option<u64>>>, width: usize) -> Vec<Vec<u64>> {
    let mut above = vec![0u64; width];
    let mut starts = Vec::with_capacity(lasts.len());
    for chunk in lasts {
        starts.push(above.clone());
        for (above, last) in above.iter_mut().zip(chunk) {
            if let Some(last) = last {
                *above = last;
            }
        }
    }
    starts
}

/// The cells of `line`, if it is a row of a table `width` wide.
fn row<'a>(
    line: &'a str,
    separator: char,
    keep: Option<&str>,
    width: usize,
) -> Option<Vec<&'a str>> {
    if line.is_empty() || keep.is_some_and(|keep| line.starts_with(keep)) {
        return None;
    }
    let cells: Vec<&str> = line.split(separator).collect();
    (cells.len() == width).then_some(cells)
}

fn single(text: &str) -> Option<char> {
    let mut chars = text.chars();
    chars.next().filter(|_| chars.next().is_none())
}

/// A column's model words: `[list <sep>] [values] spell|number|delta`.
fn describe(words: &[&str]) -> Option<(Option<char>, bool, Kind)> {
    let (list, words) = match words {
        ["list", separator, rest @ ..] => (Some(single(&unescape(separator).ok()?)?), rest),
        _ => (None, words),
    };
    let (has_values, words) = match words {
        ["values", rest @ ..] => (true, rest),
        _ => (false, words),
    };
    let kind = match words {
        ["spell"] => Kind::Spell,
        ["number"] => Kind::Number,
        ["delta"] => Kind::Delta,
        _ => return None,
    };
    Some((list, has_values, kind))
}

fn read_values(
    lines: &[FileLine<'_>],
    list: bool,
    index: Option<&Index>,
) -> Result<Values, UnfoldError> {
    let (mut entries, mut lengths) =
        (Vec::with_capacity(lines.len()), Vec::with_capacity(lines.len()));
    for line in lines {
        let problem = |problem: String| UnfoldError::Table { line: line.number, problem };
        let (length, text) = line.text.split_once('\t').ok_or_else(|| problem("no tab".into()))?;
        lengths.push(length.parse().map_err(|_| problem(format!("`{length}` is no code length")))?);
        entries.push(match text {
            "<esc>" => Entry::Esc,
            "<end>" => Entry::End,
            _ => Entry::Value(read_entry(text, index).map_err(problem)?),
        });
    }
    let line = lines.first().map_or(1, |line| line.number);
    let values = Values::new(entries, lengths).ok_or_else(|| UnfoldError::Table {
        line,
        problem: "these values are no code with an <esc>".into(),
    })?;
    match list && values.end.is_none() {
        true => Err(UnfoldError::Table { line, problem: "a list's values need an <end>".into() }),
        false => Ok(values),
    }
}

pub(crate) fn squeeze(
    text: &str,
    options: &TableOptions,
    kept: Option<Kept<'_>>,
    index: bool,
    deadline: Deadline,
) -> Result<Squeezed, FoldError> {
    let lines: Vec<&str> = text.split('\n').collect();
    let table = match kept {
        Some((previous, its_index)) => {
            Table::read(previous, its_index).map_err(FoldError::Previous)?
        }
        None => Table::learn(&lines, options, index, deadline)?,
    };
    let body = Body::Lines(table.encode(&lines, deadline, |line| line)?);
    Ok(Squeezed { options: Vec::new(), tables: Tables::Table(table), body })
}

/// What a folded file of the table squeeze holds: refused at the line that would take it past
/// `limit` bytes, before that line is made. On every core: a row's bits read without the numbers
/// the rows above carry down, so each chunk's are read twice, once for the numbers it leaves, and
/// then into text from the numbers above it (see [`parallel::unfold_chunks`]).
pub(crate) fn unsqueeze(
    folded: &Folded<'_>,
    index: Option<&Index>,
    limit: usize,
) -> Result<Vec<u8>, UnfoldError> {
    let table = Table::read(folded, index)?;
    let bits = |at: usize| {
        let line = &folded.body[at];
        match line.text.is_empty() || line.text.starts_with(' ') {
            true => Ok(None),
            false => super::bits_of(folded, line).map(Some),
        }
    };
    let unfold = |range: Range<usize>, above: &mut Vec<u64>, out: &mut String, limit: usize| {
        for at in range {
            let line = &folded.body[at];
            if at > 0 {
                super::newline_fits(out.len(), line, limit)?;
                out.push('\n');
            }
            if line.text.is_empty() {
                continue;
            }
            if let Some(kept) = line.text.strip_prefix(' ') {
                let kept = unescape(kept).map_err(|problem| super::corrupt(line, &problem))?;
                if kept.len() > limit - out.len() {
                    return Err(super::too_large(line, limit));
                }
                out.push_str(&kept);
                continue;
            }
            let bits = super::bits_of(folded, line)?;
            let mut reader = bits.reader();
            match table.read_row(&mut reader, above, limit - out.len()) {
                Ok(row) => out.push_str(&row),
                Err((_, Misread::TooLarge)) => return Err(super::too_large(line, limit)),
                Err((column, Misread::Corrupt)) => {
                    let problem = format!("column {} doesn't decode", column + 1);
                    return Err(super::corrupt(line, &problem));
                }
            }
            if !reader.rest_is_zero() {
                return Err(super::corrupt(line, "bits are left over after the row"));
            }
        }
        Ok(())
    };
    let out = parallel::unfold_chunks(
        &folded.body,
        |line| line.text.len() + 1,
        limit,
        vec![0u64; table.columns.len()],
        |chunks, room| table.starts(chunks, room, bits),
        unfold,
    )?;
    Ok(out.into_bytes())
}

/// The table unit's format, the first thing its choices say: an orimoji reads its own and every
/// earlier one, and refuses a newer one by its number.
const UNIT_FORMAT: u64 = 1;

/// How many bits a table unit's choices give their format.
const UNIT_FORMAT_BITS: u32 = 4;

/// What a table unit's choices say: their format, whether its tables are deflated (or kept as the
/// bytes of their text, where deflating would make them larger), and the fingerprint of it all
/// and of the table line as written.
#[derive(Clone, Copy, Debug)]
struct UnitChoices {
    format: u64,
    deflated: bool,
    fingerprint: u32,
}

impl UnitChoices {
    /// The bits: the format in four, whether the tables are deflated in one, and the fingerprint
    /// in 32.
    fn write(&self, alphabet: Alphabet) -> String {
        let mut writer = BitWriter::new();
        writer.write(self.format, UNIT_FORMAT_BITS);
        writer.bit(self.deflated);
        writer.write(self.fingerprint as u64, 32);
        alphabet.fold_bits(&writer.finish())
    }

    fn read(text: &str, alphabet: Alphabet) -> Result<Self, UnfoldError> {
        let bad = |why: &str| UnfoldError::Choices(why.to_string());
        let bits = alphabet.unfold_bits(text).map_err(|error| bad(&error.to_string()))?;
        let mut reader = bits.reader();
        let short = || bad("they are cut short");
        let format = match reader.read(UNIT_FORMAT_BITS).ok_or_else(short)? {
            0 => return Err(bad("no format is numbered 0")),
            format if format <= UNIT_FORMAT => format,
            newer => {
                let why = format!(
                    "table unit format {newer}, newer than this orimoji reads ({UNIT_FORMAT})"
                );
                return Err(bad(&why));
            }
        };
        let deflated = reader.bit().ok_or_else(short)?;
        let fingerprint = reader.read(32).ok_or_else(short)? as u32;
        match alphabet.fold_bits(&bits.prefix(reader.position())) == text {
            true => Ok(Self { format, deflated, fingerprint }),
            false => Err(bad("more after them than the zeros that fill them out")),
        }
    }

    /// FNV-1a over what the choices say, as a table unit's, and the table line as written.
    fn fingerprint_of(&self, table: &str) -> u32 {
        let said = format!("table {} {}\n", self.format, self.deflated as u8);
        said.bytes()
            .chain(table.bytes())
            .fold(0x811c_9dc5u32, |hash, byte| (hash ^ byte as u32).wrapping_mul(0x0100_0193))
    }
}

/// The unit of `table`: its choices, and its tables as one line of `alphabet`, deflated where that
/// is smaller, each value its columns or its spelling list written where it is listed.
fn unit_of(table: &Table, alphabet: Alphabet) -> Unit {
    let text = table.header(None).join("\n");
    let packed = super::deflate::deflate(text.as_bytes(), &[]).expect("deflate takes any bytes");
    let deflated = packed.len() < text.len();
    let bytes = if deflated { packed } else { text.into_bytes() };
    let line = alphabet.fold_bytes(&bytes);
    let choices = UnitChoices { format: UNIT_FORMAT, deflated, fingerprint: 0 };
    let fingerprint = choices.fingerprint_of(&line);
    Unit {
        choices: UnitChoices { fingerprint, ..choices }.write(alphabet),
        table: line,
        index: None,
    }
}

/// The table `unit` holds, once its choices say its table line is the one they were made with.
fn table_of(unit: &Unit, alphabet: Alphabet) -> Result<Table, UnfoldError> {
    let choices = UnitChoices::read(&unit.choices, alphabet)?;
    if unit.index.is_some() {
        return Err(UnfoldError::Unit(
            "an index, where a table's unit lists its values in its table".to_string(),
        ));
    }
    if choices.fingerprint_of(&unit.table) != choices.fingerprint {
        return Err(UnfoldError::PartsDontFit);
    }
    let bad = UnfoldError::CodeTable;
    let bytes = alphabet.unfold_bytes(&unit.table).map_err(|error| bad(error.to_string()))?;
    if alphabet.fold_bytes(&bytes) != unit.table {
        return Err(bad("more in the table's line than its bytes".to_string()));
    }
    let text = match choices.deflated {
        // Tables are never more than a few times what they deflate to.
        true => super::deflate::inflate(&bytes, 64 * bytes.len() + (1 << 20))
            .map_err(|error| bad(error.to_string()))?,
        false => bytes,
    };
    let text = String::from_utf8(text).map_err(|_| bad("its tables aren't UTF-8".to_string()))?;
    let lines: Vec<TableLine> =
        text.split('\n').map(|text| TableLine { number: 1, text: text.to_string() }).collect();
    Table::from_lines(&lines, None).map_err(|error| match error {
        UnfoldError::Table { problem, .. } => bad(problem),
        error => error,
    })
}

/// Each line of `text` folded with `table` into `alphabet`: a row as its bits, any other line kept
/// behind a space, and an empty line empty.
fn folded_lines(
    table: &Table,
    text: &str,
    alphabet: Alphabet,
    deadline: Deadline,
) -> Result<Vec<String>, FoldError> {
    let lines: Vec<&str> = text.split('\n').collect();
    table.encode(&lines, deadline, |line| match line {
        Line::Empty => String::new(),
        Line::Bits(bits) => alphabet.fold_bits(&bits),
        Line::Kept(kept) => format!(" {kept}"),
        Line::Bytes(_) => unreachable!("a table writes rows as bits"),
    })
}

/// `texts` folded together by the table squeeze, reading them with `options`: one set of column
/// models, learnt over all their rows and kept once, in the unit they share, and each text's
/// lines, a line for each of its lines; with the values the models list, where they may `index`.
/// Given up past `deadline`.
pub(crate) fn fold_together(
    texts: &[&str],
    options: &TableOptions,
    alphabet: Alphabet,
    index: bool,
    deadline: Deadline,
) -> Result<(Together, Vec<String>), FoldError> {
    let all: Vec<&str> = texts.iter().flat_map(|text| text.split('\n')).collect();
    let table = Table::learn(&all, options, index, deadline)?;
    let lines = texts
        .iter()
        .map(|text| folded_lines(&table, text, alphabet, deadline))
        .collect::<Result<_, _>>()?;
    let unit = unit_of(&table, alphabet);
    Ok((Together { lines, unit }, table.index_values()))
}

/// `text` folded alone by the table squeeze, reading it with `options`, into each of `alphabets`,
/// its models learnt once: its unit and its lines in each.
pub(crate) fn fold_alone_in_each(
    text: &str,
    options: &TableOptions,
    index: bool,
    alphabets: &[Alphabet],
) -> Result<Vec<(Unit, Vec<String>)>, FoldError> {
    let lines: Vec<&str> = text.split('\n').collect();
    let table = Table::learn(&lines, options, index, Deadline::NONE)?;
    alphabets
        .iter()
        .map(|&alphabet| {
            let lines = folded_lines(&table, text, alphabet, Deadline::NONE)?;
            Ok((unit_of(&table, alphabet), lines))
        })
        .collect()
}

/// `text` folded with the table `unit` holds, made before: every row it shares with what that
/// unit was made for folds to the same line, and the unit stays as it was.
pub(crate) fn fold_using_data_of(
    text: &str,
    unit: &Unit,
    alphabet: Alphabet,
) -> Result<Vec<String>, FoldError> {
    let table = table_of(unit, alphabet).map_err(FoldError::Previous)?;
    folded_lines(&table, text, alphabet, Deadline::NONE)
}

/// How the rows of the table `unit` holds split, as a fold with it splits them.
pub(crate) fn options_of(unit: &Unit, alphabet: Alphabet) -> Result<TableOptions, UnfoldError> {
    Ok(table_of(unit, alphabet)?.options())
}

/// How the rows of the table in the folded file `folded` split, as a fold with its tables splits
/// them; `index` is the index it was folded with, if it needs one.
pub(crate) fn options_in(
    folded: &Folded<'_>,
    index: Option<&Index>,
) -> Result<TableOptions, UnfoldError> {
    Ok(Table::read(folded, index)?.options())
}

/// The values the table `unit` holds lists, in its columns and its spelling: what a fold of the
/// first two formats wrote as its index.
pub(crate) fn listed(unit: &Unit, alphabet: Alphabet) -> Result<Vec<String>, UnfoldError> {
    Ok(table_of(unit, alphabet)?.index_values())
}

/// What `lines` folded with the table `unit` holds are, back in their text, joined by newlines.
/// Refused if the unit's choices and table don't belong together, if a line is damaged (by its
/// number, counting from 1), or if the text would come to more than `limit` bytes, before those
/// bytes are made. On every core, as [`unsqueeze`] unfolds a folded file's rows.
pub(crate) fn unfold<S: AsRef<str>>(
    lines: &[S],
    unit: &Unit,
    alphabet: Alphabet,
    limit: usize,
) -> Result<String, UnfoldError> {
    let table = table_of(unit, alphabet)?;
    let lines: Vec<&str> = lines.iter().map(AsRef::as_ref).collect();
    let bits = |at: usize| {
        let line = lines[at];
        match line.is_empty() || line.starts_with(' ') {
            true => Ok(None),
            false => alphabet.unfold_bits(line).map(Some),
        }
    };
    let unfold = |range: Range<usize>, above: &mut Vec<u64>, out: &mut String, limit: usize| {
        for at in range {
            let number = at + 1;
            let too_large = UnfoldError::TooLarge { line: number, limit };
            if at > 0 {
                if out.len() >= limit {
                    return Err(too_large);
                }
                out.push('\n');
            }
            let corrupt =
                |problem: &str| UnfoldError::Corrupt { line: number, problem: problem.to_string() };
            let line = lines[at];
            if line.is_empty() {
                continue;
            }
            if let Some(kept) = line.strip_prefix(' ') {
                let kept = unescape(kept).map_err(|problem| corrupt(&problem))?;
                if out.len() + kept.len() > limit {
                    return Err(too_large);
                }
                out.push_str(&kept);
                continue;
            }
            let bits = alphabet
                .unfold_bits(line)
                .map_err(|error| UnfoldError::Alphabet { line: number, error })?;
            let mut reader = bits.reader();
            match table.read_row(&mut reader, above, limit - out.len()) {
                Err((_, Misread::TooLarge)) => return Err(too_large),
                Err((column, Misread::Corrupt)) => {
                    return Err(corrupt(&format!("column {} doesn't decode", column + 1)));
                }
                Ok(_) if alphabet.fold_bits(&bits.prefix(reader.position())) != line => {
                    let problem = "more after the row's end than the zeros that fill it out";
                    return Err(corrupt(problem));
                }
                Ok(row) => out.push_str(&row),
            }
        }
        Ok(())
    };
    parallel::unfold_chunks(
        &lines,
        |line| line.len() + 1,
        limit,
        vec![0u64; table.columns.len()],
        |chunks, room| table.starts(chunks, room, bits),
        unfold,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table the tests unfold on many threads (see `squeeze::tests`) has a column of each kind
    /// whose numbers a chunk's first pass carries down differently: distances, numbers, lists
    /// (which carry nothing), and listed values that are numbers.
    #[test]
    fn the_table_unfolded_on_many_threads_has_every_kind_of_column() {
        let text = super::super::tests::every_kind_of_line(1500);
        let squeeze = crate::squeeze::Squeeze::Table(TableOptions::default());
        let how = crate::Fold { readable: true, ..crate::Fold::new(squeeze, Alphabet::Base64Url) };
        let folded = crate::fold(text.as_bytes(), &how.indexed()).unwrap().text;
        let folded = crate::container::parse(&folded).unwrap();
        let index = super::super::needed(&folded, None).unwrap();
        let table = Table::read(&folded, index.as_ref()).unwrap();
        let kinds: Vec<String> = table.columns.iter().map(Column::describe).collect();
        for kind in ["delta", "number", "list", "values"] {
            let has = kinds.iter().any(|kinds| kinds.split('\t').any(|word| word == kind));
            assert!(has, "no column of {kind}: {kinds:?}");
        }
        let lists_numbers = table.columns.iter().any(|column| {
            let mut entries = column.values.iter().flat_map(|values| &values.entries);
            entries.any(|entry| matches!(entry, Entry::Value(value) if number(value).is_some()))
        });
        assert!(lists_numbers, "no column lists numbers: {kinds:?}");
    }

    /// What a chunk's rows carry down, told without the number above them, is what reading them
    /// from that number leaves, whatever sets it and moves it, in any order: so a chunk below
    /// them starts from the number it is unfolded from.
    #[test]
    fn a_carry_is_what_the_rows_leave() {
        // A unit that sets the number, or not, or a distance that moves it.
        enum Read {
            Unit(&'static str),
            Moved(i128),
        }
        let reads = [
            Read::Unit("7"),
            Read::Moved(5),
            Read::Moved(-3),
            Read::Unit("n/a"),
            Read::Unit("007"),
            Read::Moved(-40),
            Read::Unit("1000"),
            Read::Moved(2),
        ];
        for above in [0, 9, 50, 1 << 40, u64::MAX - 4] {
            for from in 0..reads.len() {
                for to in from..=reads.len() {
                    let (mut carry, mut read) = (Carry::default(), Some(above));
                    for unit in &reads[from..to] {
                        match unit {
                            Read::Unit(unit) => {
                                carry.track(unit);
                                if let (Some(before), Some(number)) = (&mut read, number(unit)) {
                                    *before = number;
                                }
                            }
                            Read::Moved(by) => {
                                let folded = match *by >= 0 {
                                    true => (*by * 2) as u64,
                                    false => (-*by * 2 - 1) as u64,
                                };
                                carry.moved_by(folded).unwrap();
                                read = read.and_then(|before| unzigzag(folded, before));
                            }
                        }
                    }
                    // Rows that would be refused, a distance taking the number past what it can
                    // be, leave no number to tell.
                    if let Some(read) = read {
                        assert_eq!(carry.below(above), Some(read), "{above}, reads {from}..{to}");
                    }
                }
            }
        }
    }

    #[test]
    fn numbers_and_distances_read_back_as_written() {
        for (number, before) in
            [(0, 0), (5, 9), (1 << 62, 0), (0, 1 << 62), (1000, 999), (u64::MAX, u64::MAX - 3)]
        {
            assert_eq!(zigzag(number, before).and_then(|z| unzigzag(z, before)), Some(number));
        }
        assert_eq!(zigzag(u64::MAX, 0), None, "too far to fold: the cell is spelled instead");
        assert_eq!(number("0"), Some(0));
        assert_eq!(number("007"), None, "a leading zero would come back without it");
        assert_eq!(number("12a"), None);
        assert_eq!(number("99999999999999999999"), None, "past u64");
    }

    #[test]
    fn a_column_of_few_values_gets_a_list_of_them() {
        let cells: Vec<&str> =
            (0..500).map(|i| ["Valve", "Gearbox Software", "?"][i % 3]).collect();
        let plan = plan(&cells, true);
        assert_eq!(plan.kind, Kind::Spell);
        assert_eq!(plan.dictionary.len(), 3);
    }

    #[test]
    fn without_index_no_column_lists_its_values() {
        let cells: Vec<&str> =
            (0..500).map(|i| ["Valve", "Gearbox Software", "?"][i % 3]).collect();
        assert!(plan(&cells, false).dictionary.is_empty());
    }

    #[test]
    fn a_list_that_saves_less_than_twice_its_size_is_left_out() {
        // Each long value comes back twice: listing it saves a little, but not twice its line.
        let values: Vec<String> =
            (0..200).map(|i| format!("a studio with a long name and number {i}")).collect();
        let cells: Vec<&str> = values.iter().chain(&values).map(String::as_str).collect();
        assert!(plan(&cells, true).dictionary.is_empty());
        // Said fifty times each, they pay for themselves many times over.
        let cells: Vec<&str> =
            (0..50).flat_map(|_| values[..4].iter().map(String::as_str)).collect();
        assert_eq!(plan(&cells, true).dictionary.len(), 4);
    }

    #[test]
    fn a_sorted_column_of_ids_is_coded_by_distance() {
        let cells: Vec<String> = (0..2000u64).map(|i| (10 + i * 10 + i % 7).to_string()).collect();
        let cells: Vec<&str> = cells.iter().map(String::as_str).collect();
        assert_eq!(plan(&cells, true).kind, Kind::Delta);
    }

    #[test]
    fn a_column_of_comma_lists_is_coded_by_item() {
        // Tag lists picked at random: whole cells hardly repeat, their tags do.
        let tags: Vec<String> = (0..20).map(|tag| format!("{tag:x}a")).collect();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut cells = Vec::new();
        for _ in 0..400 {
            let mut picked = Vec::new();
            for tag in &tags {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                if x % 4 == 0 {
                    picked.push(tag.as_str());
                }
            }
            cells.push(picked.join(","));
        }
        let cells: Vec<&str> = cells.iter().map(String::as_str).collect();
        let plan = plan(&cells, true);
        assert_eq!(plan.list, Some(','));
        assert!(plan.dictionary.len() >= 15);
    }

    /// What a model would cost, weighed over the cells' text, unit by unit, as a column was
    /// weighed before its units were read into arrays: kept to hold [`Units::evaluate`] to it.
    fn first_evaluate(
        cells: &[&str],
        list: Option<char>,
        kind: Kind,
        dictionary: Vec<(String, u64)>,
    ) -> Costed {
        let listed: std::collections::HashSet<&str> =
            dictionary.iter().map(|(unit, _)| unit.as_str()).collect();
        let (mut misses, mut bits, mut classes) = (0u64, 0f64, [0u64; CLASSES]);
        let mut above = 0u64;
        for &cell in cells {
            let mut own = 0u64;
            let before = match list {
                Some(_) => &mut own,
                None => &mut above,
            };
            for unit in units(cell, list) {
                if !listed.contains(unit) {
                    misses += 1;
                    match (kind, numeric(unit, kind, *before)) {
                        (Kind::Spell, _) => bits += spell_bits(unit),
                        (_, Some(number)) => {
                            classes[bit_length(number)] += 1;
                            bits += bit_length(number).saturating_sub(1) as f64;
                        }
                        (_, None) => {
                            classes[SPELL] += 1;
                            bits += spell_bits(unit);
                        }
                    }
                }
                track(unit, before);
            }
        }
        let ends = if list.is_some() { cells.len() as u64 } else { 0 };
        if list.is_some() || !dictionary.is_empty() {
            let mut weights = vec![misses + 1];
            weights.extend(list.map(|_| ends.max(1)));
            weights.extend(dictionary.iter().map(|&(_, count)| count));
            bits += coded_bits(&weights);
        }
        if kind != Kind::Spell {
            bits += coded_bits(&classes.map(|count| count + 1));
        }
        let entries: f64 = dictionary.iter().map(|(unit, _)| entry_bytes(unit)).sum();
        let tables = if kind == Kind::Spell { 0.0 } else { 200.0 } + 30.0;
        let plan = Plan { list, kind, dictionary, misses, ends, classes };
        Costed { plan, body: bits * BYTES_PER_BIT + tables, list: entries }
    }

    /// The units worth listing, counted over the cells' text: kept to hold [`Units::listable`] to.
    fn first_listable(cells: &[&str], list: Option<char>, kind: Kind) -> Vec<(String, u64)> {
        let (mut counts, mut total) = (HashMap::<&str, u64>::new(), 0u64);
        for &cell in cells {
            for unit in units(cell, list) {
                *counts.entry(unit).or_default() += 1;
                total += 1;
            }
        }
        let mut dictionary: Vec<(String, u64)> = counts
            .iter()
            .filter(|&(&unit, &count)| count >= 2 && worth_listing(unit, count, total, kind))
            .map(|(&unit, &count)| (unit.to_string(), count))
            .collect();
        dictionary.sort_unstable();
        dictionary
    }

    /// Every way of coding a column costs, weighed over arrays of its units, to the bit what it
    /// cost weighed over its text: so the same model wins, and a fold is the same file.
    #[test]
    fn weighing_over_arrays_costs_what_weighing_the_text_did() {
        let mut columns: Vec<Vec<String>> = vec![
            (0..300u64).map(|i| (10 + i * 10 + i % 7).to_string()).collect(),
            (0..300u64).map(|i| ((i * 7919) % 1000).to_string()).collect(),
            // Distances too far to fold, numbers too long to be one, and numbers spelled two ways.
            [
                "18446744073709551615",
                "0",
                "18446744073709551615",
                "1",
                "007",
                "99999999999999999999",
            ]
            .repeat(20)
            .iter()
            .map(|cell| cell.to_string())
            .collect(),
            ["a,b", "", "a,,b", ",", "b,c,a", "12,13,15", "7;8", "a;b,c", "café,naïve", "a,b"]
                .repeat(30)
                .iter()
                .map(|cell| cell.to_string())
                .collect(),
            (0..300).map(|i| ["x", "", "yy", "12", "zz zz"][i % 5].to_string()).collect(),
        ];
        let path = format!("{}/examples/data/steam-games-excerpt.tsv", env!("CARGO_MANIFEST_DIR"));
        let listing = std::fs::read_to_string(path).expect("the excerpt is there");
        let rows: Vec<Vec<&str>> = listing
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| line.split('\t').collect())
            .collect();
        let width = rows[0].len();
        for at in 0..width {
            let cells = rows.iter().filter(|row| row.len() == width).map(|row| row[at].to_string());
            columns.push(cells.collect());
        }
        let same = |a: &Costed, b: &Costed| {
            a.body.to_bits() == b.body.to_bits()
                && a.list.to_bits() == b.list.to_bits()
                && (a.plan.list, a.plan.kind, a.plan.misses, a.plan.ends)
                    == (b.plan.list, b.plan.kind, b.plan.misses, b.plan.ends)
                && a.plan.classes == b.plan.classes
                && a.plan.dictionary == b.plan.dictionary
        };
        let mut weighed = 0;
        for column in &columns {
            let cells: Vec<&str> = column.iter().map(String::as_str).collect();
            for list in [None, Some(','), Some(';')] {
                // Read in parts, as a large table's column is.
                let parts: Vec<&[&str]> = cells.chunks(37).collect();
                let units = Units::of(&parts, list);
                for kind in [Kind::Spell, Kind::Number, Kind::Delta] {
                    let first = first_listable(&cells, list, kind);
                    let listable = units.listable(kind);
                    let named: Vec<(String, u64)> = listable
                        .iter()
                        .map(|&place| {
                            (units.texts[place as usize].to_string(), units.counts[place as usize])
                        })
                        .collect();
                    assert_eq!(named, first, "{list:?} {kind:?}");
                    for (dictionary, first_dictionary) in
                        [(&[][..], Vec::new()), (&listable[..], first)]
                    {
                        let costed = units.evaluate(kind, dictionary);
                        let first = first_evaluate(&cells, list, kind, first_dictionary);
                        assert!(same(&costed, &first), "{list:?} {kind:?} {cells:?}");
                        weighed += 1;
                    }
                }
            }
        }
        assert!(weighed >= 100);
    }
}
