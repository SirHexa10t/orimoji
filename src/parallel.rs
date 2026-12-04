//! Work spread over the machine's threads, with results that never depend on how many there are:
//! the work is cut into pieces by the input alone (lines into chunks of about [`CHUNK_BYTES`]),
//! what each piece gives is put back in the pieces' order, and what is added up is added up the
//! same whichever thread took which piece. Nothing here needs more than the standard library.

use crate::deadline::Deadline;
use crate::error::FoldError;
#[cfg(test)]
use std::cell::Cell;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

/// About how many bytes of lines a chunk holds: enough that a thread spends far longer on one than
/// on taking it, few enough that a large text gives every thread many.
pub(crate) const CHUNK_BYTES: usize = 1 << 18;

/// How many threads work at once: as many as the machine runs, as it says (a container's limit or
/// a process's allowed CPUs included).
pub(crate) fn threads() -> usize {
    #[cfg(test)]
    if let Some(as_if) = AS_IF.with(Cell::get) {
        return as_if.threads;
    }
    std::thread::available_parallelism().map_or(1, |threads| threads.get())
}

/// `lines` cut into chunks of about [`CHUNK_BYTES`] each, as ranges of their places, a line never
/// cut: by the text alone.
pub(crate) fn chunks<S: AsRef<str>>(lines: &[S]) -> Vec<Range<usize>> {
    chunks_by(lines, |line| line.as_ref().len() + 1)
}

/// `items` cut into chunks of about [`CHUNK_BYTES`] each, each item taking the bytes `size` says,
/// as ranges of their places, an item never cut: by the items alone.
pub(crate) fn chunks_by<T>(items: &[T], size: impl Fn(&T) -> usize) -> Vec<Range<usize>> {
    chunks_of(items, size, CHUNK_BYTES)
}

/// [`chunks_by`], with about `most` bytes to a chunk.
fn chunks_of<T>(items: &[T], size: impl Fn(&T) -> usize, most: usize) -> Vec<Range<usize>> {
    let mut chunks = Vec::new();
    let (mut start, mut bytes) = (0, 0);
    for (at, item) in items.iter().enumerate() {
        bytes += size(item);
        if bytes >= most {
            chunks.push(start..at + 1);
            (start, bytes) = (at + 1, 0);
        }
    }
    if start < items.len() {
        chunks.push(start..items.len());
    }
    chunks
}

/// `work` done on each of `lines`, a chunk of them at a time: what it gave each, in the lines'
/// order. Given up past `deadline`, which is looked at as each chunk begins and every so often
/// after.
pub(crate) fn each_line<S: AsRef<str> + Sync, R: Send>(
    lines: &[S],
    deadline: Deadline,
    work: impl Fn(&S) -> R + Sync,
) -> Result<Vec<R>, FoldError> {
    let done = map(&chunks(lines), |range| {
        let chunk = &lines[range.clone()];
        let mut done = Vec::with_capacity(chunk.len());
        for (at, line) in chunk.iter().enumerate() {
            deadline.check_at(at)?;
            done.push(work(line));
        }
        Ok(done)
    });
    let mut all = Vec::with_capacity(lines.len());
    for chunk in done {
        all.extend(chunk?);
    }
    Ok(all)
}

/// How many small things to do (counts to add up, values to weigh) are worth threads of their
/// own: fewer, and starting the threads takes longer than the work.
pub(crate) const WORTH_SPREADING: usize = 1 << 15;

/// [`map`] where `worth` says the work is worth spreading over threads, and done on this one where
/// it isn't, as for a small text.
pub(crate) fn map_if<T: Sync, R: Send>(
    worth: bool,
    items: &[T],
    work: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    match worth {
        true => map(items, work),
        false => items.iter().map(work).collect(),
    }
}

/// `work` done on each of `items`: what it gave each, in the items' order. The items are shared
/// out one at a time, each to whichever thread is free; one item, or one thread, and it is all
/// done on this one.
pub(crate) fn map<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let start = Vec::new;
    let mut done: Vec<(usize, R)> =
        spread(items, start, |done: &mut Vec<(usize, R)>, at, item| done.push((at, work(item))))
            .into_iter()
            .flatten()
            .collect();
    done.sort_unstable_by_key(|&(at, _)| at);
    done.into_iter().map(|(_, result)| result).collect()
}

