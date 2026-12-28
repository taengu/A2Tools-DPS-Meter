//! Thread priority for the threads that must keep up with the game (see the
//! Windows twin). Left as it is here: raising a thread's priority on Linux
//! needs a right the meter does not have (CAP_SYS_NICE).

/// Run the calling thread above normal priority; false, as nothing changes.
pub fn raise_current_thread() -> bool {
    false
}
