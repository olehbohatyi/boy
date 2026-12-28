//! Ctrl+C. The first one only notes that boy is asked to stop: the step that runs ends
//! with an error, and everything is taken back as after any other error. The second one
//! ends boy at once; what it leaves in `temp/` goes with the next command.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};

static ASKED: AtomicBool = AtomicBool::new(false);

extern "C" fn note(_: libc::c_int) {
    ASKED.store(true, Ordering::Relaxed);
}

/// Listen for Ctrl+C and for a plain `kill`.
pub fn listen() {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: `note` only stores into an atomic, which a signal handler may do, and
        // both structures live until the calls return.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut old);
            // Ignored on purpose by whoever started boy, such as `nohup`.
            if old.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            let mut new: libc::sigaction = std::mem::zeroed();
            new.sa_sigaction = note as extern "C" fn(libc::c_int) as libc::sighandler_t;
            // Once only, so the second one ends boy. Without `SA_RESTART` a question that
            // waits for its answer ends too.
            new.sa_flags = libc::SA_RESETHAND;
            libc::sigaction(signal, &new, std::ptr::null_mut());
        }
    }
}

/// In a thread that is not the main one: signals go to the main thread, where they also
/// end a question that waits for its answer.
pub fn leave_to_main() {
    // SAFETY: the set lives until the calls return, and only this thread is changed.
    unsafe {
        let mut signals: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut signals);
        for signal in [libc::SIGINT, libc::SIGTERM] {
            libc::sigaddset(&mut signals, signal);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut());
    }
}

/// Whether boy was asked to stop.
pub fn asked() -> bool {
    ASKED.load(Ordering::Relaxed)
}

/// A file being read for a long step, such as unpacking: reading fails once boy was asked
/// to stop.
pub struct Reader(pub File);

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if asked() {
            return Err(std::io::Error::other("stopped"));
        }
        self.0.read(buf)
    }
}

impl Seek for Reader {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(pos)
    }
}

/// An error when boy was asked to stop: between two steps, before the next one begins.
pub fn check() -> Result<()> {
    if asked() {
        bail!("stopped");
    }
    Ok(())
}
