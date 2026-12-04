//! Every squeeze into every alphabet gives back exactly what it folded, over the examples and the
//! inputs most likely to break a line-based format.

use orimoji::{
    Alphabet, Fold, FoldError, Folded, Index, Indexing, Judged, Squeeze, TableOptions, UnfoldError,
};

fn example(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/examples/data/{name}", env!("CARGO_MANIFEST_DIR")))
        .expect("an example")
}

fn squeezes() -> Vec<Squeeze> {
    vec![
        Squeeze::None { whole: false },
        Squeeze::None { whole: true },
        Squeeze::Pack,
        Squeeze::Text,
        Squeeze::Table(TableOptions::default()),
        Squeeze::Table(TableOptions { separator: ',', keep: None }),
        Squeeze::Deflate { lean: Some(0) },
        Squeeze::Deflate { lean: Some(3) },
        Squeeze::Deflate { lean: None },
        Squeeze::Zstd { level: 3 },
    ]
}

/// Text that has broken line-based formats before.
fn awkward() -> Vec<Vec<u8>> {
    let texts = [
        "",
        "\n",
        "\n\n\n",
        "a",
        "a\n",
        "no newline at the end",
        "trailing spaces   \n  and leading\n",
        "tabs\there\tand\tthere\n\tleading tab\ntrailing tab\t\n",
        "CRLF lines\r\nas Windows writes\r\n",
        "=== body ===\n=== orimoji 1 none hex ===\n=== deflated tables ===\n",
        " starts with a space\n# a comment\n#\n",
        "<end>\t<esc>\n\\\\ \\u{20} \\0\n",
        "白猫骑士物语 / White Cat Knight\nעברית מימין לשמאל\ne\u{301}\u{302} combining\n🎮👾\u{200d}\n",
        "\u{1b}[38;2;226;57;57m⣿⣿⣿⣿⣿⣿\u{1b}[0m\u{1b}[38;2;226;57;57m⡇\u{1b}[0m\n\u{1b}[1m\u{1b}[",
        "0123456789\n00000000000000000000000000000000000000000000\n9876543210\n",
        "a,b,,c\n,\n,,\n;;\na;b,c\n",
        "?\t\t?\n\t\t\n1\t2\t3\n",
    ];
    let mut out: Vec<Vec<u8>> = texts.iter().map(|text| text.as_bytes().to_vec()).collect();
    out.push("x".repeat(3000).into_bytes());
    out.push(
        (0..2000).map(|i| char::from(b'a' + (i * 7 % 26) as u8)).collect::<String>().into_bytes(),
    );
    out.push(
        (0..300)
            .map(|i| format!("{}\t{}\t{}", i * 10, i % 7, ["Valve", "?", ""][i % 3]))
            .collect::<Vec<_>>()
            .join("\n")
            .into_bytes(),
    );
    out
}

fn roundtrip(input: &[u8], squeeze: &Squeeze, alphabet: Alphabet) {
    roundtrip_as(input, &Fold::new(squeeze.clone(), alphabet));
    if squeeze.has_tables() {
        roundtrip_as(input, &Fold::new(squeeze.clone(), alphabet).indexed());
    }
}

fn roundtrip_as(input: &[u8], how: &Fold) {
    let (squeeze, alphabet, how) = (&how.squeeze, how.alphabet, how.clone());
    let folded = match orimoji::fold(input, &how) {
        Ok(folded) => folded,
        Err(FoldError::NotATable) if matches!(squeeze, Squeeze::Table(_)) => return,
        Err(FoldError::NotText { .. }) if squeeze.reads_text() => return,
        Err(error) => panic!("{} into {alphabet}: {error}", squeeze.describe()),
    };
    let (text, index) = (&folded.text, folded.indexing.index());
    // Kept inside, as it is by default, an index is nothing to give back.
    let needed = index.is_some() && !how.index_inside;
    assert_eq!(orimoji::needs_index(text).unwrap(), needed, "the text says what it needs");
    if index.is_some() && how.index_inside {
        let alone = orimoji::unfold(text, None).unwrap_or_else(|error| panic!("{error}\n{text}"));
        assert_eq!(alone, input, "{} into {alphabet}, unfolded alone", squeeze.describe());
        let beside = Fold { index_inside: false, ..how.clone() };
        roundtrip_as(input, &beside);
    }
    if !how.index {
        assert_eq!(folded.indexing, Indexing::Off);
    }
    let back = orimoji::unfold(text, index)
        .unwrap_or_else(|error| panic!("{} into {alphabet}: {error}\n{text}", squeeze.describe()));
    assert_eq!(back, input, "{} into {alphabet}:\n{text}", squeeze.describe());
    assert_eq!(orimoji::fold(input, &how).unwrap(), folded, "a fold is the same every time");
    let readable = orimoji::fold(input, &Fold { readable: true, ..how.clone() }).unwrap();
    let unfolded = orimoji::unfold(&readable.text, readable.indexing.index()).unwrap();
    assert_eq!(unfolded, input, "readable tables read back too");
    if squeeze.by_line() {
        let lines = |text: &[u8]| text.split(|&byte| byte == b'\n').count();
        let body = text.split("\n=== body ===\n").nth(1).expect("a body");
        assert_eq!(
            lines(body.strip_suffix('\n').unwrap_or(body).as_bytes()),
            lines(input),
            "a line for each line"
        );
    }
}

