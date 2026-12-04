//! Deflate: the whole file as one stream, the smallest a pure-Rust build can make it; or a line at a
//! time, each leaning on the lines above it as deflate's preset dictionary, so an edit changes its
//! own line and the few below, and the file still diffs.

use super::{Body, Line, Squeezed};
use crate::container::{Folded, Line as FileLine};
use crate::error::{FoldError, UnfoldError};
use crate::parallel;
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use std::collections::VecDeque;
use std::ops::Range;

pub(crate) fn squeeze(input: &[u8], lean: Option<usize>) -> Result<Squeezed, FoldError> {
    let Some(lean) = lean else {
        let body = Body::Stream(deflate(input, &[])?);
        return Ok(Squeezed {
            options: super::whole(input),
            tables: super::Tables::Lines(Vec::new()),
            body,
        });
    };
    // A line leans on the lines above it in the input, never on another line's deflate, so the
    // lines are deflated on every core, a chunk at a time, the same however they are shared.
    let lines: Vec<&[u8]> = input.split(|&byte| byte == b'\n').collect();
    let chunks = parallel::chunks_by(&lines, |line| line.len() + 1);
    let deflated = parallel::map(&chunks, |range| {
        let mut body = Vec::with_capacity(range.len());
        for at in range.clone() {
            let (line, above) = (lines[at], &lines[at.saturating_sub(lean)..at]);
            body.push(match line.is_empty() {
                true => Line::Empty,
                false => Line::Bytes(deflate(line, &dictionary(above))?),
            });
        }
        Ok::<_, FoldError>(body)
    });
    let mut body = Vec::with_capacity(lines.len());
    for chunk in deflated {
        body.extend(chunk?);
    }
    Ok(Squeezed {
        options: vec![format!("lean={lean}")],
        tables: super::Tables::Lines(Vec::new()),
        body: Body::Lines(body),
    })
}

pub(crate) fn unsqueeze(folded: &Folded<'_>, limit: usize) -> Result<Vec<u8>, UnfoldError> {
    if folded.header.has("whole") {
        let size = super::size_within(folded, limit)?;
        let stream = super::stream_of(folded)?;
        let line = folded.body.first().copied().expect("a body has a line");
        let unfolded = inflate(&stream, size);
        let problem = |error: Inflate| super::corrupt(&line, &error.to_string());
        return super::sized(folded, unfolded.map_err(problem)?);
    }
    let lean: usize =
        folded.header.value("lean").and_then(|lean| lean.parse().ok()).ok_or_else(|| {
            UnfoldError::Header("deflate a line at a time needs `lean=<lines>`".into())
        })?;
    if lean == 0 {
        // Each line alone: on every core.
        return super::unfold_lines(folded, limit, |range, out: &mut Vec<u8>, limit| {
            for at in range {
                let line = &folded.body[at];
                if at > 0 {
                    super::newline_fits(out.len(), line, limit)?;
                    out.push(b'\n');
                }
                if !line.text.is_empty() {
                    let start = out.len();
                    inflate_line(&super::bytes_of(folded, line)?, out, start, limit, line)?;
                }
            }
            Ok(())
        });
    }
    // The lines a line leans on are the end of what is unfolded so far, each with its newline:
    // they are read where they lie, from where the first of them starts, and the line inflates
    // onto them. So the lines inflate in order, on one core; their bytes come out of the alphabet
    // on every core before, a batch of chunks at a time.
    let pieces = |range: &Range<usize>| {
        let mut pieces = Vec::with_capacity(range.len());
        for line in &folded.body[range.clone()] {
            let piece = match line.text.is_empty() {
                true => Ok(Vec::new()),
                false => super::bytes_of(folded, line),
            };
            let wrong = piece.is_err();
            pieces.push(piece);
            // The lines below a line that doesn't read are never reached.
            if wrong {
                break;
            }
        }
        (range.start, pieces)
    };
    let mut out = Vec::new();
    let mut leaned_on: VecDeque<usize> = VecDeque::new();
    parallel::map_batched(&super::chunks_of(folded), pieces, |(first, pieces)| {
        for (at, piece) in (first..).zip(pieces) {
            let line = &folded.body[at];
            if at > 0 {
                super::newline_fits(out.len(), line, limit)?;
                out.push(b'\n');
            }
            let start = out.len();
            if !line.text.is_empty() {
                let from = leaned_on.front().copied().unwrap_or(start);
                inflate_line(&piece?, &mut out, from, limit, line)?;
            }
            leaned_on.push_back(start);
            if leaned_on.len() > lean {
                leaned_on.pop_front();
            }
        }
        Ok(())
    })?;
    Ok(out)
}