/// [`map`], a batch of items at a time, what each batch gave handed to `take` in the items' order
/// before the next batch is begun: so that only a batch's results wait at once, as where they are
/// written into one text. A batch keeps every thread busy a while.
pub(crate) fn map_batched<T: Sync, R: Send, E>(
    items: &[T],
    work: impl Fn(&T) -> R + Sync,
    mut take: impl FnMut(R) -> Result<(), E>,
) -> Result<(), E> {
    for batch in items.chunks(4 * threads()) {
        for done in map(batch, &work) {
            take(done)?;
        }
    }
    Ok(())
}

/// About how many bytes of folded lines a chunk of an unfold holds: a folded line unfolds to a few
/// times its bytes, so that a chunk makes about the text a fold's chunk takes in, and a batch of
/// them waits in memory no longer than a fold's.
pub(crate) const UNFOLD_CHUNK_BYTES: usize = CHUNK_BYTES / 4;

/// `items` cut into an unfold's chunks, of about [`UNFOLD_CHUNK_BYTES`] each, each item taking the
/// bytes `size` says: by the items alone.
pub(crate) fn chunks_to_unfold<T>(items: &[T], size: impl Fn(&T) -> usize) -> Vec<Range<usize>> {
    #[cfg(test)]
    if let Some(as_if) = AS_IF.with(Cell::get) {
        return chunks_of(items, size, as_if.unfold_chunk);
    }
    chunks_of(items, size, UNFOLD_CHUNK_BYTES)
}

/// What an unfold makes, text or bytes: it grows by what each chunk of lines made.
pub(crate) trait Unfolded: Default + Send {
    /// Its size in bytes.
    fn size(&self) -> usize;

    /// `more` put on its end.
    fn append(&mut self, more: Self);
}

impl Unfolded for Vec<u8> {
    fn size(&self) -> usize {
        self.len()
    }

    fn append(&mut self, more: Self) {
        match self.is_empty() {
            true => *self = more,
            false => self.extend_from_slice(&more),
        }
    }
}

impl Unfolded for String {
    fn size(&self) -> usize {
        self.len()
    }

