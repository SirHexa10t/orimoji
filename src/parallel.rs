//! Work spread over the machine's threads, with results that never depend on how many there are:
//! the work is cut into pieces by the input alone (lines into chunks of about [`CHUNK_BYTES`]),
//! what each piece gives is put back in the pieces' order, and what is added up is added up the
//! same whichever thread took which piece. Nothing here needs more than the standard library.

use crate::deadline::Deadline;
use crate::error::FoldError;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

/// About how many bytes of lines a chunk holds: enough that a thread spends far longer on one than
/// on taking it, few enough that a large text gives every thread many.
pub(crate) const CHUNK_BYTES: usize = 1 << 18;

/// How many threads work at once: as many as the machine runs, as it says (a container's limit or
/// a process's allowed CPUs included).
pub(crate) fn threads() -> usize {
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
    let mut chunks = Vec::new();
    let (mut start, mut bytes) = (0, 0);
    for (at, item) in items.iter().enumerate() {
        bytes += size(item);
        if bytes >= CHUNK_BYTES {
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
