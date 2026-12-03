//! How the command has glibc's allocator give back what a fold frees: the one place orimoji calls
//! a foreign function, and so the one place it is written with `unsafe`. It is part of the command
//! alone: the library forbids `unsafe` altogether, and leaves the allocator to the program using it.
//!
//! # Why
//!
//! A fold frees much of what it makes before it makes more: `auto` folds its input four ways, one
//! after another, and on every core each thread frees its chunks' work as it goes. glibc keeps what
//! is freed for the process to use again rather than give it back, each thread's share apart; and
//! once a large block is freed, it raises the size from which blocks are mapped on their own (up to
//! 32 MiB), so that later large blocks come from what it keeps too, and stay. On the packed Steam
//! listing, `auto --index` held 375 MiB at its peak on 32 threads and 333 MiB on one, though no more
//! than 220 MiB of it was ever in use at once.
//!
//! Set, the sizes stay where they are put. Blocks from 512 KiB up are mapped alone, and given back
//! as soon as they are freed; and what is free at the end of a heap is given back past 1 MiB, twice
//! that, as glibc keeps the two while it moves them. `auto --index` then peaks at 240 MiB on 32
//! threads and 290 MiB on one, in the same time. Smaller sizes save little more and cost much: the
//! state deflate keeps for each line would be mapped and unmapped for every line, and a
//! line-by-line deflate of the listing would take 2.5 s instead of 0.1. Left at glibc's 128 KiB
//! once the other is set, the size past which a heap is given back has the same effect: 0.6 s.
//!
//! # Why `unsafe`
//!
//! The sizes are glibc's to set, through its C function `mallopt`. Rust's standard library has no
//! way to set an allocator's sizes, and glibc's environment variables are read as the process
//! starts, before a program can set them for itself. And Rust can't check a C function: declaring
//! one is a promise that the declaration matches the function, which only `unsafe` can make. Here
//! it is the declaration that is `unsafe`, and calling the function is safe, since nothing passed
//! to it can harm the program (see the declaration). Another allocator, written in Rust or kept
//! behind a crate's safe interface, would need no `unsafe` here, but would bring a C library or
//! a crate of its own into the build, for two settings.

/// Has glibc map blocks of 512 KiB and more on their own and give back the free end of a heap
/// past 1 MiB, so that what the folds free goes back to the system, unless the environment sets
/// either size already: then it decides. Elsewhere than glibc, nothing.
pub(crate) fn give_back_large_blocks() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    glibc::give_back_large_blocks();
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod glibc {
    use std::ffi::c_int;

    // SAFETY: this is glibc's `int mallopt(int param, int value)`, as `<malloc.h>` declares it,
    // with `c_int` for C's `int`; glibc is the C library every program built for a `gnu` Linux
    // target links. The function is declared safe to call: it only sets the allocator's sizes,
    // under the allocator's own lock, from two plain numbers, so whatever they are it touches no
    // memory of the caller's, and one it doesn't take, it refuses, returning 0. It may be called
    // at any time, on any thread; it is called before any thread but the first exists.
    unsafe extern "C" {
        safe fn mallopt(param: c_int, value: c_int) -> c_int;
    }

    /// `M_TRIM_THRESHOLD` in `<malloc.h>`: the size past which the free end of a heap is given
    /// back.
    const M_TRIM_THRESHOLD: c_int = -1;

    /// `M_MMAP_THRESHOLD` in `<malloc.h>`: the size from which blocks are mapped on their own.
    const M_MMAP_THRESHOLD: c_int = -3;

    /// The size from which orimoji has blocks mapped on their own: 512 KiB, above the state
    /// deflate keeps for each line, which zlib-rs makes one block of some 370 KiB, and reached by
    /// the folded text of a chunk of lines as it grows (see the module's documentation).
    const MAPPED_FROM: c_int = 512 << 10;

    /// The size past which orimoji has the free end of a heap given back: twice [`MAPPED_FROM`],
    /// as glibc keeps the two while it moves them.
    const TRIMMED_PAST: c_int = 2 * MAPPED_FROM;

    /// [`super::give_back_large_blocks`], on glibc. Refused, glibc goes on as before: nothing
    /// depends on the sizes but how much memory the process holds.
    pub(super) fn give_back_large_blocks() {
        if !set_by_environment() {
            mallopt(M_MMAP_THRESHOLD, MAPPED_FROM);
            mallopt(M_TRIM_THRESHOLD, TRIMMED_PAST);
        }
    }

    /// Whether the environment sets either size, by glibc's tunables
    /// (`GLIBC_TUNABLES=glibc.malloc.mmap_threshold=…`, `…trim_threshold=…`) or by its older
    /// variables (`MALLOC_MMAP_THRESHOLD_`, `MALLOC_TRIM_THRESHOLD_`).
    fn set_by_environment() -> bool {
        let tunables = std::env::var("GLIBC_TUNABLES").ok();
        let variables = ["MALLOC_MMAP_THRESHOLD_", "MALLOC_TRIM_THRESHOLD_"];
        let variable = variables.iter().any(|name| std::env::var_os(name).is_some());
        sets_sizes(tunables.as_deref(), variable)
    }

    /// Whether `tunables`, glibc's (`name=value`, by colons), set either size, or `variable` says
    /// one of the older variables does.
    fn sets_sizes(tunables: Option<&str>, variable: bool) -> bool {
        let sizes = ["glibc.malloc.mmap_threshold=", "glibc.malloc.trim_threshold="];
        let sets = |tunable: &str| sizes.iter().any(|size| tunable.starts_with(size));
        variable || tunables.is_some_and(|tunables| tunables.split(':').any(sets))
    }

    #[cfg(test)]
    mod tests {
        use super::sets_sizes;

        /// Either size, set either way, is the environment's, among other tunables or alone;
        /// another tunable isn't.
        #[test]
        fn the_environment_sets_the_sizes_either_way() {
            let among = "glibc.malloc.arena_max=2:glibc.malloc.mmap_threshold=131072";
            assert!(sets_sizes(Some(among), false));
            assert!(sets_sizes(Some("glibc.malloc.trim_threshold=0"), false));
            assert!(sets_sizes(None, true));
            assert!(!sets_sizes(Some("glibc.malloc.arena_max=2"), false));
            assert!(!sets_sizes(Some(""), false));
            assert!(!sets_sizes(None, false));
        }
    }
}