    fn append(&mut self, more: Self) {
        match self.is_empty() {
            true => *self = more,
            false => self.push_str(&more),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The machine a test has the work it begins on this thread see, if not this one.
    static AS_IF: Cell<Option<AsIf>> = const { Cell::new(None) };
    /// What became of the chunks of the unfolds begun on this thread.
    static TAKEN: Cell<Taken> = const { Cell::new(Taken { at_once: 0, again: 0 }) };
}

/// A machine as a test has its work see it: how many threads it runs, and about how many bytes of
/// lines an unfold's chunk holds.
#[cfg(test)]
#[derive(Clone, Copy)]
struct AsIf {
    threads: usize,
    unfold_chunk: usize,
}

/// What became of the chunks of unfolds on more than one thread: how many were taken as they were
/// first made, and how many were unfolded again in their turn.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Taken {
    pub(crate) at_once: usize,
    pub(crate) again: usize,
}

/// `work` done as if the machine ran `threads` threads and an unfold's chunks held about
/// `unfold_chunk` bytes of lines, as far as the work it begins on this thread sees, where every
/// choice of threads and chunks is made: so a small text unfolds as a large one, on one thread or
/// on many. What `work` gave, and what became of its unfolds' chunks.
#[cfg(test)]
pub(crate) fn as_if<R>(
    threads: usize,
    unfold_chunk: usize,
    work: impl FnOnce() -> R,
) -> (R, Taken) {
    /// The machine and the count from before, put back however `work` ends, a panic too.
    struct Before(Option<AsIf>, Taken);
    impl Drop for Before {
        fn drop(&mut self) {
            AS_IF.with(|as_if| as_if.set(self.0));
            TAKEN.with(|taken| taken.set(self.1));
        }
    }
    let as_if = AS_IF.with(|as_if| as_if.replace(Some(AsIf { threads, unfold_chunk })));
    let _before = Before(as_if, TAKEN.with(|taken| taken.replace(Taken::default())));
    let done = work();
    (done, TAKEN.with(Cell::get))
}

/// A chunk counted as `taken` says: taken at once, or unfolded again.
#[cfg(test)]
fn count(taken: impl FnOnce(&mut Taken)) {
    TAKEN.with(|count| {
        let mut now = count.get();
        taken(&mut now);
        count.set(now);
    });
}

/// `lines` unfolded on every core into what one core makes of them in order, and refused where and
/// as one core refuses them.
///
/// `unfold` is one core's way, for the lines at some places: it puts what they unfold to onto its
/// text (a newline before every line but the first of all), from the state above them, which it
/// leaves as the last of them leaves it, and refuses where the text would pass the limit it is
/// given. On one thread, or for lines that make one chunk, it does all the lines in one call, from
/// `first`.
///
/// On more, the lines are cut into chunks of about [`UNFOLD_CHUNK_BYTES`] by `size`, and a batch
/// of chunks is unfolded at once, each onto a text of its own, from the state `starts` says is
/// above it, within an equal share of what the limit leaves: the shares together are no more than
/// that, so what a text that would make more makes at once stays within the limit, as on one. The
/// batch is then put in order onto the text. A chunk that found no room in its share, or anything
/// amiss, or began from a state other than the chunk above it leaves, is unfolded again in its
/// turn onto the text itself, as one core would: so it is refused alike. `starts` is given the
/// chunks, and the bytes that one of their lines may make as it is read for the state it leaves;
/// a chunk it can't tell the state above of, it gives `None`.
pub(crate) fn unfold_chunks<L, S, U, E>(
    lines: &[L],
    size: impl Fn(&L) -> usize,
    limit: usize,
    first: S,
    starts: impl FnOnce(&[Range<usize>], usize) -> Vec<Option<S>>,
    unfold: impl Fn(Range<usize>, &mut S, &mut U, usize) -> Result<(), E> + Sync,
) -> Result<U, E>
where
    L: Sync,
    S: Clone + PartialEq + Send + Sync,
    U: Unfolded,
{
    let (mut out, mut carried) = (U::default(), first);
    let chunks = chunks_to_unfold(lines, size);
    if threads() == 1 || chunks.len() <= 1 {
        unfold(0..lines.len(), &mut carried, &mut out, limit)?;
        return Ok(out);
    }
    let batch = 4 * threads();
    let starts = starts(&chunks, limit / batch);
    assert_eq!(starts.len(), chunks.len(), "a state above each chunk, or none");
    let chunks: Vec<(Range<usize>, Option<S>)> = chunks.into_iter().zip(starts).collect();
    for batch in chunks.chunks(batch) {
        let share = (limit - out.size()) / batch.len();
        let made = map(batch, |(range, start)| {
            let start = start.clone()?;
            let (mut state, mut made) = (start.clone(), U::default());
            unfold(range.clone(), &mut state, &mut made, share).ok()?;
            Some((start, made, state))
        });
        for ((range, _), made) in batch.iter().zip(made) {
            match made {
                Some((start, made, state))
                    if start == carried && made.size() <= limit - out.size() =>
                {
                    #[cfg(test)]
                    count(|taken| taken.at_once += 1);
                    out.append(made);
                    carried = state;
                }
                _ => {
                    #[cfg(test)]
                    count(|taken| taken.again += 1);
                    unfold(range.clone(), &mut carried, &mut out, limit)?;
                }
            }
        }
    }
    Ok(out)
}

/// Each thread takes the next item no thread has taken, until none is left, and does `work` on it,
/// with its place, into a value of its own begun by `start`: those values, one a thread.
fn spread<T: Sync, A: Send>(
    items: &[T],
    start: impl Fn() -> A + Sync,
    work: impl Fn(&mut A, usize, &T) + Sync,
) -> Vec<A> {
    let workers = threads().min(items.len());
    if workers <= 1 {
        let mut done = start();
        for (at, item) in items.iter().enumerate() {
            work(&mut done, at, item);
        }
        return vec![done];
    }
    let next = AtomicUsize::new(0);
    let take = || {
        let mut done = start();
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(at) else { break };
            work(&mut done, at, item);
        }
        done
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers).map(|_| scope.spawn(take)).collect();
        handles.into_iter().map(joined).collect()
    })
}

