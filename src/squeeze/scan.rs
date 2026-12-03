//! What the text squeeze's code is learnt from, read off the lines in one pass: each unit (a
//! character, or a word or escape the code spells as one symbol), numbered as it is first met, and
//! how often it comes alone and in runs of itself; and, while the units are characters, how often
//! each word and escape comes, to learn which are worth a symbol of their own.
//!
//! A line is read once. Everything after works from the counts: a run of `n` alike is spelled as
//! the same symbols wherever it is, so each round of weighing which runs pay weighs each kind of
//! run once, however many there are, and never reads the lines again. Lines are read in chunks (see
//! [`crate::parallel`]), each on whichever thread is free, and the chunks' counts are put together
//! in their order, so what is counted, and every number given, never depends on how many threads
//! read them.

use super::text::worth_a_symbol;
use crate::deadline::Deadline;
use crate::error::FoldError;
use crate::parallel;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::OnceLock;

/// No unit: what a place of a [`CharTable`] holds until a character is given it, and the unit
/// before a line's first.
const NONE: u32 = u32::MAX;

/// Numbers for characters: a character's page of 256 code points, then its place on the page.
#[derive(Clone, Debug)]
pub(crate) struct CharTable {
    pages: Vec<Option<Box<[u32; 256]>>>,
}

impl CharTable {
    pub(crate) fn new() -> Self {
        Self { pages: vec![None; (char::MAX as usize >> 8) + 1] }
    }

    pub(crate) fn get(&self, c: char) -> Option<u32> {
        let number = self.pages[c as usize >> 8].as_ref()?[c as usize & 0xFF];
        (number != NONE).then_some(number)
    }

    pub(crate) fn insert(&mut self, c: char, number: u32) {
        let page = self.pages[c as usize >> 8].get_or_insert_with(|| Box::new([NONE; 256]));
        page[c as usize & 0xFF] = number;
    }
}

/// The words and escapes read as one unit each, numbered from 0 in the order of their text.
#[derive(Clone, Debug, Default)]
pub(crate) struct Known<'a> {
    names: Vec<&'a str>,
    numbers: HashMap<&'a str, u32>,
}

impl<'a> Known<'a> {
    /// None: every unit a character.
    pub(crate) fn none() -> Self {
        Self::default()
    }

    /// These words and escapes.
    pub(crate) fn new(tokens: impl IntoIterator<Item = &'a str>) -> Self {
        let mut names: Vec<&'a str> = tokens.into_iter().collect();
        names.sort_unstable();
        names.dedup();
        let numbers = names.iter().enumerate().map(|(at, &name)| (name, at as u32)).collect();
        Self { names, numbers }
    }

    /// Of the words and escapes counted, those worth a symbol of their own.
    pub(crate) fn worth(tokens: &Tokens<'a>) -> Self {
        let many = tokens.shards.iter().map(HashMap::len).sum::<usize>();
        let worth = parallel::map_if(many >= parallel::WORTH_SPREADING, &tokens.shards, |shard| {
            let worth = shard.iter().filter(|&(&token, &count)| worth_a_symbol(token, count));
            worth.map(|(&token, _)| token).collect::<Vec<_>>()
        });
        Self::new(worth.into_iter().flatten())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// How many there are.
    pub(crate) fn len(&self) -> usize {
        self.names.len()
    }

    /// The number of `token`, if it is one of them.
    pub(crate) fn get(&self, token: &str) -> Option<u32> {
        self.numbers.get(token).copied()
    }
}

/// How often each word and escape came, kept in shards that are each counted up on their own
/// thread: which shard holds a word says nothing about it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Tokens<'a> {
    shards: Vec<HashMap<&'a str, u64>>,
}

impl<'a> Tokens<'a> {
    /// How many words and escapes there are.
    pub(crate) fn len(&self) -> usize {
        self.shards.iter().map(HashMap::len).sum()
    }

