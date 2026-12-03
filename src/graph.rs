//! Which texts have enough in common to fold together, as a graph: each text a node, holding its
//! keys as sets of bits, and two texts joined by an edge where their keys cross enough. A group is a
//! connected component: its texts are joined one to another, not each to all of the rest.
//!
//! A text's keys are what its unit would hold: the characters its table spells, those it is made
//! of, and the words and escapes its index would list. Every character and word of all the texts
//! has a number, the same for every text, so a text's keys are sets of bits, and what two texts
//! share is their sets ANDed, a few machine words whatever the texts' sizes. Two texts are joined
//! where what they share is at least a quarter of all the keys the two have (their Jaccard index):
//! chapters of one book share more than a third of theirs, one with another, where a chapter and
//! half a listing share less than a fifth, and two drawings in different scripts next to nothing.
//!
//! The graph only proposes: [`crate::parts::fold_grouped`] weighs each group by folding.

use crate::squeeze::text::{Tally, tokens, worth_a_symbol};
use std::collections::{BTreeMap, HashSet};

/// A set of keys, as bits: key `k` is bit `k % 64` of word `k / 64`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Keys(Vec<u64>);

impl Keys {
    /// No keys, with room for keys below `room`.
    fn with_room(room: usize) -> Self {
        Self(vec![0; room.div_ceil(64)])
    }

    fn insert(&mut self, key: usize) {
        self.0[key / 64] |= 1 << (key % 64);
    }

    /// How many keys it holds.
    pub(crate) fn len(&self) -> u32 {
        self.0.iter().map(|word| word.count_ones()).sum()
    }

    /// How many keys it shares with `other`: the two ANDed.
    pub(crate) fn shared(&self, other: &Keys) -> u32 {
        self.0.iter().zip(&other.0).map(|(a, b)| (a & b).count_ones()).sum()
    }
}

