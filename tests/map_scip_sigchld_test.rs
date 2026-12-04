//! With SIGCHLD ignored (or SA_NOCLDWAIT set) the system reaps children by itself, so their pid may be
//! reused before rust-analyzer's process group is signalled: it never starts then.
//! Its own test binary, since it changes how the whole process handles SIGCHLD.
#![cfg(unix)]
use elo_ctx::map::scip;

#[test]
fn rust_analyzer_never_starts_while_sigchld_is_ignored() {
    // SAFETY: the only test of this binary; nothing else waits on children meanwhile
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_IGN);
    }
    assert!(scip::sigchld_ignored());
    assert!(scip::available().is_none());
    scip::default_sigchld();
    assert!(!scip::sigchld_ignored());

    // default action, but children reaped by the system all the same
    // SAFETY: zeroed sigaction is valid; plain syscall, the only test of this binary
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = libc::SIG_DFL;
        action.sa_flags = libc::SA_NOCLDWAIT;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut());
    }
    assert!(scip::sigchld_ignored());
    assert!(scip::available().is_none());
    scip::default_sigchld();
    assert!(!scip::sigchld_ignored());
}