/// `bytes` inflated onto `out`, leaning on what it holds from `from` on, as the body line `line`:
/// refused at it where it doesn't inflate, or where `out` would pass `limit` bytes.
fn inflate_line(
    bytes: &[u8],
    out: &mut Vec<u8>,
    from: usize,
    limit: usize,
    line: &FileLine<'_>,
) -> Result<(), UnfoldError> {
    match inflate_onto(bytes, out, from, limit) {
        Ok(()) => Ok(()),
        Err(Inflate::TooLarge) => Err(super::too_large(line, limit)),
        Err(Inflate::Corrupt(problem)) => Err(super::corrupt(line, &problem)),
    }
}

/// The lines above, each with its newline, as the dictionary for the next one.
fn dictionary(above: &[&[u8]]) -> Vec<u8> {
    above.iter().flat_map(|line| line.iter().chain(b"\n").copied()).collect()
}

/// Raw deflate (no zlib header), at the best compression.
pub(crate) fn deflate(data: &[u8], dictionary: &[u8]) -> Result<Vec<u8>, FoldError> {
    let mut compress = Compress::new(Compression::best(), false);
    if !dictionary.is_empty() {
        compress
            .set_dictionary(dictionary)
            .map_err(|error| FoldError::Compressor(error.to_string()))?;
    }
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    loop {
        let input = &data[compress.total_in() as usize..];
        let status = compress
            .compress_vec(input, &mut out, FlushCompress::Finish)
            .map_err(|error| FoldError::Compressor(error.to_string()))?;
        if status == Status::StreamEnd {
            return Ok(out);
        }
        out.reserve(out.capacity().max(1024));
    }
}

/// Why [`inflate`] gave nothing back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Inflate {
    /// The bytes are no deflate stream, or not only one: why.
    Corrupt(String),
    /// They inflate past the size they were given.
    TooLarge,
}

impl std::fmt::Display for Inflate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Inflate::Corrupt(problem) => f.write_str(problem),
            Inflate::TooLarge => f.write_str("this deflate inflates past the size it was given"),
        }
    }
}

/// `data` inflated, refused once it passes `limit` bytes.
pub(crate) fn inflate(data: &[u8], limit: usize) -> Result<Vec<u8>, Inflate> {
    let mut out = Vec::with_capacity((data.len() * 3 + 64).min(limit.saturating_add(1)));
    inflate_onto(data, &mut out, 0, limit)?;
    Ok(out)
}