/// The groups among `nodes` that `joined` joins, one to another: the connected components of two
/// nodes or more, each in order, in the order of their first nodes. `joined` is asked once a pair.
pub(crate) fn components(
    nodes: &[usize],
    joined: impl Fn(usize, usize) -> bool,
) -> Vec<Vec<usize>> {
    // Each node's parent, by its place among `nodes`, up to its component's root.
    let mut parent: Vec<usize> = (0..nodes.len()).collect();
    fn root(parent: &mut [usize], mut at: usize) -> usize {
        while parent[at] != at {
            parent[at] = parent[parent[at]];
            at = parent[at];
        }
        at
    }
    for a in 0..nodes.len() {
        for b in a + 1..nodes.len() {
            let (ra, rb) = (root(&mut parent, a), root(&mut parent, b));
            if ra != rb && joined(nodes[a], nodes[b]) {
                parent[ra.max(rb)] = ra.min(rb);
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (at, &node) in nodes.iter().enumerate() {
        let root = root(&mut parent, at);
        groups.entry(root).or_default().push(node);
    }
    groups.into_values().filter(|group| group.len() > 1).collect()
}

/// The share of a text's characters a character must make up, at least, to be one of its keys: the
/// characters the text is made of, not those it has once or twice.
const CORE_SHARE: f64 = 0.01;

/// How often a word or escape must come in a text, at least, to be one of its keys.
const WORD_COUNT: u64 = 2;

/// The share of all the keys two texts have that they must share, at least, to be joined.
const JOINED: f64 = 0.25;

/// Texts as nodes: each one's keys.
pub(crate) struct Graph {
    /// The characters each text is made of.
    pub(crate) table: Vec<Keys>,
    /// The words and escapes each text has, of those worth a symbol among all the texts.
    pub(crate) index: Vec<Keys>,
}

impl Graph {
    /// The graph of `texts`, of their words and escapes too if they may `index`.
    pub(crate) fn of(texts: &[&str], index: bool) -> Self {
        let tallies: Vec<Tally<'_>> =
            texts.iter().map(|text| Tally::of(text, &HashSet::new())).collect();
        let counts: Vec<BTreeMap<&str, u64>> = match index {
            true => texts.iter().map(|text| tokens(text)).collect(),
            false => vec![BTreeMap::new(); texts.len()],
        };
        // Every key of any text, numbered: characters, and words worth a symbol among all.
        let mut chars: BTreeMap<&str, usize> = BTreeMap::new();
        for tally in &tallies {
            for unit in tally.units.keys() {
                let next = chars.len();
                chars.entry(unit).or_insert(next);
            }
        }
        let mut all: BTreeMap<&str, u64> = BTreeMap::new();
        for text in &counts {
            for (&token, &count) in text {
                *all.entry(token).or_default() += count;
            }
        }
        let words: BTreeMap<&str, usize> = all
            .into_iter()
            .filter(|&(token, count)| worth_a_symbol(token, count))
            .enumerate()
            .map(|(number, (token, _))| (token, number))
            .collect();
        let table = tallies
            .iter()
            .map(|tally| {
                let total: u64 = tally.units.values().sum();
                let mut keys = Keys::with_room(chars.len());
                for (unit, &count) in &tally.units {
                    if count as f64 >= CORE_SHARE * total as f64 {
                        keys.insert(chars[unit]);
                    }
                }
                keys
            })
            .collect();
        let index = counts
            .iter()
            .map(|text| {
                let mut keys = Keys::with_room(words.len());
                for (token, &count) in text {
                    if let (Some(&number), true) = (words.get(token), count >= WORD_COUNT) {
                        keys.insert(number);
                    }
                }
                keys
            })
            .collect();
        Self { table, index }
    }

    /// Whether texts `a` and `b` share enough keys to be joined: at least a quarter of all the
    /// keys the two have between them.
    pub(crate) fn joined(&self, a: usize, b: usize) -> bool {
        let table = self.table[a].shared(&self.table[b]);
        let index = self.index[a].shared(&self.index[b]);
        let all = self.table[a].len() + self.table[b].len() - table
            + self.index[a].len()
            + self.index[b].len()
            - index;
        all > 0 && (table + index) as f64 >= JOINED * all as f64
    }

    /// The groups among the texts at `among`: the connected components of their graph, two texts or
    /// more each, in order, in the order of their first texts.
    pub(crate) fn groups(&self, among: &[usize]) -> Vec<Vec<usize>> {
        components(among, |a, b| self.joined(a, b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example(name: &str) -> String {
        let path = format!("{}/examples/data/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(path).expect("an example")
    }

    fn chapter(n: usize) -> String {
        example(&format!("biblical_text_multiple/chapter_{n:02}.txt"))
    }

    /// The listing, cut in two halves of its rows.
    fn listing_halves() -> [String; 2] {
        let listing = example("steam-games-excerpt.tsv");
        let rows: Vec<&str> = listing.lines().collect();
        let half = rows.len() / 2;
        [rows[..half].join("\n") + "\n", rows[half..].join("\n") + "\n"]
    }

    fn groups_of(texts: &[String]) -> Vec<Vec<usize>> {
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let all: Vec<usize> = (0..texts.len()).collect();
        Graph::of(&texts, true).groups(&all)
    }

    /// What two sets of keys share is the two ANDed, counted.
    #[test]
    fn what_two_sets_of_keys_share_is_them_anded() {
        let (mut a, mut b) = (Keys::with_room(200), Keys::with_room(200));
        for key in [0, 3, 64, 130, 199] {
            a.insert(key);
        }
        for key in [3, 65, 130, 199] {
            b.insert(key);
        }
        assert_eq!((a.len(), b.len(), a.shared(&b), b.shared(&a)), (5, 4, 3, 3));
    }

    /// A group is joined one to another, not each to all: a chain is one group, and nodes joined
    /// to none are in none.
    #[test]
    fn a_group_is_its_nodes_joined_one_to_another() {
        let edges = [(0, 1), (1, 2), (4, 5)];
        let joined = |a: usize, b: usize| edges.contains(&(a.min(b), a.max(b)));
        assert_eq!(components(&[0, 1, 2, 3, 4, 5], joined), [vec![0, 1, 2], vec![4, 5]]);
        assert_eq!(components(&[0, 2, 3], joined), Vec::<Vec<usize>>::new(), "without 1");
    }

    /// Two chapters of Genesis share their characters and their words, and are joined; drawings,
    /// in scripts of their own, are joined to neither, nor to each other.
    #[test]
    fn two_chapters_are_joined_and_drawings_are_not() {
        let drawings = [
            example("long_ascii_anime_postergirl.txt"),
            example("small_braille_kirino.txt"),
            example("small_filled_blocks_miku.txt"),
        ];
        for (a, b) in [(0, 1), (0, 2), (1, 2)] {
            let texts = [chapter(1), chapter(2), drawings[a].clone(), drawings[b].clone()];
            assert_eq!(groups_of(&texts), [vec![0, 1]], "drawings {a} and {b}");
        }
        assert_eq!(groups_of(&drawings), Vec::<Vec<usize>>::new());
    }

    /// Chapters of a book and halves of a listing are two groups, though the chapters and the
    /// listing share letters: what they share is too little of what they have.
    #[test]
    fn texts_of_two_kinds_are_two_groups() {
        let [first, second] = listing_halves();
        let mut texts: Vec<String> = (1..=4).map(chapter).collect();
        texts.extend([first, second, example("small_braille_kirino.txt")]);
        assert_eq!(groups_of(&texts), [vec![0, 1, 2, 3], vec![4, 5]]);
    }

    /// All of Genesis's chapters are one group, every one joined to some other.
    #[test]
    fn all_of_genesis_is_one_group() {
        let texts: Vec<String> = (1..=50).map(chapter).collect();
        assert_eq!(groups_of(&texts), [(0..50).collect::<Vec<_>>()]);
    }
}
