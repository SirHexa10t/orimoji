//! Several texts folded three ways, as `.ori` files: all together, sharing one unit kept once in
//! an `.orinv`; each alone, with a unit of its own; and grouped, as orimoji folds files given
//! together: those with enough in common share a unit, a group of them each, and each of the rest
//! folds alone. By default, Genesis a chapter a file, whose chapters spell much the same, the
//! listing cut in two, and two drawings among them, which share nothing.
//!
//! ```sh
//! cargo run --release --example folded_together
//! cargo run --release --example folded_together -- a.txt b.txt c.txt
//! ```

use orimoji::parts::{self, Member};
use orimoji::{Alphabet, ori};
use std::path::Path;

/// The kind of `.ori` the text squeeze writes, which all of these are.
const TEXT: ori::Kind = ori::Kind::Text;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut paths: Vec<String> = std::env::args().skip(1).collect();
    if paths.is_empty() {
        let data = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/data");
        paths =
            (1..=50).map(|n| format!("{data}/biblical_text_multiple/chapter_{n:02}.txt")).collect();
        paths.insert(20, format!("{data}/small_braille_kirino.txt"));
        paths.push(format!("{data}/long_ascii_anime_postergirl.txt"));
    }
    let mut texts: Vec<String> =
        paths.iter().map(std::fs::read_to_string).collect::<Result<_, _>>()?;
    if std::env::args().len() == 1 {
        // The listing, cut in two: halves of one table, which share their index and code.
        let listing = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/data/steam-games-excerpt.tsv");
        let listing = std::fs::read_to_string(listing)?;
        let rows: Vec<&str> = listing.lines().collect();
        for (half, part) in rows.chunks(rows.len().div_ceil(2)).enumerate() {
            paths.push(format!("steam-games-excerpt.tsv, half {}", half + 1));
            texts.push(part.join("\n") + "\n");
        }
    }
    let alphabet = Alphabet::Base64Url;
    // Named as the command line names it, after the first file's folder, beside the files.
    let first = Path::new(&paths[0]).canonicalize()?;
    let folder = first.parent().and_then(Path::file_name).unwrap_or_default().to_string_lossy();
    let name = format!("{folder}{}", ori::UNIT_SUFFIX);

    let start = std::time::Instant::now();
    let together = parts::fold_together(&texts, alphabet, true);
    let together_took = start.elapsed();
    let together_size = ori::unit_file(TEXT, &together.unit, alphabet).len()
        + together
            .lines
            .iter()
            .map(|lines| ori::apart(TEXT, lines, &name, &together.unit, alphabet).len())
            .sum::<usize>();
    let alone: Vec<usize> = texts
        .iter()
        .map(|text| {
            let folded = parts::fold(text, alphabet, true);
            ori::whole(TEXT, &folded.lines, &folded.unit, alphabet).len()
        })
        .collect();

    let start = std::time::Instant::now();
    let overheads = orimoji::parts::Overheads {
        alone: ori::whole(TEXT, &[], &together.unit, alphabet).len() - together.unit.size(),
        sharing: ori::apart(TEXT, &[], &name, &together.unit, alphabet).len(),
        shared_unit: ori::unit_file(TEXT, &together.unit, alphabet).len() - together.unit.size(),
    };
    let grouped = parts::fold_grouped(&texts, alphabet, true, overheads);
    let took = start.elapsed();
    // Each group's .orinv, named as the command line names those in one folder.
    let names: Vec<String> = (0..grouped.units.len())
        .map(|group| match group {
            0 => name.clone(),
            group => format!("{folder}-{}{}", group + 1, ori::UNIT_SUFFIX),
        })
        .collect();
    let mut grouped_size: usize =
        grouped.units.iter().map(|unit| ori::unit_file(TEXT, unit, alphabet).len()).sum();
    for ((path, member), alone) in paths.iter().zip(&grouped.texts).zip(&alone) {
        let file = path.rsplit('/').next().unwrap_or(path);
        let (way, size) = match member {
            Member::Sharing { group, lines } => {
                let file =
                    ori::apart(TEXT, lines, &names[*group], &grouped.units[*group], alphabet);
                (format!("in {}", names[*group]), file.len())
            }
            Member::Alone(folded) => {
                ("alone".to_string(), ori::whole(TEXT, &folded.lines, &folded.unit, alphabet).len())
            }
        };
        grouped_size += size;
        println!("{file}: {way}, {size} bytes; alone, {alone}");
    }
    let sharing =
        grouped.texts.iter().filter(|member| matches!(member, Member::Sharing { .. })).count();
    println!(
        "\n{} texts: together, {together_size} bytes; each alone, {}; grouped, {grouped_size}, \
         {sharing} of them in {} ({took:.0?} to group, {together_took:.0?} together)",
        texts.len(),
        alone.iter().sum::<usize>(),
        match grouped.units.len() {
            1 => "1 group".to_string(),
            groups => format!("{groups} groups"),
        },
    );
    Ok(())
}
