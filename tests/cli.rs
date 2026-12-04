//! The `orimoji` binary, run the way a person or a script would.

use orimoji::{Alphabet, Fold, Squeeze, TableOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Runs orimoji with `args` and `stdin`: whether it succeeded, its output, and what it said.
fn orimoji(args: &[&str], stdin: &[u8]) -> (bool, Vec<u8>, String) {
    orimoji_in(Path::new("."), args, stdin)
}

/// Runs orimoji in the folder `dir`, as [`orimoji`] does.
fn orimoji_in(dir: &Path, args: &[&str], stdin: &[u8]) -> (bool, Vec<u8>, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_orimoji"))
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary runs");
    // A run refused before it reads its input may be gone before the input is written: what it
    // said tells why.
    let written = child.stdin.take().expect("piped").write_all(stdin);
    if let Err(error) = written {
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe, "stdin takes it: {error}");
    }
    let out = child.wait_with_output().expect("it finishes");
    (out.status.success(), out.stdout, String::from_utf8_lossy(&out.stderr).into_owned())
}

/// A folder of this test's own, empty.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("orimoji-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a temporary folder");
    dir
}

/// A path as an argument.
fn arg(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 path")
}

const LISTING: &[u8] = b"# app_id\tname\tdevs\n10\tCounter-Strike\tValve\n20\tTeam Fortress Classic\tValve\n50\tHalf-Life: Opposing Force\tGearbox Software\n";

/// Two short texts, much alike.
const NOTES: [&str; 2] = [
    "the cat sat on the mat\nthe dog sat on the log\n",
    "the cat ran to the mat\nthe dog ran to the log\n",
];