    /// Each word and escape and how often it came, in no order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&'a str, u64)> + '_ {
        self.shards.iter().flatten().map(|(&token, &count)| (token, count))
    }

    /// The words and escapes of every one of `all`, and how often each came in them all: each
    /// shard added up on its own thread, as every count's shards are cut alike.
    pub(crate) fn sum(all: &[&Tokens<'a>]) -> Self {
        let many = all.iter().flat_map(|tokens| &tokens.shards).map(HashMap::len).sum::<usize>();
        let shards: Vec<usize> = (0..SHARDS).collect();
        let shards = parallel::map_if(many >= parallel::WORTH_SPREADING, &shards, |&shard| {
            let mut sum: HashMap<&'a str, u64> = HashMap::new();
            for tokens in all.iter().filter_map(|tokens| tokens.shards.get(shard)) {
                for (&token, &count) in tokens {
                    *sum.entry(token).or_default() += count;
                }
            }
            sum
        });
        Tokens { shards }
    }
}

/// How many shards words and escapes are counted in: enough to keep every thread busy, as they are
/// counted up at once.
const SHARDS: usize = 64;

/// The shard a word or escape is counted in, the same for every count this process makes, so that
/// counts of different lines add up shard by shard.
fn shard_of(token: &str) -> usize {
    static HASHER: OnceLock<RandomState> = OnceLock::new();
    (HASHER.get_or_init(RandomState::new).hash_one(token) % SHARDS as u64) as usize
}

/// Lines read as units: each unit's text, by its number; how many times each comes outside a run
/// of three or more of itself; each such run, by its unit and length, and how many there are of
/// it; and how many lines there were. The known words and escapes are numbered first, as
/// [`Known`] numbers them, then the characters, as they are first met.
#[derive(Clone, Debug, Default)]
pub(crate) struct Scan<'a> {
    pub(crate) units: Vec<&'a str>,
    pub(crate) alone: Vec<u64>,
    pub(crate) runs: HashMap<(u32, u64), u64, Numbers>,
    pub(crate) lines: u64,
}

impl Scan<'_> {
    /// How a code spells these lines where `pays(unit, same)` says whether `same` more of a unit,
    /// after it, are written as a run rather than again, a run being `longest` at most: how many
    /// times it spells each unit, how many runs it writes, and how many of those runs stand for
    /// each count of repeats past the first two. Each kind of run is weighed once, however many
    /// lines have it.
    pub(crate) fn planned(
        &self,
        longest: u64,
        pays: impl Fn(u32, u64) -> bool,
    ) -> (Vec<u64>, u64, HashMap<u64, u64>) {
        let mut spelled = self.alone.clone();
        let (mut runs, mut counts) = (0u64, HashMap::new());
        for (&(unit, n), &many) in &self.runs {
            let mut left = n;
            while left > 0 {
                spelled[unit as usize] += many;
                let same = (left - 1).min(longest);
                match same >= 2 && pays(unit, same) {
                    true => {
                        runs += many;
                        *counts.entry(same - 2).or_default() += many;
                        left -= 1 + same;
                    }
                    false => left -= 1,
                }
            }
        }
        (spelled, runs, counts)
    }
}

/// Hashes a unit's number, which the text doesn't choose, as quickly as it can: a multiplication
/// for each number, then its high bits folded into its low ones, which pick the place.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Numbers;

impl BuildHasher for Numbers {
    type Hasher = NumberHasher;

    fn build_hasher(&self) -> NumberHasher {
        NumberHasher(0)
    }
}

/// What [`Numbers`] hashes with.
pub(crate) struct NumberHasher(u64);

impl NumberHasher {
    fn add(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

impl Hasher for NumberHasher {
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 32)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.add(byte as u64);
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.add(n as u64);
    }

    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }
}

/// `lines` read as units, the words and escapes of `known` one each and every other character on
/// its own, and, when `count`, how often each word and escape comes (with `known` empty, since a
/// word is counted where its letters are units). Given up past `deadline`.
pub(crate) fn scan<'a>(
    lines: &[&'a str],
    known: &Known<'a>,
    count: bool,
    deadline: Deadline,
) -> Result<(Scan<'a>, Tokens<'a>), FoldError> {
    debug_assert!(!count || known.is_empty(), "words are counted where every unit is a character");
    let chunks = parallel::map(&parallel::chunks(lines), |range| {
        read_chunk(&lines[range.clone()], known, count, deadline)
    });
    let chunks: Vec<Chunk<'a>> = chunks.into_iter().collect::<Result<_, _>>()?;
    let tokens = match count {
        true => count_up(&chunks),
        false => Tokens::default(),
    };
    Ok((merge(chunks, known), tokens))
}

