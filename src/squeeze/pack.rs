//! The pack squeeze: each character as its place among the characters the file uses, in just the
//! bits that many choices need. Ten digits take 3.32 bits a character instead of a byte.
//!
//! A line is one number in the base of the character count, read from its last character to its
//! first, with a 1 above it so its length needs no saying: `1·Nⁿ + cₙ₋₁·Nⁿ⁻¹ + … + c₀`. That is
//! within a bit of the least any spelling can take. It is written least significant bit first, so
//! the zeros an alphabet adds to fill its last character are zeros above the number, changing
//! nothing. A long line is cut into segments of [`SEGMENT`] characters (written at a fixed width,
//! their count first) so the arithmetic stays linear.
//!
//! The characters themselves are the table, in code point order. Unlike a Huffman code, it changes
//! only when a character the file never had arrives, so a line folds the same until then.

use super::{Body, Line, Squeezed};
use crate::bignum::Nat;
use crate::bits::{BitReader, BitWriter, Bits};
use crate::container::{self, Folded};
use crate::deadline::Deadline;
use crate::error::UnfoldError;
use crate::escape::{escape, unescape};
use crate::parallel;
use std::collections::{BTreeSet, HashMap};

/// Characters in a full segment of a long line.
const SEGMENT: usize = 256;

/// `text`, each line packed alone, on every core: the characters it uses gathered a chunk of
/// lines at a time, a set the same however the lines were cut, and then each line packed by them.
pub(crate) fn squeeze(text: &str) -> Squeezed {
    let lines: Vec<&str> = text.split('\n').collect();
    let used = parallel::map(&parallel::chunks(&lines), |range| {
        let (mut ascii, mut rest) = ([false; 128], BTreeSet::new());
        for c in lines[range.clone()].iter().flat_map(|line| line.chars()) {
            match c.is_ascii() {
                true => ascii[c as usize] = true,
                false => {
                    rest.insert(c);
                }
            }
        }
        let ascii = (0..128u8).filter(|&byte| ascii[byte as usize]).map(char::from);
        ascii.chain(rest).collect::<Vec<char>>()
    });
    let chars: Vec<char> =
        used.into_iter().flatten().collect::<BTreeSet<char>>().into_iter().collect();
    let places = Places::of(&chars);
    let base = chars.len().max(2) as u64;
    let width = segment_width(base);
    let body = parallel::each_line(&lines, Deadline::NONE, |line| match line.is_empty() {
        true => Line::Empty,
        false => {
            let digits: Vec<u64> = line.chars().map(|c| places.of_char(c)).collect();
            Line::Bits(pack(&digits, base, width))
        }
    });
    let body = body.expect("no deadline to pass");
    let mut tables = vec!["=== characters ===".to_string()];
    tables.extend(chars.iter().map(|c| escape(&c.to_string())));
    Squeezed { options: Vec::new(), tables: super::Tables::Lines(tables), body: Body::Lines(body) }
}

/// Each character's place among the characters a text uses: an ASCII one's, as most are, by its
/// code, any other's by a map.
struct Places {
    ascii: [u64; 128],
    rest: HashMap<char, u64>,
}

impl Places {
    /// The places of `chars`, the characters a text uses, in order.
    fn of(chars: &[char]) -> Places {
        let mut places = Places { ascii: [0; 128], rest: HashMap::new() };
        for (at, &c) in chars.iter().enumerate() {
            match c.is_ascii() {
                true => places.ascii[c as usize] = at as u64,
                false => {
                    places.rest.insert(c, at as u64);
                }
            }
        }
        places
    }

    /// The place of `c`, one of the text's characters.
    fn of_char(&self, c: char) -> u64 {
        match c.is_ascii() {
            true => self.ascii[c as usize],
            false => self.rest[&c],
        }
    }
}

/// As many digits of a base as a `u64` holds, and the base to that power: a number gives up that
/// many digits in one division by the power, which then come apart in a word.
struct Word {
    digits: usize,
    power: u64,
}

impl Word {
    fn of(base: u64) -> Word {
        let (mut digits, mut power) = (1, base);
        while let Some(next) = power.checked_mul(base) {
            (digits, power) = (digits + 1, next);
        }
        Word { digits, power }
    }
}