/// The example at `examples/data/<name>`.
fn example(name: &str) -> String {
    let path = format!("{}/examples/data/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).expect("an example")
}

/// Chapter `n` of Genesis.
fn chapter(n: usize) -> String {
    example(&format!("biblical_text_multiple/chapter_{n:02}.txt"))
}

/// A table of `300` rows, numbered from `offset`, of three studios.
fn rows(offset: usize) -> String {
    (0..300)
        .map(|i| format!("{}\t{}\n", i + offset, ["Valve", "Gearbox Software", "Bethesda"][i % 3]))
        .collect()
}

#[test]
fn whatever_is_folded_on_the_command_line_unfolds_there() {
    for squeeze in ["auto", "none", "pack", "text", "table", "deflate", "zstd"] {
        for alphabet in ["base64url", "two-byte", "cjk"] {
            let (ok, folded, said) =
                orimoji(&["fold", "-q", "-s", squeeze, "-a", alphabet], LISTING);
            assert!(ok, "{squeeze} {alphabet}: {said}");
            assert!(said.is_empty(), "--quiet says nothing");
            let (ok, back, said) = orimoji(&["unfold"], &folded);
            assert!(ok, "{squeeze} {alphabet}: {said}");
            assert_eq!(back, LISTING, "{squeeze} {alphabet}");
        }
    }
}

#[test]
fn a_fold_says_on_standard_error_how_it_went() {
    let (ok, _, said) = orimoji(&["fold", "-s", "table"], LISTING);
    assert!(ok);
    assert!(said.contains("folded into") && said.contains("table into base64url"), "{said}");
}

/// Folded with the data of an earlier fold, its tables (or, for the text squeeze, its unit), a
/// text changed in one line folds into a file changed in one line.
#[test]
fn folding_with_an_earlier_folds_data_changes_only_the_lines_that_changed() {
    let dir = scratch("data-of");
    for (squeeze, suffix) in [("table", "folded"), ("text", "ori")] {
        let before = dir.join(format!("before.{suffix}"));
        let after = dir.join(format!("after.{suffix}"));
        let (ok, _, said) = orimoji(&["fold", "-q", "-s", squeeze, "-o", arg(&before)], LISTING);
        assert!(ok, "{said}");
        let changed = String::from_utf8_lossy(LISTING).replace("Gearbox Software", "Gearbox");
        let (ok, _, said) = orimoji(
            &["fold", "-q", "--use-fold-data-of", arg(&before), "-o", arg(&after)],
            changed.as_bytes(),
        );
        assert!(ok, "{said}");
        let (old, new) =
            (std::fs::read_to_string(&before).unwrap(), std::fs::read_to_string(&after).unwrap());
        assert_eq!(old.lines().count(), new.lines().count());
        let differing = old.lines().zip(new.lines()).filter(|(a, b)| a != b).count();
        assert_eq!(differing, 1, "{squeeze}: only the changed row's line differs:\n{old}\n{new}");
        let (ok, back, _) = orimoji(&["unfold", arg(&after), "-o", "-"], b"");
        assert!(ok);
        assert_eq!(back, changed.as_bytes());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn what_cant_be_done_says_why_and_fails() {
    let (ok, _, said) = orimoji(&["unfold"], b"just some text\n");
    assert!(!ok && said.contains("isn't a folded file"), "{said}");
    let (ok, _, said) = orimoji(&["fold", "-a", "klingon"], b"x");
    assert!(!ok && said.contains("klingon"), "{said}");
    let (ok, _, said) = orimoji(&["fold", "-s", "text"], &[0xFF, 0xFE, b'\n']);
    assert!(!ok && said.contains("UTF-8"), "{said}");
}

#[test]
fn the_alphabets_and_a_measurement_are_printed_as_tables() {
    let (ok, out, _) = orimoji(&["alphabets"], b"");
    let out = String::from_utf8(out).unwrap();
    assert!(ok && out.lines().count() == 14, "{out}");
    assert!(out.contains("two-byte") && out.contains("braille"));
    let (ok, out, said) = orimoji(&["measure", "-a", "base64url"], LISTING);
    let out = String::from_utf8(out).unwrap();
    assert!(ok, "{said}");
    assert!(
        out.contains("(the input itself)") && out.contains("table") && out.contains("zstd"),
        "{out}"
    );
}

/// Text files given together fold together: an `.ori` for each, and their unit in an `.orinv`
/// named after their folder, which they unfold with where they name it, or given with --orinv.
#[test]
fn text_files_fold_together_and_unfold_on_the_command_line() {
    let dir = scratch("together");
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let (a, b) = (notes.join("a.txt"), notes.join("b.txt"));
    std::fs::write(&a, chapter(1)).unwrap();
    std::fs::write(&b, chapter(2)).unwrap();
    let (ok, _, said) = orimoji(&["fold", "-s", "text", "--index", arg(&a), arg(&b)], b"");
    assert!(ok, "{said}");
    let orinv = notes.join("notes.orinv");
    let written = format!("2 files written, their unit in {}", orinv.display());
    assert!(said.contains(&written), "{said}");
    std::fs::remove_file(&a).unwrap();
    std::fs::remove_file(&b).unwrap();
    let (a_ori, b_ori) = (notes.join("a.txt.ori"), notes.join("b.txt.ori"));
    // A file at a time, a stream, from its folder or from another.
    let (ok, back, said) = orimoji(&["unfold", arg(&a_ori), "-o", "-"], b"");
    assert!(ok && back == chapter(1).as_bytes(), "{said}");
    let b_text = std::fs::read(&b_ori).unwrap();
    let (ok, back, said) = orimoji_in(&notes, &["unfold"], &b_text);
    assert!(ok && back == chapter(2).as_bytes(), "{said}");
    let (ok, _, said) = orimoji_in(&dir, &["unfold"], &b_text);
    assert!(!ok && said.contains("which is missing") && said.contains("--orinv FILE"), "{said}");
    // Moved away, the .orinv is missed, and given.
    let moved = dir.join("moved.orinv");
    std::fs::rename(&orinv, &moved).unwrap();
    let (ok, _, said) = orimoji(&["unfold", arg(&a_ori), arg(&b_ori)], b"");
    assert!(!ok && said.contains("which is missing") && said.contains("--orinv FILE"), "{said}");
    let (ok, _, said) = orimoji(&["unfold", "--orinv", arg(&moved), arg(&a_ori), arg(&b_ori)], b"");
    assert!(ok, "{said}");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), chapter(1));
    assert_eq!(std::fs::read_to_string(&b).unwrap(), chapter(2));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The .orinv of files folded together goes in --orinv-dir when given; it is refused for anything
/// else, which has no .orinv: one stream, or files of a squeeze with no unit.
#[test]
fn the_orinv_goes_where_it_is_told_and_only_files_folded_together_have_one() {
    let dir = scratch("orinv-dir");
    let (a, b, c, units) =
        (dir.join("a.txt"), dir.join("b.txt"), dir.join("c.txt"), dir.join("units"));
    std::fs::write(&a, chapter(1)).unwrap();
    std::fs::write(&b, chapter(2)).unwrap();
    std::fs::write(&c, chapter(3)).unwrap();
    let mut args = vec!["fold", "-q", "-s", "text", "--index", "--orinv-dir", arg(&units)];
    args.extend([arg(&a), arg(&b), arg(&c)]);
    let (ok, _, said) = orimoji(&args, b"");
    assert!(ok, "{said}");
    let name = dir.file_name().unwrap().to_str().unwrap();
    assert!(units.join(format!("{name}.orinv")).exists(), "named after the files' folder");
    let ori = std::fs::read_to_string(dir.join("a.txt.ori")).unwrap();
    assert!(ori.starts_with(&format!("=== orimoji 3 text base64url orinv=units/{name}.orinv")));
    for refused in [
        vec!["fold", "-s", "text", "--orinv-dir", arg(&units)],
        vec!["fold", "-s", "pack", "--orinv-dir", arg(&units), arg(&a), arg(&b)],
    ] {
        let (ok, _, said) = orimoji(&refused, NOTES[0].as_bytes());
        assert!(!ok && said.contains("--orinv-dir places the .orinv"), "{said}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// With --no-orinv, files that would share a unit fold each alone, its unit inside its own .ori:
/// as many files come out as go in, and no .orinv. Folded with the data of an .orinv, each holds a
/// copy of its unit, a stream too, and unfolds without it. With --orinv-dir, it is refused.
#[test]
fn no_orinv_folds_every_file_alone_with_its_unit_inside() {
    let dir = scratch("no-orinv");
    let name = dir.file_name().unwrap().to_str().unwrap();
    let orinv = dir.join(format!("{name}.orinv"));
    let texts: Vec<PathBuf> = (1..=5)
        .map(|n| {
            let path = dir.join(format!("{n}.txt"));
            std::fs::write(&path, chapter(n)).unwrap();
            path
        })
        .collect();
    let mut args = vec!["fold", "-s", "text", "--index", "--no-orinv"];
    args.extend(texts[..3].iter().map(|path| arg(path)));
    let (ok, _, said) = orimoji(&args, b"");
    assert!(ok && said.contains("3 files written, each with its own unit"), "{said}");
    assert!(!orinv.exists(), "no .orinv");
    // Folded together, the same three share one; the other two then fold with its data, alone.
    let mut args = vec!["fold", "-q", "-s", "text", "--index"];
    args.extend(texts[..3].iter().map(|path| arg(path)));
    let (ok, _, said) = orimoji(&args, b"");
    assert!(ok && orinv.exists(), "{said}");
    let mut args = vec!["fold", "--use-fold-data-of", arg(&orinv), "--no-orinv"];
    args.extend(texts[3..].iter().map(|path| arg(path)));
    let (ok, _, said) = orimoji(&args, b"");
    assert!(ok && said.contains("2 files written, each with its own unit"), "{said}");
    let stream = dir.join("stream.ori");
    let data_of = ["fold", "-q", "--use-fold-data-of", arg(&orinv), "--no-orinv", "-o"];
    let (ok, _, said) = orimoji(&[&data_of[..], &[arg(&stream)]].concat(), chapter(6).as_bytes());
    assert!(ok, "{said}");
    std::fs::remove_file(&orinv).unwrap();
    for (n, path) in [(4, dir.join("4.txt.ori")), (5, dir.join("5.txt.ori")), (6, stream)] {
        let (ok, back, said) = orimoji(&["unfold", arg(&path), "-o", "-"], b"");
        assert!(ok && back == chapter(n).as_bytes(), "{n}: {said}");
    }
    let refused = ["fold", "--no-orinv", "--orinv-dir", arg(&dir), arg(&texts[0]), arg(&texts[1])];
    let (ok, _, said) = orimoji(&refused, b"");
    assert!(!ok && said.contains("cannot be used with"), "{said}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A set folded into a folder whose .orinv another set still unfolds with is refused, naming
/// them, and nothing is written; a file joins that set by folding with its .orinv's data.
#[test]
fn an_orinv_in_use_is_not_replaced_and_a_file_joins_its_set_with_its_data() {
    let dir = scratch("in-use");
    let write = |name: &str, text: &str| {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let fold = |paths: &[PathBuf]| {
        let mut args = vec!["fold", "-s", "text", "--index"];
        args.extend(paths.iter().map(|path| arg(path)));
        orimoji(&args, b"")
    };
    let first: Vec<PathBuf> = (1..=3).map(|n| write(&format!("{n}.txt"), &chapter(n))).collect();
    let (ok, _, said) = fold(&first);
    assert!(ok && said.contains("their unit in"), "{said}");
    let name = dir.file_name().unwrap().to_str().unwrap();
    let orinv = dir.join(format!("{name}.orinv"));
    let others: Vec<PathBuf> = (4..=6).map(|n| write(&format!("{n}.txt"), &chapter(n))).collect();
    let (ok, _, said) = fold(&others);
    assert!(!ok && said.contains("so it isn't replaced") && said.contains("1.txt.ori"), "{said}");
    assert!(!dir.join("4.txt.ori").exists());
    let seventh = write("7.txt", &chapter(7));
    let (ok, _, said) = orimoji(&["fold", "--use-fold-data-of", arg(&orinv), arg(&seventh)], b"");
    assert!(ok && said.contains(&format!("their unit in {}", orinv.display())), "{said}");
    std::fs::remove_file(&seventh).unwrap();
    let (ok, _, said) = orimoji(&["unfold", arg(&dir.join("7.txt.ori"))], b"");
    assert!(ok, "{said}");
    assert_eq!(std::fs::read_to_string(&seventh).unwrap(), chapter(7));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Halves of a table fold together by the table squeeze, sharing its models in an .orinv; a
/// third joins them folded with its data, by the squeeze it names, and not by another; all unfold.
/// Files of a squeeze with no unit fold each on its own.
#[test]
fn table_files_share_an_orinv_and_files_of_other_squeezes_fold_each_alone() {
    let dir = scratch("files");
    let (a, b, c) = (dir.join("a.tsv"), dir.join("b.tsv"), dir.join("c.tsv"));
    std::fs::write(&a, rows(0)).unwrap();
    std::fs::write(&b, rows(1000)).unwrap();
    std::fs::write(&c, rows(2000)).unwrap();
    let (ok, _, said) = orimoji(&["fold", "-s", "table", "--index", arg(&a), arg(&b)], b"");
    assert!(ok, "{said}");
    let name = dir.file_name().unwrap().to_str().unwrap();
    let orinv = dir.join(format!("{name}.orinv"));
    let written = format!(
        "with table into base64url, a line for each line, 2 files written, \
                           their unit in {}",
        orinv.display()
    );
    assert!(said.contains(&written), "{said}");
    assert!(said.contains("is kept with the code"), "{said}");
    let (ok, _, said) =
        orimoji(&["fold", "-s", "text", "--use-fold-data-of", arg(&orinv), arg(&c)], b"");
    assert!(!ok && said.contains("squeezed with table"), "{said}");
    let (ok, _, said) = orimoji(&["fold", "--use-fold-data-of", arg(&orinv), arg(&c)], b"");
    assert!(
        ok && said.contains(&format!(
            "with table into base64url, a line for each line, 1 file written, their unit in {}",
            orinv.display()
        )),
        "{said}"
    );
    for path in [&a, &b, &c] {
        std::fs::remove_file(path).unwrap();
    }
    let folded: Vec<PathBuf> =
        ["a.tsv.ori", "b.tsv.ori", "c.tsv.ori"].map(|name| dir.join(name)).into();
    let mut args = vec!["unfold"];
    args.extend(folded.iter().map(|path| arg(path)));
    let (ok, _, said) = orimoji(&args, b"");
    assert!(ok, "{said}");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), rows(0));
    assert_eq!(std::fs::read_to_string(&b).unwrap(), rows(1000));
    assert_eq!(std::fs::read_to_string(&c).unwrap(), rows(2000));
    let (ok, _, said) = orimoji(&["fold", "-s", "pack", arg(&a), arg(&b)], b"");
    assert!(ok && said.contains("2 files written") && !said.contains("unit"), "{said}");
    assert!(dir.join("a.tsv.folded").exists() && dir.join("b.tsv.folded").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

/// A file folded the old way, its index beside it (format 1), unfolds with --index FILE, and
/// says so when it isn't given; folding with its data says to fold it afresh.
#[test]
fn a_file_with_its_index_beside_it_unfolds_with_index_file() {
    let dir = scratch("beside");
    let squeeze = Squeeze::Table(TableOptions::default());
    let how = Fold { index_inside: false, ..Fold::new(squeeze, Alphabet::Base64Url).indexed() };
    let folded = orimoji::fold(rows(0).as_bytes(), &how).unwrap();
    let (file, index) = (dir.join("a.tsv.folded"), dir.join("studios.index"));
    std::fs::write(&file, &folded.text).unwrap();
    std::fs::write(&index, folded.indexing.index().unwrap().to_text()).unwrap();
    let (ok, _, said) = orimoji(&["unfold", arg(&file)], b"");
    assert!(!ok && said.contains("needs that index") && said.contains("--index FILE"), "{said}");
    let (ok, _, said) = orimoji(&["unfold", "--index", arg(&index), arg(&file)], b"");
    assert!(ok, "{said}");
    assert_eq!(std::fs::read_to_string(dir.join("a.tsv")).unwrap(), rows(0));
    let (ok, _, said) = orimoji(&["fold", "--use-fold-data-of", arg(&file)], rows(5).as_bytes());
    assert!(!ok && said.contains("fold it afresh"), "{said}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_index_asked_for_but_not_worth_it_is_not_kept() {
    let (ok, _, said) = orimoji(&["fold", "-s", "text", "--index"], b"one line\n");
    assert!(ok && said.contains("no list paid for itself"), "{said}");
}

#[test]
fn a_measured_fold_says_what_it_found_or_that_time_ran_out() {
    let art = std::fs::read(format!(
        "{}/examples/data/long_ascii_anime_postergirl.txt",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let listing = example("steam-games-excerpt.tsv");
    let listing = listing.as_bytes();
    // Auto, the default, measures the squeeze it chose: on the listing, the table.
    let (ok, _, said) = orimoji(&["fold", "--index", "--measure-up-to", "1h"], listing);
    assert!(ok && said.contains("with table into") && said.contains("the index pays"), "{said}");
    let (ok, _, said) = orimoji(&["fold", "--index", "--measure-up-to", "0ms"], listing);
    assert!(ok && said.contains("longer than 0ms") && said.contains("estimates decided"), "{said}");
    let (ok, _, said) = orimoji(&["fold", "--index", "--measure-up-to", "5x"], &art);
    assert!(!ok && said.contains("no time"), "{said}");
    let (ok, _, said) = orimoji(&["fold", "-s", "text", "--measure-up-to", "5s"], &art);
    assert!(!ok && said.contains("--index"), "measuring needs an index to weigh: {said}");
    // The text squeeze weighs both ways always, so it has nothing to measure; nor has auto, where
    // it chooses the text squeeze, as on the art.
    for squeeze in ["text", "auto"] {
        let (ok, _, said) =
            orimoji(&["fold", "-s", squeeze, "--index", "--measure-up-to", "1h"], &art);
        assert!(ok && said.contains("with text into"), "{said}");
        assert!(!said.contains("measur") && said.contains("no list paid"), "{said}");
    }
}

/// Files unlike each other fold each alone, as if given alone, and the fold says so; where some
/// share and some don't, it says how many share.
#[test]
fn files_that_take_less_alone_fold_alone_and_the_fold_says_so() {
    let dir = scratch("alone");
    let write = |name: &str, text: &str| {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let art = write("art.txt", &example("long_ascii_anime_postergirl.txt"));
    let miku = write("miku.txt", &example("small_filled_blocks_miku.txt"));
    let (ok, _, said) = orimoji(&["fold", "-s", "text", "--index", arg(&art), arg(&miku)], b"");
    assert!(
        ok && said.contains("each with its own unit: folded together, they would take"),
        "{said}"
    );
    assert!(said.contains("each file keeps its own index"), "{said}");
    let name = dir.file_name().unwrap().to_str().unwrap();
    assert!(!dir.join(format!("{name}.orinv")).exists());
    let chapters: Vec<PathBuf> = (1..=4).map(|n| write(&format!("{n}.txt"), &chapter(n))).collect();
    let mut args = vec!["fold", "-s", "text", "--index", arg(&art)];
    args.extend(chapters.iter().map(|path| arg(path)));
    args.push(arg(&miku));
    let (ok, _, said) = orimoji(&args, b"");
    assert!(ok, "{said}");
    let orinv = dir.join(format!("{name}.orinv"));
    let shared = format!("4 of them sharing their unit in {}", orinv.display());
    assert!(said.contains(&shared) && said.contains("the rest each with its own"), "{said}");
    assert!(said.contains("those folded alone keep their own"), "{said}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Auto folds a drawing into an `.ori`, where the text squeeze takes least, and it unfolds back.
#[test]
fn auto_folds_a_drawing_into_an_ori() {
    let dir = scratch("auto-ori");
    let drawing = dir.join("drawing.txt");
    std::fs::write(&drawing, example("small_braille_kirino.txt")).unwrap();
    let (ok, _, said) = orimoji(&["fold", arg(&drawing)], b"");
    assert!(ok && said.contains("with text into base64url"), "{said}");
    let ori = dir.join("drawing.txt.ori");
    assert!(std::fs::read_to_string(&ori).unwrap().starts_with("=== orimoji 3 text base64url ==="));
    std::fs::remove_file(&drawing).unwrap();
    let (ok, _, said) = orimoji(&["unfold", arg(&ori)], b"");
    assert!(ok, "{said}");
    assert_eq!(std::fs::read_to_string(&drawing).unwrap(), example("small_braille_kirino.txt"));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Two chapters and two drawings on the command line: the chapters share an `.orinv`, the
/// drawings fold alone, and the fold says so.
#[test]
fn two_chapters_and_two_drawings_fold_as_one_group_and_two_alone() {
    let dir = scratch("two-and-two");
    let write = |name: &str, text: &str| {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let paths = [
        write("genesis-1.txt", &chapter(1)),
        write("genesis-2.txt", &chapter(2)),
        write("kirino.txt", &example("small_braille_kirino.txt")),
        write("miku.txt", &example("small_filled_blocks_miku.txt")),
    ];
    let mut args = vec!["fold", "-s", "text", "--index"];
    args.extend(paths.iter().map(|path| arg(path)));
    let (ok, _, said) = orimoji(&args, b"");
    let name = dir.file_name().unwrap().to_str().unwrap();
    let orinv = dir.join(format!("{name}.orinv"));
    let shared = format!("2 of them sharing their unit in {}", orinv.display());
    assert!(ok && said.contains(&shared) && said.contains("the rest each with its own"), "{said}");
    let alone = std::fs::read_to_string(dir.join("kirino.txt.ori")).unwrap();
    assert!(alone.starts_with("=== orimoji 3 text base64url ===\n"), "{alone}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Files of two kinds on the command line: a group each, an `.orinv` each, and the fold names both.
#[test]
fn files_of_two_kinds_fold_into_a_group_each_on_the_command_line() {
    let dir = scratch("two-kinds");
    let listing = example("steam-games-excerpt.tsv");
    let rows: Vec<&str> = listing.lines().collect();
    let half = rows.len() / 2;
    let write = |name: &str, text: &str| {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let mut paths: Vec<PathBuf> =
        (1..=4).map(|n| write(&format!("genesis-{n}.txt"), &chapter(n))).collect();
    paths.push(write("listing-1.tsv", &(rows[..half].join("\n") + "\n")));
    paths.push(write("listing-2.tsv", &(rows[half..].join("\n") + "\n")));
    paths.push(write("kirino.txt", &example("small_braille_kirino.txt")));
    let mut args = vec!["fold", "-s", "text", "--index"];
    args.extend(paths.iter().map(|path| arg(path)));
    let (ok, _, said) = orimoji(&args, b"");
    let name = dir.file_name().unwrap().to_str().unwrap();
    let groups = format!(
        "in 2 groups sharing a unit each: 4 in {}, 2 in {}; the rest each with its own",
        dir.join(format!("{name}.orinv")).display(),
        dir.join(format!("{name}-2.orinv")).display()
    );
    assert!(ok && said.contains(&groups), "{said}");
    assert!(said.contains("each group keeps its own index"), "{said}");
    for path in &paths {
        std::fs::remove_file(path).unwrap();
    }
    let mut args = vec!["unfold"];
    let written: Vec<PathBuf> =
        paths.iter().map(|path| PathBuf::from(format!("{}.ori", path.display()))).collect();
    args.extend(written.iter().map(|path| arg(path)));
    let (ok, _, said) = orimoji(&args, b"");
    assert!(ok, "{said}");
    assert_eq!(std::fs::read_to_string(&paths[5]).unwrap(), rows[half..].join("\n") + "\n");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Folding with an earlier fold's data keeps what that fold decided: an option given otherwise is
/// refused, saying which, and nothing is written, since the fold can't know which the person
/// wants. Its alphabet, for a unit (an `.ori`'s, an `.orinv`'s), which stays in its own; a table's
/// separator and kept lines; readable tables, which a unit never has; a measurement, which a fold
/// with kept data has nothing to weigh by; and where an `.orinv` goes, when the files join one.
#[test]
fn an_option_the_earlier_fold_decided_otherwise_is_refused_and_nothing_is_written() {
    let dir = scratch("data-of-refused");
    let (table, text, out) = (dir.join("table.ori"), dir.join("text.ori"), dir.join("out.ori"));
    let (ok, _, said) =
        orimoji(&["fold", "-q", "-s", "table", "-o", arg(&table)], rows(0).as_bytes());
    assert!(ok, "{said}");
    let (ok, _, said) =
        orimoji(&["fold", "-q", "-s", "text", "--index", "-o", arg(&text)], chapter(1).as_bytes());
    assert!(ok, "{said}");
    let cases: [(&[&str], &Path, &str); 7] = [
        (&["-a", "cjk"], &table, "-a"),
        (&["-a", "cjk"], &text, "-a"),
        (&["-s", "text", "-a", "hex"], &text, "-a"),
        (&["--separator", ","], &table, "--separator"),
        (&["--keep", "%"], &table, "--keep"),
        (&["--readable"], &text, "--readable"),
        (&["--index", "--measure-up-to", "1s"], &text, "cannot be used with"),
    ];
    for (options, earlier, named) in cases {
        let mut args = vec!["fold", "--use-fold-data-of", arg(earlier), "-o", arg(&out)];
        args.extend(options);
        let input = if earlier == table.as_path() { rows(5) } else { chapter(2) };
        let (ok, _, said) = orimoji(&args, input.as_bytes());
        assert!(!ok && said.contains(named), "{options:?}: {said}");
        assert!(!out.exists(), "{options:?}: nothing is written");
    }
    // The alphabet refused names the one the earlier fold keeps.
    let (_, _, said) =
        orimoji(&["fold", "-a", "cjk", "--use-fold-data-of", arg(&table)], rows(5).as_bytes());
    assert!(said.contains("base64url"), "{said}");
    // Files joining an .orinv join it where it is: --orinv-dir is refused, as -a is.
    let (a, b, c) = (dir.join("a.txt"), dir.join("b.txt"), dir.join("c.txt"));
    std::fs::write(&a, chapter(1)).unwrap();
    std::fs::write(&b, chapter(2)).unwrap();
    std::fs::write(&c, chapter(3)).unwrap();
    let (ok, _, said) = orimoji(&["fold", "-q", "-s", "text", "--index", arg(&a), arg(&b)], b"");
    assert!(ok, "{said}");
    let name = dir.file_name().unwrap().to_str().unwrap();
    let orinv = dir.join(format!("{name}.orinv"));
    assert!(orinv.exists());
    let units = dir.join("units");
    for (options, named) in
        [(&["--orinv-dir", arg(&units)][..], "--orinv-dir"), (&["-a", "cjk"], "-a")]
    {
        let mut args = vec!["fold", "--use-fold-data-of", arg(&orinv)];
        args.extend(options);
        args.push(arg(&c));
        let (ok, _, said) = orimoji(&args, b"");
        assert!(!ok && said.contains(named), "{options:?}: {said}");
        assert!(!dir.join("c.txt.ori").exists(), "{options:?}: nothing is written");
        assert!(!units.exists());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// What an option left out would be, folding with an earlier fold's data, is what that fold
/// decided, and the fold says so: a folded file's alphabet, which every line is written in, and
/// its readable tables. Given, and the same, an option is no conflict; and a folded file, unlike
/// a unit, can be written into another alphabet, asked for.
#[test]
fn what_the_earlier_fold_decided_is_kept_where_nothing_else_is_asked() {
    let dir = scratch("data-of-kept");
    let table = dir.join("table.ori");
    let (ok, _, said) =
        orimoji(&["fold", "-q", "-s", "table", "-o", arg(&table)], rows(0).as_bytes());
    assert!(ok, "{said}");
    let mut args = vec!["fold", "--use-fold-data-of", arg(&table)];
    args.extend(["-s", "table", "-a", "base64url", "--separator", "tab", "--keep", "#"]);
    let (ok, _, said) = orimoji(&args, rows(5).as_bytes());
    assert!(ok && said.contains("into base64url"), "{said}");
    // A folded file in cjk, its tables readable: folded with its data, the text stays in cjk and
    // its tables readable, the same file for the same text.
    let listing = example("steam-games-excerpt.tsv");
    let cjk = dir.join("cjk.folded");
    let readable = ["fold", "-q", "-s", "text", "--index", "--readable", "-a", "cjk", "-o"];
    let (ok, _, said) = orimoji(&[&readable[..], &[arg(&cjk)]].concat(), listing.as_bytes());
    assert!(ok, "{said}");
    let earlier = std::fs::read_to_string(&cjk).unwrap();
    assert!(earlier.starts_with("=== orimoji 2 text cjk "));
    let (ok, folded, said) =
        orimoji(&["fold", "--use-fold-data-of", arg(&cjk)], listing.as_bytes());
    assert!(ok && said.contains("into cjk"), "{said}");
    assert_eq!(String::from_utf8(folded).unwrap(), earlier, "the same file");
    // Not asked to stay readable, the same tables are deflated, taking less: so they were kept
    // readable because the earlier fold's were.
    let deflated = "=== deflated tables ===";
    let how = Fold::new(Squeeze::Text, Alphabet::Cjk);
    let unread = orimoji::fold_using_data_of(listing.as_bytes(), &earlier, None, &how).unwrap();
    assert!(unread.contains(deflated) && !earlier.contains(deflated));
    // Asked for, another alphabet: a folded file's tables are written in none.
    let (ok, folded, said) =
        orimoji(&["fold", "-a", "hex", "--use-fold-data-of", arg(&cjk)], listing.as_bytes());
    assert!(ok && said.contains("into hex"), "{said}");
    assert!(String::from_utf8(folded).unwrap().starts_with("=== orimoji 2 text hex "));
    std::fs::remove_dir_all(dir).unwrap();
}

/// A deflate fold's way, a line at a time leaning on the lines above or the whole file at once,
/// is kept by a fold with its data: changed, every line would change. Asked otherwise, the fold is
/// refused and writes nothing.
#[test]
fn how_a_deflate_fold_went_is_kept_and_an_option_asking_otherwise_refused() {
    let dir = scratch("data-of-deflate");
    let out = dir.join("out.folded");
    for (made, refused) in [
        (&["-s", "deflate", "--lean", "3"][..], [&["--lean", "2"][..], &["--whole"]]),
        (&["-s", "deflate", "--whole"], [&["--lean", "2"], &["--lean", "1"]]),
        (&["-s", "none", "--whole"], [&["-s", "deflate"], &["-s", "pack"]]),
    ] {
        let earlier = dir.join("earlier.folded");
        let input = chapter(1);
        let args = [&["fold", "-q", "-o", arg(&earlier)][..], made].concat();
        let (ok, _, said) = orimoji(&args, input.as_bytes());
        assert!(ok, "{made:?}: {said}");
        let earlier_text = std::fs::read_to_string(&earlier).unwrap();
        let (ok, again, said) =
            orimoji(&["fold", "--use-fold-data-of", arg(&earlier)], input.as_bytes());
        assert!(ok, "{made:?}: {said}");
        assert_eq!(String::from_utf8(again).unwrap(), earlier_text, "{made:?}: the same file");
        for options in refused {
            let args =
                [&["fold", "--use-fold-data-of", arg(&earlier), "-o", arg(&out)][..], options]
                    .concat();
            let (ok, _, said) = orimoji(&args, input.as_bytes());
            assert!(!ok && said.contains(options[0]), "{made:?} {options:?}: {said}");
            assert!(!out.exists(), "{made:?} {options:?}: nothing is written");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Asked for an index, a fold with the data of an earlier fold that has none has none either,
/// and says so: no list was weighed, so none was found not to pay.
#[test]
fn an_index_the_earlier_fold_has_not_is_said_to_be_its_own() {
    let dir = scratch("data-of-index");
    let plain = dir.join("plain.ori");
    let (ok, _, said) =
        orimoji(&["fold", "-q", "-s", "text", "-o", arg(&plain)], chapter(1).as_bytes());
    assert!(ok, "{said}");
    let (ok, _, said) =
        orimoji(&["fold", "--index", "--use-fold-data-of", arg(&plain)], chapter(2).as_bytes());
    assert!(ok, "{said}");
    assert!(said.contains("has no index") && !said.contains("no list paid"), "{said}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// `unfold` refuses what would unfold past `--max-size`, before it does, saying how to allow it,
/// and writes nothing; a run's files count together, since all are held until each has unfolded.
/// Unless a limit is given there is none, as with `none`: a whole file claiming a terabyte unfolds
/// as far as its stream goes, and is refused as damage only then.
#[test]
fn an_unfold_past_its_max_size_is_refused_and_writes_nothing() {
    for squeeze in ["text", "table", "pack", "deflate"] {
        let (ok, folded, said) = orimoji(&["fold", "-q", "-s", squeeze], LISTING);
        assert!(ok, "{squeeze}: {said}");
        let (size, short) = (LISTING.len().to_string(), (LISTING.len() - 1).to_string());
        let (ok, back, said) = orimoji(&["unfold", "--max-size", &size], &folded);
        assert!(ok && back == LISTING, "{squeeze}: {said}");
        let (ok, back, said) = orimoji(&["unfold", "--max-size", &short], &folded);
        assert!(!ok && back.is_empty(), "{squeeze}: refused");
        assert!(said.contains(&format!("more than {short} bytes")), "{squeeze}: {said}");
        assert!(said.contains("--max-size"), "{squeeze}: says how to allow it: {said}");
    }

    let (ok, whole, said) = orimoji(&["fold", "-q", "-s", "deflate", "--whole"], b"abc\n");
    assert!(ok, "{said}");
    let claims = String::from_utf8(whole).unwrap().replace(" size=4 ", " size=1099511627776 ");
    for args in [&["unfold"][..], &["unfold", "--max-size", "none"]] {
        let (ok, _, said) = orimoji(args, claims.as_bytes());
        assert!(!ok && said.contains("came out"), "{args:?}: no limit, so damage: {said}");
    }
    let (ok, _, said) = orimoji(&["unfold", "--max-size", "1G"], claims.as_bytes());
    assert!(!ok && said.contains("more than 1073741824 bytes"), "{said}");
    let (ok, _, said) = orimoji(&["unfold", "--max-size", "2GB"], claims.as_bytes());
    assert!(!ok && said.contains("is no size"), "{said}");

    let dir = scratch("max-size");
    let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
    std::fs::write(&a, NOTES[0]).unwrap();
    std::fs::write(&b, NOTES[1]).unwrap();
    let (ok, _, said) = orimoji(&["fold", "-q", "-s", "none", arg(&a), arg(&b)], b"");
    assert!(ok, "{said}");
    std::fs::remove_file(&a).unwrap();
    std::fs::remove_file(&b).unwrap();
    let (a_folded, b_folded) = (dir.join("a.txt.folded"), dir.join("b.txt.folded"));
    let both = NOTES[0].len() + NOTES[1].len();
    let short = (both - 1).to_string();
    let args = ["unfold", "--max-size", &short, arg(&a_folded), arg(&b_folded)];
    let (ok, _, said) = orimoji(&args, b"");
    assert!(!ok && said.contains("b.txt.folded") && said.contains("files before it"), "{said}");
    assert!(!a.exists() && !b.exists(), "nothing is written");
    let both = both.to_string();
    let (ok, _, said) =
        orimoji(&["unfold", "--max-size", &both, arg(&a_folded), arg(&b_folded)], b"");
    assert!(ok, "{said}");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), NOTES[0]);
    assert_eq!(std::fs::read_to_string(&b).unwrap(), NOTES[1]);
}