/// A chunk of lines read. Its units are numbered as a [`Scan`]'s are, the known words and escapes
/// first, then its characters, as it met them: a character's number holds only in its chunk.
struct Chunk<'a> {
    /// How many units are known: the number of the chunk's first character.
    first: u32,
    /// Its characters, in the order it met them, each with its number less `first`, and whether
    /// it is part of a word.
    characters: Vec<&'a str>,
    numbers: CharTable,
    wordy: Vec<bool>,
    /// How many times each character comes outside a run of three or more of itself.
    alone: Vec<u64>,
    /// The same of each known unit it has, by its number.
    known: HashMap<u32, u64, Numbers>,
    runs: HashMap<(u32, u64), u64, Numbers>,
    lines: u64,
    /// How often each word and escape comes, while it is read, and then in [`SHARDS`] shards.
    tokens: HashMap<&'a str, u64>,
    shards: Vec<HashMap<&'a str, u64>>,
}

impl<'a> Chunk<'a> {
    /// The number of the character `c`, spelled `text`, numbered now if it is new.
    fn character(&mut self, c: char, text: &'a str) -> u32 {
        if let Some(number) = self.numbers.get(c) {
            return number;
        }
        let number = self.first + self.characters.len() as u32;
        self.numbers.insert(c, number);
        self.characters.push(text);
        self.alone.push(0);
        self.wordy.push(wordy(c));
        number
    }

    /// `n` of `unit` in a row.
    fn add(&mut self, unit: u32, n: u64) {
        match n {
            0 => {}
            1 | 2 => match unit.checked_sub(self.first) {
                Some(at) => self.alone[at as usize] += n,
                None => *self.known.entry(unit).or_default() += n,
            },
            n => *self.runs.entry((unit, n)).or_default() += 1,
        }
    }
}

fn read_chunk<'a>(
    lines: &[&'a str],
    known: &Known<'a>,
    count: bool,
    deadline: Deadline,
) -> Result<Chunk<'a>, FoldError> {
    let mut chunk = Chunk {
        first: known.names.len() as u32,
        characters: Vec::new(),
        numbers: CharTable::new(),
        wordy: Vec::new(),
        alone: Vec::new(),
        known: HashMap::default(),
        runs: HashMap::default(),
        lines: 0,
        tokens: HashMap::new(),
        shards: Vec::new(),
    };
    let mut runs = Vec::new();
    for (at, &line) in lines.iter().enumerate() {
        deadline.check_at(at)?;
        match known.is_empty() {
            true => read_characters(line, &mut chunk, count),
            false => read_known(line, &mut chunk, known, &mut runs),
        }
        chunk.lines += 1;
    }
    if count {
        chunk.shards = vec![HashMap::new(); SHARDS];
        for (token, count) in std::mem::take(&mut chunk.tokens) {
            chunk.shards[shard_of(token)].insert(token, count);
        }
    }
    Ok(chunk)
}

/// Reads `line` as characters into `chunk`, whose units are all characters, counting its words
/// and escapes too when `count`.
fn read_characters<'a>(line: &'a str, chunk: &mut Chunk<'a>, count: bool) {
    debug_assert_eq!(chunk.first, 0, "every unit a character");
    let (mut last, mut same) = (NONE, 0u64);
    // Where the word being read began, and how many letters it has so far.
    let (mut word, mut letters) = (0, 0);
    let mut at = 0;
    while at < line.len() {
        let (c, width) = char_at(line, at);
        let unit = chunk.character(c, &line[at..at + width]);
        match unit == last {
            true => same += 1,
            false => {
                if last != NONE {
                    chunk.add(last, same);
                }
                (last, same) = (unit, 1);
            }
        }
        if count {
            match chunk.wordy[unit as usize] {
                true => {
                    if letters == 0 {
                        word = at;
                    }
                    letters += 1;
                }
                false => {
                    if letters >= 2 {
                        *chunk.tokens.entry(&line[word..at]).or_default() += 1;
                    }
                    letters = 0;
                    if c == '\u{1b}' {
                        if let Some(escape) = csi_at(line, at) {
                            *chunk.tokens.entry(escape).or_default() += 1;
                        }
                    }
                }
            }
        }
        at += width;
    }
    if last != NONE {
        chunk.add(last, same);
    }
    if count && letters >= 2 {
        *chunk.tokens.entry(&line[word..]).or_default() += 1;
    }
}