#[test]
fn every_squeeze_into_every_alphabet_gives_back_the_awkward_inputs() {
    for input in awkward() {
        for squeeze in squeezes() {
            for alphabet in Alphabet::ALL {
                roundtrip(&input, &squeeze, alphabet);
            }
        }
    }
}

#[test]
fn every_squeeze_into_every_alphabet_gives_back_the_examples() {
    for name in [
        "long_ascii_anime_postergirl.txt",
        "small_braille_kirino.txt",
        "small_filled_blocks_miku.txt",
        "steam-games-excerpt.tsv",
    ] {
        let input = example(name);
        for squeeze in squeezes() {
            for alphabet in [
                Alphabet::Base64Url,
                Alphabet::Base91,
                Alphabet::TwoByte,
                Alphabet::Cjk,
                Alphabet::Base58,
            ] {
                roundtrip(&input, &squeeze, alphabet);
            }
        }
    }
}

#[test]
fn bytes_that_are_no_text_fold_with_the_squeezes_that_take_bytes() {
    let bytes: Vec<u8> = (0..5000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    for squeeze in squeezes() {
        let folded = orimoji::fold(&bytes, &Fold::new(squeeze.clone(), Alphabet::CjkExtB));
        match squeeze.reads_text() {
            true => assert!(matches!(folded, Err(FoldError::NotText { .. }))),
            false => assert_eq!(orimoji::unfold(&folded.unwrap().text, None).unwrap(), bytes),
        }
    }
}

/// What a fold costs the caller: its text, and its index if it made one.
fn kept(folded: &Folded) -> usize {
    folded.text.len() + folded.indexing.index().map_or(0, |index| index.to_text().len())
}

#[test]
fn the_listing_is_folded_as_a_table_and_smaller_than_by_any_other_line_squeeze() {
    let listing = example("steam-games-excerpt.tsv");
    let auto = Fold::new(Squeeze::Auto(TableOptions::default()), Alphabet::Base64Url).indexed();
    assert_eq!(
        orimoji::fold(&listing, &auto).unwrap().squeeze,
        Squeeze::Table(TableOptions::default())
    );
    let size = |squeeze: Squeeze| {
        kept(&orimoji::fold(&listing, &Fold::new(squeeze, Alphabet::Base64Url).indexed()).unwrap())
    };
    let how = Fold::new(Squeeze::Table(TableOptions::default()), Alphabet::Base64Url);
    let table = orimoji::fold(&listing, &how.clone().indexed()).unwrap();
    let unindexed = orimoji::fold(&listing, &how).unwrap();
    assert!(kept(&table) < kept(&unindexed), "indexing pays on a listing, index included");
    assert_eq!(unindexed.indexing, Indexing::Off, "no index unless asked");
    let index = table.indexing.index().expect("the listing is worth indexing");
    assert!(index.place("Valve").is_some(), "the studios are listed");
    for other in [
        Squeeze::Text,
        Squeeze::Pack,
        Squeeze::None { whole: false },
        Squeeze::Deflate { lean: Some(1) },
    ] {
        assert!(kept(&table) < size(other.clone()), "{} beats the table", other.describe());
    }
    // Its comment lines stay readable.
    assert!(table.text.lines().any(|line| line.starts_with(" # app_id")));
}

/// Tables kept readable go into a folded file, its index inside it, where they are text: an `.ori`
/// folds its unit whole. Several files fold each alone, since a shared unit is folded whole too.
#[test]
fn readable_tables_fold_into_a_folded_file_not_an_ori() {
    for (name, squeeze, line) in [
        ("steam-games-excerpt.tsv", Squeeze::Table(TableOptions::default()), "column\t1\tdelta"),
        ("small_filled_blocks_miku.txt", Squeeze::Text, "=== symbols ==="),
    ] {
        let input = example(name);
        let how = Fold::new(squeeze, Alphabet::Base64Url).indexed();
        assert!(orimoji::ori::is_ori(&orimoji::fold(&input, &how).unwrap().text), "{name}");
        let readable = orimoji::fold(&input, &Fold { readable: true, ..how }).unwrap();
        assert!(!orimoji::ori::is_ori(&readable.text), "{name}");
        assert!(readable.text.starts_with("=== orimoji 2 "), "{name}: {}", &readable.text[..40]);
        assert!(readable.text.lines().any(|text| text == line), "{name}: {line:?}");
        assert_eq!(orimoji::unfold(&readable.text, None).unwrap(), input, "{name}");
    }
    let dir = scratch("readable");
    let paths: Vec<std::path::PathBuf> = (1..=2)
        .map(|n| {
            let path = dir.join(format!("chapter-{n}.txt"));
            std::fs::write(&path, example(&format!("biblical_text_multiple/chapter_0{n}.txt")))
                .unwrap();
            path
        })
        .collect();
    let how = Fold { readable: true, ..Fold::new(Squeeze::Text, Alphabet::Base64Url).indexed() };
    let folded = orimoji::files::fold_files(&paths, &how, &Default::default()).unwrap();
    assert!(folded.groups.is_empty(), "{:?}", folded.groups);
    for (path, written) in paths.iter().zip(&folded.written) {
        assert_eq!(written, &path.with_extension("txt.folded"));
        let text = std::fs::read_to_string(written).unwrap();
        assert!(text.contains("=== symbols ===") && !orimoji::ori::is_ori(&text));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn auto_gives_back_the_fold_of_the_squeeze_it_chose() {
    for (name, index) in [
        ("steam-games-excerpt.tsv", true),
        ("long_ascii_anime_postergirl.txt", false),
        ("small_filled_blocks_miku.txt", true),
    ] {
        let input = example(name);
        let auto = Fold {
            index,
            ..Fold::new(Squeeze::Auto(TableOptions::default()), Alphabet::Base64Url)
        };
        let folded = orimoji::fold(&input, &auto).unwrap();
        assert!(!matches!(folded.squeeze, Squeeze::Auto(_)), "{name}: auto names its choice");
        let chosen = Fold { squeeze: folded.squeeze.clone(), ..auto.clone() };
        assert_eq!(folded, orimoji::fold(&input, &chosen).unwrap(), "{name}: the fold it made");
        // The text and table squeezes fold into an .ori; any other, into a folded file, of format
        // 2 if it keeps an index inside.
        let version = match (&folded.squeeze, folded.indexing.index()) {
            (Squeeze::Text | Squeeze::Table(_), _) => 3,
            (_, Some(_)) => 2,
            (_, None) => 1,
        };
        let header = format!("=== orimoji {version} {} base64url", folded.squeeze.name());
        assert!(folded.text.starts_with(&header), "{name}: {}", &folded.text[..60]);
        assert_eq!(orimoji::unfold(&folded.text, folded.indexing.index()).unwrap(), input);
    }
    // Bytes that are no text leave auto deflate, the one of its squeezes that takes bytes.
    let bytes: Vec<u8> = (0..5000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    let auto = Fold::new(Squeeze::Auto(TableOptions::default()), Alphabet::Base64Url);
    let folded = orimoji::fold(&bytes, &auto).unwrap();
    assert_eq!(folded.squeeze, Squeeze::Deflate { lean: Some(1) });
    assert_eq!(orimoji::unfold(&folded.text, None).unwrap(), bytes);
}

#[test]
fn a_fold_with_an_earlier_folds_data_changes_only_the_lines_that_changed() {
    let listing = String::from_utf8(example("steam-games-excerpt.tsv")).unwrap();
    let mut rows: Vec<String> = listing.lines().map(str::to_string).collect();
    let row = rows.iter().position(|row| !row.starts_with('#')).unwrap() + 10;
    rows[row] = rows[row].replacen("\tgame\t", "\tmusic\t", 1);
    rows.push(
        [
            "9999990\tgame\tOverwhelmingly Positive\t100\t1\t2030-01-01\tWindows,macOS,Linux\t1\t1",
            "Verified\tCompatible\tUnknown\tPlayable\tEnglish\tEnglish\tEnglish\tQqq,Zzz\t",
            "Multi-player,Single-player\tÑew Ståudio\tÑew Ståudio\tA Game Nobody Listed",
        ]
        .join("\t"),
    );
    let changed = rows.join("\n") + "\n";
    for squeeze in [Squeeze::Table(TableOptions::default()), Squeeze::Text] {
        let how = Fold::new(squeeze, Alphabet::Base64Url).indexed();
        let before = orimoji::fold(listing.as_bytes(), &how).unwrap();
        let index = before.indexing.index();
        let after =
            orimoji::fold_using_data_of(changed.as_bytes(), &before.text, index, &how).unwrap();
        assert_eq!(orimoji::unfold(&after, index).unwrap(), changed.as_bytes());
        // Auto keeps the squeeze the earlier fold was made with.
        let auto = Fold { squeeze: Squeeze::Auto(TableOptions::default()), ..how.clone() };
        let kept =
            orimoji::fold_using_data_of(changed.as_bytes(), &before.text, index, &auto).unwrap();
        assert_eq!(kept, after);
        let (old, new): (Vec<&str>, Vec<&str>) =
            (before.text.lines().collect(), after.lines().collect());
        let differing = old.iter().zip(&new).filter(|(a, b)| a != b).count();
        // The changed row (and, for a sorted column coded by distance, the row below it).
        assert!((1..=2).contains(&differing), "{differing} lines changed");
        assert_eq!(new.len(), old.len() + 1, "and one line was added");
    }
}

#[test]
fn an_index_is_kept_only_where_it_takes_at_most_half_what_it_saves() {
    // Every value once: no list of them would pay.
    let unique: String = (0..300).map(|i| format!("{i}\tstudio number {i}\n")).collect();
    let how = Fold::new(Squeeze::Table(TableOptions::default()), Alphabet::Base64Url).indexed();
    let folded = orimoji::fold(unique.as_bytes(), &how).unwrap();
    let listed = |folded: &Folded, value: &str| {
        folded.indexing.index().is_some_and(|index| index.place(value).is_some())
    };
    assert!(!listed(&folded, "studio number 7"));
    // Three values over and over: the list is all but free.
    let repeated: String = (0..300)
        .map(|i| format!("{i}\t{}\n", ["Valve", "Gearbox Software", "Bethesda"][i % 3]))
        .collect();
    let folded = orimoji::fold(repeated.as_bytes(), &how).unwrap();
    assert_eq!(
        folded.indexing.index().unwrap().values(),
        ["Bethesda", "Gearbox Software", "Valve"]
    );
}

#[test]
fn an_index_asked_for_but_not_worth_it_is_said_to_be_unneeded() {
    let drawing = example("small_braille_kirino.txt");
    let folded =
        orimoji::fold(&drawing, &Fold::new(Squeeze::Text, Alphabet::Base64Url).indexed()).unwrap();
    assert_eq!(folded.indexing, Indexing::Unneeded, "nothing in a braille drawing repeats enough");
    assert!(!orimoji::needs_index(&folded.text).unwrap());
    assert_eq!(orimoji::unfold(&folded.text, None).unwrap(), drawing);
}

/// Folded the old way, its index kept beside it, a text refuses to unfold without its index, or
/// with another. Kept inside, in its .ori, it unfolds alone.
#[test]
fn a_text_folded_with_an_index_refuses_to_unfold_without_it_or_with_another() {
    let listing = example("steam-games-excerpt.tsv");
    let how = Fold::new(Squeeze::Table(TableOptions::default()), Alphabet::Base64Url).indexed();
    let inside = orimoji::fold(&listing, &how).unwrap();
    assert!(inside.text.starts_with("=== orimoji 3 table base64url ===\n=== unit ===\n"));
    assert!(inside.indexing.index().is_some(), "its tables list values");
    assert_eq!(orimoji::unfold(&inside.text, None).unwrap(), listing, "alone");
    let how = Fold { index_inside: false, ..how };
    let folded = orimoji::fold(&listing, &how).unwrap();
    let index = folded.indexing.index().unwrap();
    assert!(matches!(orimoji::unfold(&folded.text, None), Err(UnfoldError::NeedsIndex)));
    let other = Index::new(index.values().iter().rev().cloned()).unwrap();
    assert!(matches!(orimoji::unfold(&folded.text, Some(&other)), Err(UnfoldError::WrongIndex)));
    // Values added at its end leave it fitting what was folded with it.
    let grown =
        Index::new(index.values().iter().cloned().chain(["a newcomer".to_string()])).unwrap();
    assert_eq!(orimoji::unfold(&folded.text, Some(&grown)).unwrap(), listing);
    // And it survives being kept as text.
    let kept = Index::from_text(&index.to_text()).unwrap();
    assert_eq!(orimoji::unfold(&folded.text, Some(&kept)).unwrap(), listing);
}

#[test]
fn inputs_folded_together_share_one_index() {
    let names = [
        "long_ascii_anime_postergirl.txt",
        "small_braille_kirino.txt",
        "small_filled_blocks_miku.txt",
    ];
    let drawings: Vec<Vec<u8>> = names.iter().map(|name| example(name)).collect();
    let inputs: Vec<&[u8]> = drawings.iter().map(Vec::as_slice).collect();
    // The old way, the shared index kept beside the texts.
    let how =
        Fold { index_inside: false, ..Fold::new(Squeeze::Text, Alphabet::Base64Url).indexed() };
    let folded = orimoji::fold_all(&inputs, &how).unwrap();
    let index = folded.indexing.index().expect("the coloured drawing's escapes are worth indexing");
    for (text, drawing) in folded.texts.iter().zip(&drawings) {
        assert_eq!(&orimoji::unfold(text, Some(index)).unwrap(), drawing);
    }
    assert!(!orimoji::needs_index(&folded.texts[1]).unwrap(), "the braille drawing lists nothing");
    assert!(orimoji::needs_index(&folded.texts[2]).unwrap(), "the coloured one does");
    // One drawing on its own makes an index of its own values alone.
    let alone = orimoji::fold(&drawings[2], &how).unwrap();
    assert!(alone.indexing.index().unwrap().len() <= index.len());
}

#[test]
fn keeping_tables_from_another_squeeze_is_refused() {
    let text = b"a\nb\n";
    let before = orimoji::fold(text, &Fold::new(Squeeze::Text, Alphabet::Hex)).unwrap();
    let how = Fold::new(Squeeze::Table(TableOptions::default()), Alphabet::Hex);
    assert!(matches!(
        orimoji::fold_using_data_of(text, &before.text, None, &how),
        Err(FoldError::PreviousSqueeze(_))
    ));
}

/// An `.ori`'s unit is written in its alphabet, and so is a fold with it: another is refused, since
/// which of the two was meant can't be known. A folded file's tables are text, which any alphabet
/// writes.
#[test]
fn keeping_an_oris_unit_in_another_alphabet_is_refused() {
    let listing = example("steam-games-excerpt.tsv");
    let how = Fold::new(Squeeze::Table(TableOptions::default()), Alphabet::Base64Url);
    let ori = orimoji::fold(&listing, &how).unwrap().text;
    assert!(orimoji::ori::is_ori(&ori));
    let cjk = Fold { alphabet: Alphabet::Cjk, ..how.clone() };
    assert!(matches!(
        orimoji::fold_using_data_of(&listing, &ori, None, &cjk),
        Err(FoldError::PreviousAlphabet(Alphabet::Base64Url))
    ));
    assert_eq!(orimoji::fold_using_data_of(&listing, &ori, None, &how).unwrap(), ori);
    let readable = orimoji::fold(&listing, &Fold { readable: true, ..how }).unwrap().text;
    let after = orimoji::fold_using_data_of(&listing, &readable, None, &cjk).unwrap();
    assert_eq!(orimoji::folded_with(&after).unwrap(), ("table".to_string(), Alphabet::Cjk));
    assert_eq!(orimoji::unfold(&after, None).unwrap(), listing);
}

#[test]
fn a_damaged_folded_file_is_refused_or_read_but_never_panics() {
    let listing = example("steam-games-excerpt.tsv");
    for squeeze in squeezes() {
        let how = Fold::new(squeeze, Alphabet::Base64Url).indexed();
        let Ok(Folded { text: folded, indexing, .. }) = orimoji::fold(&listing, &how) else {
            continue;
        };
        let index = indexing.index();
        let chars: Vec<char> = folded.chars().collect();
        let start = folded.find("=== body ===").unwrap();
        for at in (start + 20..chars.len()).step_by(chars.len() / 50 + 1) {
            let mut damaged = chars.clone();
            damaged[at] = match damaged[at] {
                'A' => 'B',
                '\n' => 'Q',
                _ => 'A',
            };
            let _ = orimoji::unfold(&damaged.into_iter().collect::<String>(), index);
        }
        let cut = &folded[..folded.len() * 2 / 3];
        let _ = orimoji::unfold(cut, index);
    }
}

#[test]
fn a_damaged_body_line_is_reported_with_its_line_number() {
    let folded =
        orimoji::fold(b"one\ntwo\nthree", &Fold::new(Squeeze::Text, Alphabet::Hex)).unwrap().text;
    let mut lines: Vec<&str> = folded.lines().collect();
    let last = lines.len() - 1;
    lines[last] = "zz";
    match orimoji::unfold(&lines.join("\n"), None) {
        Err(UnfoldError::Alphabet { line, .. }) => assert_eq!(line, last + 1),
        other => panic!("{other:?}"),
    }
}

#[test]
fn time_limits_read_as_people_write_them() {
    use std::time::Duration;
    for (text, expected) in [
        ("30ms", Duration::from_millis(30)),
        ("5s", Duration::from_secs(5)),
        ("15m", Duration::from_secs(900)),
        ("1h", Duration::from_secs(3600)),
        ("2d", Duration::from_secs(172_800)),
        ("1.5s", Duration::from_millis(1500)),
        (" 0ms ", Duration::ZERO),
    ] {
        assert_eq!(orimoji::time_limit(text), Ok(expected), "{text}");
    }
    for text in ["5", "s", "5x", "-1s", "", "1e3s", "5 s"] {
        assert!(orimoji::time_limit(text).is_err(), "{text:?}");
    }
}

#[test]
fn size_limits_read_as_people_write_them() {
    for (text, expected) in [
        ("0", 0),
        ("4096", 4096),
        ("1K", 1 << 10),
        ("1.5K", 1536),
        ("500M", 500 << 20),
        ("2G", 2 << 30),
        ("1T", 1 << 40),
        ("1KiB", 1 << 10),
        ("3GiB", 3 << 30),
        (" 64M ", 64 << 20),
        ("none", usize::MAX),
    ] {
        assert_eq!(orimoji::size_limit(text), Ok(expected), "{text}");
    }
    for text in ["", "K", "1X", "-1K", "1e3", "1 K", "1k", "1GB", "1.5", "99999999999999999999"] {
        assert!(orimoji::size_limit(text).is_err(), "{text:?}");
    }
}

/// Every squeeze, into a folded file or an `.ori`, its index inside, beside it or none, unfolds
/// within exactly the size it gives back, and is refused a byte short: a limit holds on every path
/// an unfold takes.
#[test]
fn every_fold_unfolds_within_its_own_size_and_not_a_byte_less() {
    let inputs = [
        example("steam-games-excerpt.tsv"),
        format!("{}\nshort\n\n{}", "x".repeat(3000), "ab ".repeat(700)).into_bytes(),
    ];
    for input in &inputs {
        for squeeze in squeezes() {
            let plain = Fold::new(squeeze.clone(), Alphabet::Base64Url);
            let mut ways = vec![plain.clone()];
            if squeeze.has_tables() {
                let indexed = plain.clone().indexed();
                ways.push(Fold { readable: true, ..indexed.clone() });
                ways.push(Fold { index_inside: false, ..indexed.clone() });
                ways.push(indexed);
            }
            for how in ways {
                let folded = match orimoji::fold(input, &how) {
                    Ok(folded) => folded,
                    Err(FoldError::NotATable) => continue,
                    Err(error) => panic!("{}: {error}", squeeze.describe()),
                };
                let (text, index, size) = (&folded.text, folded.indexing.index(), input.len());
                let back = orimoji::unfold_within(text, index, size);
                assert_eq!(back.as_deref().ok(), Some(&input[..]), "{}", squeeze.describe());
                match orimoji::unfold_within(text, index, size - 1) {
                    Err(UnfoldError::TooLarge { limit, .. }) => assert_eq!(limit, size - 1),
                    other => panic!("{} a byte short: {other:?}", squeeze.describe()),
                }
            }
        }
    }
}

/// A folded file can ask for far more than its own size, as a hostile one would: a line of one
/// character 409,600 times folds into a few hundred bytes, and copied over and over, 10,000 copies
/// would unfold to 4 GB. Within a limit, it is refused by the line that would pass it, before that
/// line is made, from a folded file or an `.ori`.
#[test]
fn a_file_asking_for_more_than_its_limit_is_refused_before_it_is_made() {
    let line = "-".repeat(409_600);
    let text = Fold::new(Squeeze::Text, Alphabet::Base64Url);
    for how in [Fold { readable: true, ..text.clone() }, text] {
        let folded = orimoji::fold(format!("{line}\n{line}").as_bytes(), &how).unwrap().text;
        let (head, body) = folded.split_once("=== body ===\n").expect("a body");
        let first = body.lines().next().expect("a line");
        assert!(first.len() < 500, "runs take a few bytes: {} for 409,600", first.len());
        let copies = |n: usize| format!("{head}=== body ===\n{}", format!("{first}\n").repeat(n));
        let three = [line.as_str(); 3].join("\n").into_bytes();
        assert_eq!(orimoji::unfold_within(&copies(3), None, three.len()).unwrap(), three);
        // Two lines and the newline between them come to 819,201 bytes: the third would pass a
        // megabyte.
        let third = head.lines().count() + 1 + 3;
        match orimoji::unfold_within(&copies(10_000), None, 1 << 20) {
            Err(UnfoldError::TooLarge { line, limit }) => {
                assert_eq!((line, limit), (third, 1 << 20));
            }
            other => panic!("{other:?}"),
        }
    }
}

/// A deflated line inflates to as much as a thousand times its size: 8 MiB of one byte fold into
/// a few kilobytes, and within a megabyte their unfold is refused before it passes it.
#[test]
fn a_deflated_line_is_refused_once_it_inflates_past_the_limit() {
    let line = vec![b'a'; 8 << 20];
    for lean in [Some(0), Some(1)] {
        let how = Fold::new(Squeeze::Deflate { lean }, Alphabet::Base64Url);
        let folded = orimoji::fold(&line, &how).unwrap().text;
        assert!(folded.len() < 20_000, "{} bytes", folded.len());
        match orimoji::unfold_within(&folded, None, 1 << 20) {
            Err(UnfoldError::TooLarge { limit, .. }) => assert_eq!(limit, 1 << 20),
            other => panic!("{other:?}"),
        }
        assert_eq!(orimoji::unfold_within(&folded, None, line.len()).unwrap(), line);
    }
}

/// Deflate reaches back no further than its window, 32 KiB, so a line leaning on more than that
/// of the lines above it leans on their end alone, folding and unfolding alike. Each line here is
/// the one above it turned around, by more than the window or by less, and some 40 KiB long, more
/// than inflates at a time.
#[test]
fn lines_leaning_on_more_than_deflates_window_unfold_as_they_were() {
    let mut seed = 7_u64;
    let words = ["fold", "unfold", "line", "window", "piece", "lean", "above"];
    let first: String = (0..7000)
        .map(|_| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            words[(seed >> 33) as usize % words.len()]
        })
        .collect::<Vec<_>>()
        .join(" ");
    let mut lines = vec![first];
    for turn in [3000, 12_000, 30_000, 500, 20_000, 9000] {
        let above = lines.last().unwrap();
        lines.push(format!("{}{}", &above[turn..], &above[..turn]));
    }
    assert!(lines.iter().all(|line| line.len() > 40 << 10));
    let text = lines.join("\n");
    let folded = |lean| {
        let how = Fold::new(Squeeze::Deflate { lean: Some(lean) }, Alphabet::Base64Url);
        orimoji::fold(text.as_bytes(), &how).unwrap().text
    };
    for lean in [1, 3] {
        let leaning = folded(lean);
        assert!(leaning.len() < folded(0).len() * 2 / 3, "lean={lean} leans on nothing");
        assert_eq!(orimoji::unfold(&leaning, None).unwrap(), text.as_bytes(), "lean={lean}");
        let unfolded = orimoji::unfold_within(&leaning, None, text.len()).unwrap();
        assert_eq!(unfolded, text.as_bytes(), "lean={lean}");
    }
}

/// pack takes a line's digits off a word of them at a time, as many as its base lets a `u64` hold:
/// with 3,000 characters five, so a segment of 256 leaves one over. Lines of every length around a
/// segment, folded and unfolded whole, give back the same text, and within exactly its size.
#[test]
fn pack_gives_back_thousands_of_characters_on_lines_around_its_segments() {
    let chars: Vec<char> = (0x4e00..0x4e00 + 3000).filter_map(char::from_u32).collect();
    let mut seed = 5_u64;
    let lengths = [0, 1, 4, 5, 6, 255, 256, 257, 260, 511, 512, 513, 768, 1000, 4096];
    let text = lengths
        .iter()
        .map(|&len| {
            (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    chars[(seed >> 33) as usize % chars.len()]
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let how = Fold::new(Squeeze::Pack, Alphabet::Base64Url);
    let folded = orimoji::fold(text.as_bytes(), &how).unwrap().text;
    assert_eq!(orimoji::unfold(&folded, None).unwrap(), text.as_bytes());
    assert_eq!(orimoji::unfold_within(&folded, None, text.len()).unwrap(), text.as_bytes());
}

/// A whole-file fold says what size it folded, and that bounds its unfold. A size past the limit
/// is refused on the header's line, before anything is unfolded; with no limit, a size the stream
/// doesn't come to is damage.
#[test]
fn a_whole_file_claiming_more_than_its_limit_is_refused_before_it_unfolds() {
    let whole = [
        Squeeze::None { whole: true },
        Squeeze::Deflate { lean: None },
        Squeeze::Zstd { level: 3 },
    ];
    for squeeze in whole {
        let how = Fold::new(squeeze.clone(), Alphabet::Base64Url);
        let folded = orimoji::fold(b"abc\ndef\n", &how).unwrap().text;
        assert!(folded.contains(" size=8 "), "{folded}");
        let claims = folded.replace(" size=8 ", " size=1099511627776 ");
        match orimoji::unfold_within(&claims, None, 1 << 30) {
            Err(UnfoldError::TooLarge { line, limit }) => assert_eq!((line, limit), (1, 1 << 30)),
            other => panic!("{}: {other:?}", squeeze.describe()),
        }
        match orimoji::unfold(&claims, None) {
            Err(UnfoldError::Corrupt { .. }) => {}
            other => panic!("{}: {other:?}", squeeze.describe()),
        }
    }
}

#[test]
fn a_measured_fold_keeps_whichever_way_is_smaller() {
    let hour = std::time::Duration::from_secs(3600);
    // On the ASCII art, the few words the estimates list cost more than they save: so a fold of
    // the first format finds, measuring, and an .ori finds always, folding both ways itself.
    let art = example("long_ascii_anime_postergirl.txt");
    let ori = Fold::new(Squeeze::Text, Alphabet::Base64Url).indexed();
    let weighed = orimoji::fold(&art, &ori).unwrap();
    assert_eq!((&weighed.indexing, weighed.judged), (&Indexing::Unneeded, Judged::Weighed));
    let how = Fold { index_inside: false, ..ori };
    assert!(orimoji::fold(&art, &how).unwrap().indexing.index().is_some(), "the estimates index");
    let measured = orimoji::fold(&art, &how.clone().measured_up_to(hour)).unwrap();
    let Judged::Measured { indexed, unindexed } = measured.judged else {
        panic!("{:?}", measured.judged)
    };
    assert!(unindexed <= indexed && measured.indexing == Indexing::Unneeded);
    assert_eq!(measured.text.len(), unindexed, "the unindexed fold is the one kept");
    assert_eq!(orimoji::unfold(&measured.text, None).unwrap(), art);
    assert!(weighed.text.len() < unindexed, "an .ori, smaller still");
    // On the listing, the index pays, and stays.
    let listing = example("steam-games-excerpt.tsv");
    let how = Fold::new(Squeeze::Table(TableOptions::default()), Alphabet::Base64Url)
        .indexed()
        .measured_up_to(hour);
    let measured = orimoji::fold(&listing, &how).unwrap();
    let Judged::Measured { indexed, unindexed } = measured.judged else {
        panic!("{:?}", measured.judged)
    };
    assert!(indexed < unindexed && measured.indexing.index().is_some());
    assert_eq!(orimoji::unfold(&measured.text, measured.indexing.index()).unwrap(), listing);
}

#[test]
fn a_measurement_out_of_time_leaves_the_estimates_deciding() {
    let listing = example("steam-games-excerpt.tsv");
    let how = Fold::new(Squeeze::Table(TableOptions::default()), Alphabet::Base64Url).indexed();
    let estimated = orimoji::fold(&listing, &how).unwrap();
    let rushed = orimoji::fold(&listing, &how.measured_up_to(std::time::Duration::ZERO)).unwrap();
    assert_eq!(rushed.judged, Judged::OutOfTime);
    assert_eq!((&rushed.text, &rushed.indexing), (&estimated.text, &estimated.indexing));
    assert_eq!(estimated.judged, Judged::Estimated);
}

#[test]
fn with_no_index_to_weigh_there_is_nothing_to_measure() {
    let hour = std::time::Duration::from_secs(3600);
    let drawing = example("small_braille_kirino.txt");
    for inside in [false, true] {
        let unindexed = Fold {
            index_inside: inside,
            ..Fold::new(Squeeze::Text, Alphabet::Base64Url).measured_up_to(hour)
        };
        assert_eq!(orimoji::fold(&drawing, &unindexed).unwrap().judged, Judged::Estimated);
        // A fold of the first format lists nothing, and has nothing to measure; an .ori weighs
        // its index all the same, folding both ways, and keeps none.
        let unneeded = orimoji::fold(&drawing, &unindexed.indexed()).unwrap();
        let judged = if inside { Judged::Weighed } else { Judged::Estimated };
        assert_eq!((unneeded.indexing, unneeded.judged), (Indexing::Unneeded, judged));
    }
}

/// A folder of the test's own, empty.
fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("orimoji-roundtrip-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a temporary folder");
    dir
}

#[test]
fn a_fold_buffered_while_another_is_made_is_given_back_as_it_was() {
    let hour = std::time::Duration::from_secs(3600);
    let dir = scratch("buffered");
    for (name, squeeze, inside) in [
        // The fold without the index wins, and the buffered one is dropped unread.
        ("long_ascii_anime_postergirl.txt", Squeeze::Text, false),
        // The indexed fold wins, and is read back.
        ("steam-games-excerpt.tsv", Squeeze::Table(TableOptions::default()), true),
        // Auto's smallest so far waits through the others, then through the measurement.
        ("steam-games-excerpt.tsv", Squeeze::Auto(TableOptions::default()), true),
        ("small_filled_blocks_miku.txt", Squeeze::Auto(TableOptions::default()), false),
        // The text squeeze's .ori wins, which weighs its own index: there is nothing to measure.
        ("small_filled_blocks_miku.txt", Squeeze::Auto(TableOptions::default()), true),
    ] {
        let input = example(name);
        let how = Fold::new(squeeze, Alphabet::Base64Url).indexed().measured_up_to(hour);
        let how = Fold { index_inside: inside, ..how };
        let held = Fold { buffer_past: usize::MAX, ..how.clone() };
        let buffered = Fold { buffer_past: 0, buffer_folder: Some(dir.clone()), ..how };
        let folded = orimoji::fold(&input, &buffered).unwrap();
        match orimoji::ori::kind_of(&folded.text) {
            Some(orimoji::ori::Kind::Text) => assert_eq!(folded.judged, Judged::Weighed, "{name}"),
            _ => {
                assert!(
                    matches!(folded.judged, Judged::Measured { .. }),
                    "{name}: {:?}",
                    folded.judged
                )
            }
        }
        assert_eq!(folded, orimoji::fold(&input, &held).unwrap(), "{name}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "{name}: nothing left behind");
    }
    std::fs::remove_dir_all(dir).unwrap();
}