/// The bits a full segment takes: enough for `base^SEGMENT - 1`.
fn segment_width(base: u64) -> usize {
    let mut largest = Nat::power(base, SEGMENT);
    largest.decrement();
    largest.bit_len()
}

fn pack(digits: &[u64], base: u64, width: usize) -> Bits {
    let full = digits.len() / SEGMENT;
    let mut writer = BitWriter::new();
    writer.gamma(full as u64 + 1);
    for segment in digits.chunks(SEGMENT).take(full) {
        let mut number = Nat::zero();
        for &digit in segment.iter().rev() {
            number.mul_add(base, digit);
        }
        write_lsb_first(&mut writer, &number, width);
    }
    let mut number = Nat::one();
    for &digit in digits[full * SEGMENT..].iter().rev() {
        number.mul_add(base, digit);
    }
    write_lsb_first(&mut writer, &number, number.bit_len());
    writer.finish()
}

fn write_lsb_first(writer: &mut BitWriter, number: &Nat, width: usize) {
    for index in 0..width {
        writer.bit(number.bit(index));
    }
}

/// The number `width` bits make, the least significant first, as [`write_lsb_first`] wrote them:
/// read a limb at a time, each turned around, as the reader gives the first bit it reads highest.
fn read_lsb_first(reader: &mut BitReader<'_>, width: usize) -> Option<Nat> {
    let mut limbs = Vec::with_capacity(width.div_ceil(64));
    for start in (0..width).step_by(64) {
        let count = (width - start).min(64) as u32;
        limbs.push(reader.read(count)?.reverse_bits() >> (64 - count));
    }
    Some(Nat::from_limbs(limbs))
}

/// The digits `bits` pack, given to `each` in order as they come off, so that none is kept: refused
/// with `no_line()` where the bits pack no line a fold writes, or as `each` refuses a digit.
///
/// They come off a [`Word`] of them at a time: one division of the number, which takes as long as
/// the number is long, leaves as many digits as a `u64` holds, and those come apart in the word. A
/// division for each digit took catalogames' listing, folded by pack, 10.7 s to unfold.
fn unpack<E>(
    bits: &Bits,
    base: u64,
    width: usize,
    no_line: impl Fn() -> E,
    mut each: impl FnMut(u64) -> Result<(), E>,
) -> Result<(), E> {
    let word = Word::of(base);
    // The digits left over in a segment once its words have come off, and what they divide by.
    let last = SEGMENT % word.digits;
    let last_power = base.pow(last as u32);
    let mut reader = bits.reader();
    let full = reader.gamma().ok_or_else(&no_line)? - 1;
    for _ in 0..full {
        let mut number = read_lsb_first(&mut reader, width).ok_or_else(&no_line)?;
        for _ in 0..SEGMENT / word.digits {
            digits_off(&mut number, base, word.digits, word.power, &mut each)?;
        }
        digits_off(&mut number, base, last, last_power, &mut each)?;
        if !number.is_zero() {
            return Err(no_line());
        }
    }
    let rest = reader.remaining();
    let mut number = read_lsb_first(&mut reader, rest).ok_or_else(&no_line)?;
    // Digits come off until the 1 that marks the line's length is all that is left: a word of them
    // at a time while it is at least the word's power, as it is while a word of digits lies below
    // the 1, then one at a time. Anything else left below the base was never written by a fold:
    // dividing it would give zeros forever. Above the base, a word of digits comes off as each
    // would one at a time, nothing refused in between.
    while !number.below(word.power) {
        digits_off(&mut number, base, word.digits, word.power, &mut each)?;
    }
    while !number.is_one() {
        if number.below(base) {
            return Err(no_line());
        }
        each(number.div_rem(base))?;
    }
    Ok(())
}

/// Gives `count` digits off the bottom of `number`, the least significant first, to `each`: in
/// one division by `power`, `base` to the power `count`, which a `u64` holds. None for no count.
fn digits_off<E>(
    number: &mut Nat,
    base: u64,
    count: usize,
    power: u64,
    each: &mut impl FnMut(u64) -> Result<(), E>,
) -> Result<(), E> {
    if count == 0 {
        return Ok(());
    }
    let mut digits = number.div_rem(power);
    for _ in 0..count {
        each(digits % base)?;
        digits /= base;
    }
    Ok(())
}