/// Reads `line` into `chunk` as units, the words and escapes of `known` one each; `runs` is room
/// for its runs of units alike, which are added once the line is read.
fn read_known<'a>(
    line: &'a str,
    chunk: &mut Chunk<'a>,
    known: &Known<'a>,
    runs: &mut Vec<(u32, u64)>,
) {
    runs.clear();
    segments(
        line,
        true,
        |token| known.get(token),
        |c, text| chunk.character(c, text),
        |unit, n| runs.push((unit, n)),
    );
    for &(unit, n) in runs.iter() {
        chunk.add(unit, n);
    }
}

/// The words and escapes the chunks counted, each shard counted up on its own thread where there
/// are enough.
fn count_up<'a>(chunks: &[Chunk<'a>]) -> Tokens<'a> {
    let many = chunks.iter().flat_map(|chunk| &chunk.shards).map(HashMap::len).sum::<usize>();
    let shards: Vec<usize> = (0..SHARDS).collect();
    let shards = parallel::map_if(many >= parallel::WORTH_SPREADING, &shards, |&shard| {
        let mut all: HashMap<&'a str, u64> = HashMap::new();
        for chunk in chunks {
            for (&token, &count) in &chunk.shards[shard] {
                *all.entry(token).or_default() += count;
            }
        }
        all
    });
    Tokens { shards }
}

/// A text's lines read as characters, every unit one, and, where it may index, how often each of
/// its words and escapes comes: the first read of a fold by the text squeeze, and what the graph
/// of texts that may fold together is made of. Read once, a text's read serves both, and the reads
/// of several texts add up to what reading all their lines would be.
#[derive(Clone, Debug, Default)]
pub(crate) struct Read<'a> {
    pub(crate) scan: Scan<'a>,
    pub(crate) tokens: Tokens<'a>,
}