/// `data` inflated onto the end of `out`, leaning on what `out` holds from `leaning` on as its
/// dictionary: refused once `out` passes `limit` bytes, and never given room for more than one
/// byte past them, so a stream that would make more makes no more than that.
fn inflate_onto(
    data: &[u8],
    out: &mut Vec<u8>,
    leaning: usize,
    limit: usize,
) -> Result<(), Inflate> {
    let corrupt = |problem: String| Inflate::Corrupt(problem);
    let mut decompress = Decompress::new(false);
    if leaning < out.len() {
        let dictionary = &out[leaning..];
        decompress.set_dictionary(dictionary).map_err(|error| corrupt(error.to_string()))?;
    }
    // Deflate fills all the room it is given, so room past the limit, as a push could leave, is
    // handed back first.
    let most = limit.saturating_add(1);
    if out.capacity() > most {
        out.shrink_to(most);
    }
    loop {
        if out.len() == out.capacity() {
            // Twice the capacity, up to `most` exactly, which `reserve` could double past.
            out.reserve_exact(out.capacity().max(4096).min(most - out.len()));
        }
        let (before_in, before_out) = (decompress.total_in(), decompress.total_out());
        let status = decompress
            .decompress_vec(&data[before_in as usize..], out, FlushDecompress::Finish)
            .map_err(|error| corrupt(format!("this deflate doesn't inflate: {error}")))?;
        if out.len() > limit {
            return Err(Inflate::TooLarge);
        }
        match status {
            Status::StreamEnd if decompress.total_in() as usize == data.len() => return Ok(()),
            Status::StreamEnd => {
                return Err(corrupt("bytes follow the end of the deflate stream".into()));
            }
            _ if (decompress.total_in(), decompress.total_out()) == (before_in, before_out) => {
                return Err(corrupt("the deflate stream is cut short".into()));
            }
            _ => {}
        }
    }
}

/// What git stores for `data`: zlib at git's default level, header and all.
pub(crate) fn git_size(data: &[u8]) -> usize {
    let mut compress = Compress::new(Compression::new(6), true);
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    loop {
        let input = &data[compress.total_in() as usize..];
        match compress.compress_vec(input, &mut out, FlushCompress::Finish) {
            Ok(Status::StreamEnd) | Err(_) => return out.len(),
            Ok(_) => out.reserve(out.capacity().max(1024)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// However much room what a stream inflates onto has to spare, the stream makes no more than
    /// one byte past the limit before it is refused; a stream of exactly the limit inflates.
    #[test]
    fn an_inflate_makes_no_more_than_a_byte_past_its_limit() {
        let made = vec![b'a'; 1 << 20];
        let data = deflate(&made, &[]).unwrap();
        let mut out = Vec::with_capacity(4 << 20);
        out.extend_from_slice(b"above\n");
        let refused = inflate_onto(&data, &mut out, 0, 1006);
        assert!(matches!(refused, Err(Inflate::TooLarge)), "{refused:?}");
        assert_eq!(out.len(), 1007);
        let mut out = Vec::with_capacity(4 << 20);
        out.extend_from_slice(b"above\n");
        inflate_onto(&data, &mut out, 0, 6 + made.len()).unwrap();
        assert_eq!(&out[6..], made);
        assert!(matches!(inflate(&data, made.len() - 1), Err(Inflate::TooLarge)));
        assert_eq!(inflate(&data, made.len()).unwrap(), made);
        assert_eq!(inflate(&data, usize::MAX).unwrap(), made);
    }

    /// A text of many chunks deflates on every core as it would a line at a time on one, each
    /// line leaning on the lines above it in the text, however the lines were shared.
    #[test]
    fn a_text_of_many_chunks_deflates_as_on_one_core() {
        let text: String = (0..3000)
            .map(|n| format!("row {n}\t{}\t{}\n", "words of a row ".repeat(n % 7 + 5), n % 97))
            .collect();
        let lines: Vec<&[u8]> = text.as_bytes().split(|&byte| byte == b'\n').collect();
        assert!(parallel::chunks_by(&lines, |line| line.len() + 1).len() > 1);
        for lean in [1, 3] {
            let squeezed = squeeze(text.as_bytes(), Some(lean)).unwrap();
            let Body::Lines(body) = squeezed.body else { unreachable!() };
            assert_eq!(body.len(), lines.len());
            for (at, (line, deflated)) in lines.iter().zip(&body).enumerate() {
                match deflated {
                    Line::Empty => assert!(line.is_empty()),
                    Line::Bytes(bytes) => {
                        let above = dictionary(&lines[at.saturating_sub(lean)..at]);
                        assert_eq!(bytes, &deflate(line, &above).unwrap(), "{at}, leaning {lean}");
                    }
                    _ => panic!("deflate deflates every line"),
                }
            }
        }
    }
}
