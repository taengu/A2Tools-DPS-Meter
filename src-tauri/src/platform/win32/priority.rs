//! Thread priority for the few threads that must keep up with the game:
//! packet capture, the parser, the meter's update and Floating Numbers'
//! sender.
//!
//! In a crowded fight the game keeps every core busy, and at normal priority
//! these threads waited for a core each time one handed the shared combat
//! data to another: the parser fell up to 9 s behind in each burst of an
//! Abyss boss fight and every update took 200-500 ms, for work that takes
//! milliseconds (2026-12-29). Above normal, they get a core when they wake.
//! They use little CPU, so the game loses nothing it would notice.

use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};

/// Run the calling thread above normal priority for the rest of its life.
/// False if the system refused.
pub fn raise_current_thread() -> bool {
    // SAFETY: GetCurrentThread returns a pseudo handle for the calling
    // thread, which needs no closing; SetThreadPriority only reads it.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) }.is_ok()
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};

    #[test]
    fn a_raised_thread_runs_above_normal_and_others_do_not() {
        let raised = std::thread::spawn(|| {
            let ok = super::raise_current_thread();
            // SAFETY: as in raise_current_thread.
            (ok, unsafe { GetThreadPriority(GetCurrentThread()) })
        })
        .join()
        .unwrap();
        assert_eq!(raised, (true, THREAD_PRIORITY_ABOVE_NORMAL.0));
        // SAFETY: as above, for this thread, which was never raised.
        let other = std::thread::spawn(|| unsafe { GetThreadPriority(GetCurrentThread()) }).join().unwrap();
        assert_eq!(other, 0, "a thread starts at normal priority");
    }
}
