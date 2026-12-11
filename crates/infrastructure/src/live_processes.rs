//! Agent processes still running, parked or in a turn, so quitting can ask each to stop.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub(crate) struct LiveProcesses(Arc<Mutex<HashSet<u32>>>);

impl LiveProcesses {
    /// Note a started process until the returned guard is dropped, once it has ended.
    pub(crate) fn track(&self, pid: u32) -> ProcessTracking {
        self.0.lock().expect("live processes").insert(pid);
        ProcessTracking {
            live: self.clone(),
            pid,
        }
    }

    /// Nothing else ends them as the app quits: a process with background work does not end
    /// when its input closes, and a killed one leaves that work running.
    pub(crate) fn ask_all_to_stop(&self) {
        for pid in self.0.lock().expect("live processes").iter() {
            ask_to_stop(*pid);
        }
    }
}

/// Forgets the process when dropped, once it has ended.
pub(crate) struct ProcessTracking {
    live: LiveProcesses,
    pid: u32,
}

impl Drop for ProcessTracking {
    fn drop(&mut self) {
        self.live
            .0
            .lock()
            .expect("live processes")
            .remove(&self.pid);
    }
}

/// SIGTERM: Claude and Codex both stop the commands they started, then exit.
pub(crate) fn ask_to_stop(pid: u32) {
    if let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
}
