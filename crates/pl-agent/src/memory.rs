//! The memory the agent has freed goes back to the system while no one uses the agent.
//!
//! glibc keeps what each thread frees in that thread's own arena. With four screens (7680×2160 in all) the
//! agent's connections and the list's pictures left about 0.9 GB that nothing used, after a few connections
//! from the phone: 637 → 800 → 825 → 858 → 887 MB, flat after that (03/12/2026, the desktop with NVIDIA).
//! One `malloc_trim(0)` brought it from 879 MB to 288 MB at once: freed memory, not a leak.
//!
//! So every half minute, while no viewer, command or request of Claude's is on (`busy`), the agent gives it
//! back. Never during a use: a trim takes each arena's lock in turn, and frames are encoded meanwhile.
//! No unit test: whether glibc keeps a freed block depends on the heap's state, and a test of it in a process
//! where other tests allocate at the same time measures them too. The check is the agent's own memory around
//! connections, on a real computer (tests/0.1.0-fix-2026-12-03).

use std::time::Duration;

/// How often an idle agent gives its freed memory back.
const EVERY: Duration = Duration::from_secs(30);

/// Start giving freed memory back, in a thread of its own, for as long as the agent runs.
pub fn start() {
    let spawned = std::thread::Builder::new().name("pl-trim".to_owned()).spawn(|| {
        loop {
            std::thread::sleep(EVERY);
            if crate::busy::idle_for().is_some() {
                trim();
            }
        }
    });
    if let Err(e) = spawned {
        eprintln!("[memory] not started: {e}");
    }
}

/// Give the memory the allocator holds unused back to the system now.
pub fn trim() {
    // SAFETY: a plain call into glibc; it only returns free memory.
    unsafe {
        libc::malloc_trim(0);
    }
}