/// `first` and `second` done at once, the second on a thread of its own, where `worth` says they
/// are worth a thread, and one after the other where they aren't: what each gave.
pub(crate) fn both_if<A: Send, B: Send>(
    worth: bool,
    first: impl FnOnce() -> A,
    second: impl FnOnce() -> B + Send,
) -> (A, B) {
    if !worth {
        return (first(), second());
    }
    std::thread::scope(|scope| {
        let second = scope.spawn(second);
        let first = first();
        (first, joined(second))
    })
}

/// What a thread gave; a thread that panicked passes its panic on, as if the work had been done
/// here.
fn joined<R>(handle: std::thread::ScopedJoinHandle<'_, R>) -> R {
    handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is done comes back in the items' order, however the threads shared them.
    #[test]
    fn results_come_back_in_order() {
        let items: Vec<u64> = (0..10_000).collect();
        assert_eq!(map(&items, |&n| n * n), items.iter().map(|n| n * n).collect::<Vec<_>>());
        assert_eq!(map(&[] as &[u64], |&n| n), Vec::<u64>::new());
        assert_eq!(both_if(true, || 1, || 2), (1, 2));
        assert_eq!(both_if(false, || 1, || 2), (1, 2));
        let lines: Vec<String> = (0..100_000).map(|n| format!("line {n}")).collect();
        let lengths = each_line(&lines, Deadline::NONE, String::len).unwrap();
        assert_eq!(lengths, lines.iter().map(String::len).collect::<Vec<_>>());
        let mut taken = Vec::new();
        let batched = map_batched(
            &items,
            |&n| n * n,
            |n| {
                taken.push(n);
                Ok::<_, u64>(())
            },
        );
        assert_eq!((batched, taken), (Ok(()), items.iter().map(|n| n * n).collect::<Vec<_>>()));
        let mut taken = Vec::new();
        let stopped = map_batched(
            &items,
            |&n| n,
            |n| {
                if n == 5000 {
                    return Err(n);
                }
                taken.push(n);
                Ok(())
            },
        );
        assert_eq!((stopped, taken.len()), (Err(5000), 5000), "taken in order, up to the failure");
    }

    /// Chunks cover every line once, in order, and are cut by the lines alone.
    #[test]
    fn chunks_cover_the_lines_in_order() {
        let lines: Vec<String> = (0..50_000).map(|n| "x".repeat(n % 97)).collect();
        let chunks = chunks(&lines);
        assert!(chunks.len() > 1);
        assert_eq!(chunks.first().map(|range| range.start), Some(0));
        assert_eq!(chunks.last().map(|range| range.end), Some(lines.len()));
        assert!(chunks.windows(2).all(|pair| pair[0].end == pair[1].start));
        assert!(chunks.iter().all(|range| !range.is_empty()));
        assert!(super::chunks(&[] as &[&str]).is_empty());
    }

    /// A toy unfold, as one core does it: `+N` moves the number carried down the lines by N and
    /// `=N` sets it, each writing it; `xK` writes K x's; `!` is damaged. Refused at the line that
    /// would pass `limit`, before its text is made.
    fn toy(
        lines: &[String],
        range: Range<usize>,
        number: &mut i64,
        out: &mut String,
        limit: usize,
    ) -> Result<(), String> {
        for at in range {
            if at > 0 {
                if out.len() >= limit {
                    return Err(format!("line {at} too large"));
                }
                out.push('\n');
            }
            let (kind, value) = lines[at].split_at(1);
            let text = match kind {
                "+" => {
                    *number += value.parse::<i64>().unwrap();
                    number.to_string()
                }
                "=" => {
                    *number = value.parse().unwrap();
                    number.to_string()
                }
                "x" if value.parse::<usize>().unwrap() > limit - out.len() => {
                    return Err(format!("line {at} too large"));
                }
                "x" => "x".repeat(value.parse().unwrap()),
                _ => return Err(format!("line {at} damaged")),
            };
            if text.len() > limit - out.len() {
                return Err(format!("line {at} too large"));
            }
            out.push_str(&text);
        }
        Ok(())
    }

    /// The number above each chunk of the toy's lines, read from the lines above without it.
    fn toy_starts(lines: &[String], chunks: &[Range<usize>]) -> Vec<Option<i64>> {
        let mut above = Some(0i64);
        let mut starts = Vec::new();
        for range in chunks {
            starts.push(above);
            for line in &lines[range.clone()] {
                above = match line.split_at(1) {
                    ("+", n) => above.map(|above| above + n.parse::<i64>().unwrap()),
                    ("=", n) => Some(n.parse().unwrap()),
                    ("!", _) => None,
                    _ => above,
                };
            }
        }
        starts
    }

    /// The toy's lines unfolded as if on `threads` threads, a chunk every 16 lines, within
    /// `limit`, from the starts `starts` gives: what they unfold to, and what became of the chunks.
    fn toy_on(
        threads: usize,
        lines: &[String],
        limit: usize,
        starts: impl FnOnce(&[Range<usize>]) -> Vec<Option<i64>>,
    ) -> (Result<String, String>, Taken) {
        let unfold = |range, number: &mut i64, out: &mut String, limit| {
            toy(lines, range, number, out, limit)
        };
        as_if(threads, 16, || {
            unfold_chunks(lines, |_| 1, limit, 0, |chunks, _| starts(chunks), unfold)
        })
    }

    /// The toy's lines unfolded on one core, within `limit`.
    fn toy_on_one_core(lines: &[String], limit: usize) -> Result<String, String> {
        let (mut number, mut out) = (0, String::new());
        toy(lines, 0..lines.len(), &mut number, &mut out, limit).map(|()| out)
    }

    fn toy_lines(count: usize) -> Vec<String> {
        (0..count)
            .map(|n| match n % 7 {
                0 => format!("={}", n * 3),
                1 | 4 => format!("x{}", n % 23),
                _ => format!("+{}", n % 11),
            })
            .collect()
    }

    /// Lines unfold on many threads into what one core makes of them, within any limit, refused at
    /// the line one core refuses, as it refuses it; and what each chunk made at once is taken
    /// where it can be. On one thread, it is all one core's way.
    #[test]
    fn lines_unfold_on_many_threads_as_on_one() {
        let lines = toy_lines(5000);
        let whole = toy_on_one_core(&lines, usize::MAX).unwrap();
        let starts = |chunks: &[Range<usize>]| toy_starts(&lines, chunks);
        let chunks = lines.len().div_ceil(16);
        for threads in [2, 3, 8] {
            let (unfolded, taken) = toy_on(threads, &lines, usize::MAX, starts);
            assert_eq!(unfolded, Ok(whole.clone()), "on {threads} threads");
            assert_eq!(taken, Taken { at_once: chunks, again: 0 }, "every chunk made at once");
        }
        let (unfolded, taken) = toy_on(1, &lines, usize::MAX, starts);
        assert_eq!((unfolded, taken), (Ok(whole.clone()), Taken::default()));
        // Limits all along the text, on the edges of chunks and lines too.
        let mut limits: Vec<usize> = (0..whole.len()).step_by(997).collect();
        for edge in whole.match_indices('\n').map(|(at, _)| at).step_by(16).take(60) {
            limits.extend([edge.saturating_sub(1), edge, edge + 1]);
        }
        limits.extend([0, 1, whole.len() - 1, whole.len(), whole.len() + 1]);
        for limit in limits {
            let one = toy_on_one_core(&lines, limit);
            assert_eq!(toy_on(3, &lines, limit, starts).0, one, "within {limit}");
        }
        // A damaged line is refused as one core refuses it, past a limit or not.
        let mut damaged = lines.clone();
        damaged[3210] = "!".to_string();
        let starts = |chunks: &[Range<usize>]| toy_starts(&damaged, chunks);
        let refused = toy_on_one_core(&damaged, usize::MAX);
        assert_eq!(refused, Err("line 3210 damaged".to_string()));
        assert_eq!(toy_on(3, &damaged, usize::MAX, starts).0, refused);
        for limit in [whole.len() / 2, whole.len() * 3 / 4] {
            let one = toy_on_one_core(&damaged, limit);
            assert_eq!(toy_on(3, &damaged, limit, starts).0, one, "within {limit}");
        }
    }

    /// The chunks of a batch are each unfolded at once within a share of what the limit leaves,
    /// the shares together no more than that: so a text that would pass the limit takes no more
    /// memory on many threads than on one.
    #[test]
    fn a_batch_of_chunks_shares_what_the_limit_leaves() {
        let lines = toy_lines(3000);
        let whole = toy_on_one_core(&lines, usize::MAX).unwrap();
        let starts = |chunks: &[Range<usize>], _| toy_starts(&lines, chunks);
        for limit in [whole.len() / 3, whole.len() - 1, whole.len(), usize::MAX] {
            // The first line of each chunk unfolded at once, onto a text of its own, and the
            // limit it was given; a chunk unfolded again is given the limit itself.
            let shares = std::sync::Mutex::new(Vec::new());
            let unfold = |range: Range<usize>, number: &mut i64, out: &mut String, room| {
                if room < limit {
                    assert!(out.is_empty(), "a share is for a text of the chunk's own");
                    shares.lock().unwrap().push((range.start, room));
                }
                toy(&lines, range, number, out, room)
            };
            let unfold = || unfold_chunks(&lines, |_| 1, limit, 0, starts, unfold);
            let (unfolded, taken) = as_if(3, 16, unfold);
            assert_eq!(unfolded, toy_on_one_core(&lines, limit), "within {limit}");
            assert!(taken.at_once > 0 || limit < whole.len(), "within {limit}: {taken:?}");
            // Batches of 4 chunks a thread, of 16 lines each.
            let shares = shares.into_inner().unwrap();
            for batch in shares.chunk_by(|a, b| a.0 / (16 * 12) == b.0 / (16 * 12)) {
                let shared: usize = batch.iter().map(|&(_, room)| room).sum();
                assert!(shared <= limit, "within {limit}: {shared} shared at once");
            }
            assert!(!shares.is_empty());
        }
    }

    /// Chunks begun from a state other than the chunks above them leave are unfolded again in
    /// their turn: wrong starts cost time, never the text.
    #[test]
    fn chunks_from_wrong_starts_are_unfolded_again() {
        let lines = toy_lines(3000);
        let whole = toy_on_one_core(&lines, usize::MAX);
        let every = Taken { at_once: 0, again: lines.len().div_ceil(16) };
        let wrong = |chunks: &[Range<usize>]| vec![Some(-7); chunks.len()];
        assert_eq!(toy_on(3, &lines, usize::MAX, wrong), (whole.clone(), every));
        let unknown = |chunks: &[Range<usize>]| vec![None; chunks.len()];
        assert_eq!(toy_on(3, &lines, usize::MAX, unknown), (whole, every));
    }

    /// Work past its deadline is given up.
    #[test]
    fn work_past_its_deadline_is_given_up() {
        let lines = vec!["a"; 10];
        let spent = Deadline::after(std::time::Duration::ZERO);
        assert!(matches!(each_line(&lines, spent, |line| line.len()), Err(FoldError::OutOfTime)));
    }

    /// A panic on a thread is passed on.
    #[test]
    #[should_panic(expected = "on a thread")]
    fn a_panic_on_a_thread_is_passed_on() {
        let items: Vec<u64> = (0..1000).collect();
        map(&items, |&n| assert!(n != 999, "on a thread"));
    }
}
