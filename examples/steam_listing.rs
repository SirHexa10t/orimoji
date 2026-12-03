//! catalogames' listing of Steam's catalogue, folded as a table: each column in a model chosen for
//! it, each row still a line of its own, its common values listed in the `.ori`'s unit, and a new
//! sweep folded with the old unit so only the rows that changed change. The listing is spelled
//! out, as `tools/steam_uncompressed.py` writes catalogames' own packed file.
//!
//! ```sh
//! cargo run --release --example steam_listing
//! python3 tools/steam_uncompressed.py ../catalogames > /tmp/steam-games.tsv
//! cargo run --release --example steam_listing -- /tmp/steam-games.tsv
//! ```

use orimoji::{Alphabet, Fold, Squeeze, TableOptions};
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).unwrap_or_else(|| {
        concat!(env!("CARGO_MANIFEST_DIR"), "/examples/data/steam-games-excerpt.tsv").into()
    });
    let listing = std::fs::read_to_string(&path)?;
    println!("{path}: {} bytes, {} lines\n", listing.len(), listing.lines().count());

    let how = Fold::new(Squeeze::Table(TableOptions::default()), Alphabet::Base64Url).indexed();
    let started = Instant::now();
    let folded = orimoji::fold(listing.as_bytes(), &how)?;
    let folding = started.elapsed();
    let started = Instant::now();
    assert_eq!(orimoji::unfold(&folded.text, None)?, listing.as_bytes());
    println!(
        "table squeeze into base64url: an .ori of {} bytes, {:.0}% of the listing, its unit \
         listing {} values; folded in {folding:.2?}, unfolded in {:.2?}",
        folded.text.len(),
        100.0 * folded.text.len() as f64 / listing.len() as f64,
        folded.indexing.index().map_or(0, |index| index.len()),
        started.elapsed(),
    );

    // The model each column got, from the same fold with its tables kept readable, which only a
    // folded file can: an .ori folds its unit whole.
    let readable = orimoji::fold(listing.as_bytes(), &Fold { readable: true, ..how.clone() })?;
    let names = listing.lines().next().unwrap_or_default().trim_start_matches("# ").split('\t');
    let models = readable.text.lines().filter_map(|line| line.strip_prefix("column\t"));
    println!("\ncolumn models:");
    for (name, model) in names.zip(models) {
        let model = model.split_once('\t').map_or(model, |(_, model)| model).replace('\t', " ");
        println!("  {name:<16} {model}");
    }

    // A later sweep: one game got a review. Folded with the old unit, one line changes.
    let mut rows: Vec<String> = listing.lines().map(str::to_string).collect();
    let row = rows.iter().position(|row| !row.starts_with('#')).expect("a row") + 3;
    let mut cells: Vec<String> = rows[row].split('\t').map(str::to_string).collect();
    cells[4] = (cells[4].parse::<u64>().unwrap_or(0) + 1).to_string();
    rows[row] = cells.join("\t");
    let swept = rows.join("\n") + "\n";
    let after = orimoji::fold_using_data_of(swept.as_bytes(), &folded.text, None, &how)?;
    assert_eq!(orimoji::unfold(&after, None)?, swept.as_bytes());
    let changed = folded.text.lines().zip(after.lines()).filter(|(a, b)| a != b).count();
    println!("\none more review for app {}: {changed} folded line changed", cells[0]);
    Ok(())
}