/// What a folded file of pack holds: refused at the line that would take it past `limit` bytes,
/// before that line is made. On every core, as each line is packed on its own.
pub(crate) fn unsqueeze(folded: &Folded<'_>, limit: usize) -> Result<Vec<u8>, UnfoldError> {
    let sections = container::sections(&folded.tables);
    let lines = sections.iter().find(|(name, _)| *name == "characters").map(|(_, lines)| lines);
    let lines =
        lines.ok_or(UnfoldError::Table { line: 1, problem: "no characters section".into() })?;
    let mut chars = Vec::with_capacity(lines.len());
    for line in lines {
        let problem = |problem: String| UnfoldError::Table { line: line.number, problem };
        let text = unescape(line.text).map_err(problem)?;
        let mut letters = text.chars();
        match (letters.next(), letters.next()) {
            (Some(c), None) => chars.push(c),
            _ => return Err(problem(format!("`{}` is not one character", line.text))),
        }
    }
    let base = chars.len().max(2) as u64;
    let width = segment_width(base);
    let out = super::unfold_lines(folded, limit, |range, out: &mut String, limit| {
        for at in range {
            let line = &folded.body[at];
            if at > 0 {
                super::newline_fits(out.len(), line, limit)?;
                out.push('\n');
            }
            if line.text.is_empty() {
                continue;
            }
            let bits = super::bits_of(folded, line)?;
            let no_line = || super::corrupt(line, "these bits pack no line");
            unpack(&bits, base, width, no_line, |digit| {
                let past = || super::corrupt(line, "a character past the table");
                let c = *chars.get(digit as usize).ok_or_else(past)?;
                if c.len_utf8() > limit - out.len() {
                    return Err(super::too_large(line, limit));
                }
                out.push(c);
                Ok(())
            })?;
        }
        Ok(())
    })?;
    Ok(out.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The digits `bits` pack, all of them, or `None` where they pack no line.
    fn unpacked(bits: &Bits, base: u64, width: usize) -> Option<Vec<u64>> {
        let (digits, packed) = word_at_a_time(bits, base, width);
        packed.then_some(digits)
    }

    /// Every digit [`unpack`] gives `each`, those before a refusal too, and whether the bits
    /// packed a line.
    fn word_at_a_time(bits: &Bits, base: u64, width: usize) -> (Vec<u64>, bool) {
        let mut digits = Vec::new();
        let each = |digit| {
            digits.push(digit);
            Ok(())
        };
        let packed = unpack(bits, base, width, || (), each).is_ok();
        (digits, packed)
    }

    /// How the digits came off before they came off a word at a time, kept to hold that way to
    /// it: the number divided once for each digit, its bits read one at a time. Every digit that
    /// came off, those before a refusal too, and whether the bits packed a line.
    fn one_at_a_time(bits: &Bits, base: u64, width: usize) -> (Vec<u64>, bool) {
        fn read(reader: &mut BitReader<'_>, width: usize) -> Option<Nat> {
            let mut number = Nat::zero();
            for index in 0..width {
                if reader.bit()? {
                    number.set_bit(index);
                }
            }
            Some(number)
        }
        fn digits_of(bits: &Bits, base: u64, width: usize, digits: &mut Vec<u64>) -> Option<()> {
            let mut reader = bits.reader();
            let full = reader.gamma()? - 1;
            for _ in 0..full {
                let mut number = read(&mut reader, width)?;
                for _ in 0..SEGMENT {
                    digits.push(number.div_rem(base));
                }
                if !number.is_zero() {
                    return None;
                }
            }
            let rest = reader.remaining();
            let mut number = read(&mut reader, rest)?;
            while !number.is_one() {
                if number.below(base) {
                    return None;
                }
                digits.push(number.div_rem(base));
            }
            Some(())
        }
        let mut digits = Vec::new();
        let packed = digits_of(bits, base, width, &mut digits).is_some();
        (digits, packed)
    }

    /// splitmix64: numbers enough like chance for a test, the same every run.
    fn chance(seed: &mut u64) -> u64 {
        *seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = *seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Bases a word holds from 63 digits of to one: those around a byte, a few thousand
    /// characters, all of Unicode, and past what pack's characters reach, where a word holds two
    /// of them, or one. 200 and 10,000 put a whole number of words in a segment.
    const BASES: [u64; 20] = [
        2,
        3,
        10,
        94,
        200,
        255,
        256,
        257,
        300,
        1000,
        3000,
        10_000,
        65_535,
        65_536,
        1_114_112,
        3_000_000,
        (1 << 32) - 1,
        1 << 32,
        (1 << 32) + 1,
        u64::MAX,
    ];

    /// The digits come off a word at a time as they did one at a time, in every base, on lines
    /// of every length around a word of digits and around a segment, the largest digits and
    /// zeros too.
    #[test]
    fn digits_come_off_a_word_at_a_time_as_they_did_one_at_a_time() {
        let mut seed = 7;
        for base in BASES {
            let (width, word) = (segment_width(base), Word::of(base).digits);
            let lengths = [0, 1, word - 1, word, word + 1, SEGMENT - 1, SEGMENT, SEGMENT + 1];
            let lengths = lengths.into_iter().chain([SEGMENT + word, 2 * SEGMENT + word - 1]);
            for len in lengths.chain([3 * SEGMENT]) {
                let random: Vec<u64> = (0..len).map(|_| chance(&mut seed) % base).collect();
                for digits in [random, vec![base - 1; len], vec![0; len]] {
                    let bits = pack(&digits, base, width);
                    let expected = (digits.clone(), true);
                    assert_eq!(one_at_a_time(&bits, base, width), expected, "{base}, {len}");
                    assert_eq!(word_at_a_time(&bits, base, width), expected, "{base}, {len}");
                }
            }
        }
    }

    /// Bits no fold wrote, a bit turned over, cut short, run on or made up, are refused a word at
    /// a time where they were one at a time, after the same digits; or read as the same digits.
    #[test]
    fn damaged_bits_are_refused_where_they_were_after_the_same_digits() {
        let mut seed = 11;
        for base in [2, 3, 10, 200, 300, 3000, 65_536, (1 << 32) + 1] {
            let width = segment_width(base);
            for trial in 0..80 {
                let len = (chance(&mut seed) % (3 * SEGMENT as u64 + 2)) as usize;
                let digits: Vec<u64> = (0..len).map(|_| chance(&mut seed) % base).collect();
                let packed = pack(&digits, base, width);
                let mut writer = BitWriter::new();
                let mut reader = packed.reader();
                let turned = (chance(&mut seed) % packed.len().max(1) as u64) as usize;
                let bits = match trial % 4 {
                    0 => {
                        while let Some(bit) = reader.bit() {
                            writer.bit(bit != (writer.len() == turned));
                        }
                        writer.finish()
                    }
                    1 => packed.prefix(turned),
                    2 => {
                        while let Some(bit) = reader.bit() {
                            writer.bit(bit);
                        }
                        let more = 1 + (chance(&mut seed) % 64) as u32;
                        writer.write(chance(&mut seed) >> (64 - more), more);
                        writer.finish()
                    }
                    _ => {
                        let bytes = (0..turned / 8 + 1).map(|_| chance(&mut seed) as u8).collect();
                        Bits::from_bytes(bytes)
                    }
                };
                let old = one_at_a_time(&bits, base, width);
                assert_eq!(word_at_a_time(&bits, base, width), old, "{base}, trial {trial}");
            }
        }
    }

    /// A full segment's digits come off a word of them at a time: base 300 puts seven in a word,
    /// so a segment of 256 takes 37 divisions of the number it is, where one for each digit took
    /// catalogames' listing, folded by pack, 10.7 s to unfold.
    #[test]
    fn a_segment_comes_apart_in_a_division_for_each_word_of_digits() {
        let digits: Vec<u64> = (0..SEGMENT as u64).map(|i| (i * 37 + 11) % 300).collect();
        let width = segment_width(300);
        let bits = pack(&digits, 300, width);
        let divisions = || crate::bignum::DIVISIONS.with(std::cell::Cell::get);
        let before = divisions();
        assert_eq!(unpacked(&bits, 300, width).unwrap(), digits);
        let made = divisions() - before;
        assert!(made <= SEGMENT.div_ceil(7), "{made} divisions for a segment");
    }

    #[test]
    fn digits_pack_close_to_their_three_and_a_third_bits() {
        let digits: Vec<u64> = (0..1000u64).map(|i| (i * 7 + i / 3) % 10).collect();
        let width = segment_width(10);
        let bits = pack(&digits, 10, width);
        assert!(bits.len() <= 3322 + 1 + 3 * 8 + 4, "{} bits for 1000 digits", bits.len());
        assert_eq!(unpacked(&bits, 10, width).unwrap(), digits);
    }

    #[test]
    fn every_length_around_a_segment_reads_back() {
        let width = segment_width(3);
        for len in [1, 2, SEGMENT - 1, SEGMENT, SEGMENT + 1, 2 * SEGMENT, 3 * SEGMENT + 7] {
            let digits: Vec<u64> = (0..len as u64).map(|i| i % 3).collect();
            let mut bits = pack(&digits, 3, width);
            assert_eq!(unpacked(&bits, 3, width).unwrap(), digits, "{len}");
            // An alphabet's zeros on the end change nothing.
            let mut writer = BitWriter::new();
            let mut reader = bits.reader();
            while let Some(bit) = reader.bit() {
                writer.bit(bit);
            }
            writer.write(0, 13);
            bits = writer.finish();
            assert_eq!(unpacked(&bits, 3, width).unwrap(), digits, "{len}, padded");
        }
    }

    #[test]
    fn a_number_that_doesnt_end_in_its_marking_one_is_refused() {
        for damaged in [0u64, 5, 9] {
            let mut writer = BitWriter::new();
            writer.gamma(1);
            writer.write(damaged.reverse_bits() >> 60, 4);
            assert_eq!(unpacked(&writer.finish(), 10, segment_width(10)), None, "{damaged}");
        }
    }

    /// A text of many chunks packs on every core as it would on one: its characters, gathered a
    /// chunk at a time, are the whole text's, those only its first or last chunk uses too, and
    /// each line packs alone by them.
    #[test]
    fn a_text_of_many_chunks_packs_as_on_one_core() {
        let mut text = "only at the start: ☃\n".to_string();
        for n in 0..40_000u32 {
            let rare = char::from_u32(0x4e00 + n % 3000).unwrap();
            text.push_str(&format!("{n} {}{rare}\n", "ab".repeat(n as usize % 9)));
        }
        text.push_str("only at the end: 𝄞");
        let lines: Vec<&str> = text.split('\n').collect();
        assert!(parallel::chunks(&lines).len() > 2);
        // One core's way: the characters of the whole text at once, then each line.
        let chars: Vec<char> =
            text.chars().filter(|&c| c != '\n').collect::<BTreeSet<char>>().into_iter().collect();
        let place: HashMap<char, u64> =
            chars.iter().enumerate().map(|(at, &c)| (c, at as u64)).collect();
        let base = chars.len() as u64;
        let squeezed = squeeze(&text);
        let mut table = vec!["=== characters ===".to_string()];
        table.extend(chars.iter().map(|c| escape(&c.to_string())));
        assert!(matches!(&squeezed.tables, super::super::Tables::Lines(lines) if *lines == table));
        let Body::Lines(body) = &squeezed.body else { unreachable!() };
        assert_eq!(body.len(), lines.len());
        for (line, packed) in lines.iter().zip(body) {
            match packed {
                Line::Empty => assert!(line.is_empty()),
                Line::Bits(bits) => {
                    let digits: Vec<u64> = line.chars().map(|c| place[&c]).collect();
                    assert_eq!(bits, &pack(&digits, base, segment_width(base)), "{line}");
                }
                _ => panic!("pack packs every line"),
            }
        }
    }

    #[test]
    fn a_line_of_one_repeated_character_still_counts_its_length() {
        let squeezed = squeeze("aaaa\naa");
        let Body::Lines(lines) = squeezed.body else { unreachable!() };
        let Line::Bits(bits) = &lines[0] else { unreachable!() };
        assert_eq!(unpacked(bits, 2, segment_width(2)).unwrap(), [0, 0, 0, 0]);
    }
}