impl<'a> Read<'a> {
    /// `lines` read, their words and escapes counted when `count`. Given up past `deadline`.
    pub(crate) fn of(
        lines: &[&'a str],
        count: bool,
        deadline: Deadline,
    ) -> Result<Self, FoldError> {
        let (scan, tokens) = scan(lines, &Known::none(), count, deadline)?;
        Ok(Self { scan, tokens })
    }

    /// Each of `texts` read, its empty lines left out, all at once: words and escapes counted
    /// where they may `index`.
    pub(crate) fn each(texts: &[&'a str], index: bool) -> Vec<Self> {
        parallel::map(texts, |text| {
            let lines: Vec<&'a str> = text.split('\n').filter(|line| !line.is_empty()).collect();
            Self::of(&lines, index, Deadline::NONE).expect("no deadline to pass")
        })
    }

    /// What reading the lines of all of `reads`, one after another, would read: their characters
    /// numbered in the order the first of them has them, and their counts added up.
    pub(crate) fn sum(reads: &[&Read<'a>]) -> Self {
        let mut all = Scan::default();
        let mut numbers = CharTable::new();
        for read in reads {
            let renumbered = renumbered(&mut all, &mut numbers, &read.scan.units);
            for (at, &count) in read.scan.alone.iter().enumerate() {
                all.alone[renumbered[at] as usize] += count;
            }
            for (&(unit, n), &many) in &read.scan.runs {
                *all.runs.entry((renumbered[unit as usize], n)).or_default() += many;
            }
            all.lines += read.scan.lines;
        }
        let tokens: Vec<&Tokens<'a>> = reads.iter().map(|read| &read.tokens).collect();
        Self { scan: all, tokens: Tokens::sum(&tokens) }
    }
}

/// The numbers in `all` of `characters`, numbered in another scan: each one's number in `all`, as
/// `numbers` holds them, given one past the rest there where it is new.
fn renumbered<'a>(all: &mut Scan<'a>, numbers: &mut CharTable, characters: &[&'a str]) -> Vec<u32> {
    characters
        .iter()
        .map(|&text| {
            let c = text.chars().next().expect("a character");
            numbers.get(c).unwrap_or_else(|| {
                let number = all.units.len() as u32;
                numbers.insert(c, number);
                all.units.push(text);
                all.alone.push(0);
                number
            })
        })
        .collect()
}

/// The chunks' scans as one, their characters numbered in the order the lines first have them.
fn merge<'a>(chunks: Vec<Chunk<'a>>, known: &Known<'a>) -> Scan<'a> {
    let first = known.names.len();
    let mut all = Scan {
        units: known.names.clone(),
        alone: vec![0; first],
        runs: HashMap::default(),
        lines: 0,
    };
    let mut numbers = CharTable::new();
    for chunk in chunks {
        let renumbered = renumbered(&mut all, &mut numbers, &chunk.characters);
        let number = |unit: u32| match (unit as usize).checked_sub(first) {
            Some(at) => renumbered[at],
            None => unit,
        };
        for (at, &count) in chunk.alone.iter().enumerate() {
            all.alone[renumbered[at] as usize] += count;
        }
        for (&unit, &count) in &chunk.known {
            all.alone[unit as usize] += count;
        }
        for (&(unit, n), &many) in &chunk.runs {
            *all.runs.entry((number(unit), n)).or_default() += many;
        }
        all.lines += chunk.lines;
    }
    all
}

/// The character at byte `at` of `text`, and how many bytes it takes.
fn char_at(text: &str, at: usize) -> (char, usize) {
    match text.as_bytes()[at] {
        byte if byte < 0x80 => (byte as char, 1),
        _ => {
            let c = text[at..].chars().next().expect("at a character");
            (c, c.len_utf8())
        }
    }
}

/// Whether `c` is part of a word.
pub(crate) fn wordy(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Where the word that begins at byte `at` of `text` ends.
fn word_end(text: &str, mut at: usize) -> usize {
    while at < text.len() {
        let (c, width) = char_at(text, at);
        if !wordy(c) {
            break;
        }
        at += width;
    }
    at
}

/// The CSI sequence at byte `at` of `text`, if one is there: the character at `at`, then `[`,
/// parameter bytes, intermediate bytes, and a final byte. (An escape sequence begins with ESC;
/// what a code was told is one is found wherever it is.)
pub(crate) fn csi_at(text: &str, at: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    if bytes.get(at + 1) != Some(&b'[') {
        return None;
    }
    let mut end = at + 2;
    while bytes.get(end).is_some_and(|byte| (0x30..=0x3F).contains(byte)) {
        end += 1;
    }
    while bytes.get(end).is_some_and(|byte| (0x20..=0x2F).contains(byte)) {
        end += 1;
    }
    bytes.get(end).filter(|byte| (0x40..=0x7E).contains(*byte)).map(|_| &text[at..=end])
}

/// Each run of `text`'s units alike, in order: the unit's number and how many in a row. Its units
/// are each character, numbered by `character` (given the character and its text), but where
/// `tokens` is on, an escape or a whole word that `token` numbers is one unit: an escape where one
/// begins, and a word where one begins and not right after another unit that ends in a letter.
/// `token` is asked only of what could be one: an escape, or a word of two characters or more.
pub(crate) fn segments<'t>(
    text: &'t str,
    tokens: bool,
    token: impl Fn(&'t str) -> Option<u32>,
    mut character: impl FnMut(char, &'t str) -> u32,
    mut segment: impl FnMut(u32, u64),
) {
    let bytes = text.as_bytes();
    let (mut at, mut after_word) = (0, false);
    let (mut last, mut same) = (NONE, 0u64);
    while at < bytes.len() {
        let (c, width) = char_at(text, at);
        let mut found = None;
        if tokens {
            if let Some(escape) = csi_at(text, at) {
                let ends_in_letter = wordy(bytes[at + escape.len() - 1] as char);
                found = token(escape).map(|unit| (unit, escape.len(), ends_in_letter));
            }
            if found.is_none() && !after_word && wordy(c) {
                let end = word_end(text, at);
                if end - at > width {
                    found = token(&text[at..end]).map(|unit| (unit, end - at, true));
                }
            }
        }
        let (unit, len, ends_in_letter) = match found {
            Some(found) => found,
            None => (character(c, &text[at..at + width]), width, wordy(c)),
        };
        match unit == last {
            true => same += 1,
            false => {
                if last != NONE {
                    segment(last, same);
                }
                (last, same) = (unit, 1);
            }
        }
        after_word = ends_in_letter;
        at += len;
    }
    if last != NONE {
        segment(last, same);
    }
}
