//! The thread every run happens on. It has 1 MiB of native stack, the
//! default on wasm32, and an alternate signal stack, so a native stack
//! overflow reaches libFuzzer's crash handler and the input is saved.
//!
//! libFuzzer's `main` replaces Rust's, so Rust's own stack overflow handler
//! is never installed and threads get no alternate signal stack. A
//! `SIGSEGV` from the guard page would then run libFuzzer's handler on the
//! exhausted stack, and the kernel would kill the process before the input
//! is written.

#![allow(unsafe_code)]

use std::sync::mpsc;
use std::sync::{Mutex, Once, OnceLock};
use std::thread;

/// Native stack of the script thread, the default on wasm32 unless
/// `SANDBOLT_FUZZ_THREAD_STACK` sets it in bytes.
pub fn stack() -> usize {
    static STACK: OnceLock<usize> = OnceLock::new();
    *STACK.get_or_init(|| crate::from_env("SANDBOLT_FUZZ_THREAD_STACK", 1 << 20))
}
const SIGNAL_STACK: usize = 256 << 10;

type Job = Box<dyn FnOnce() + Send>;

/// Runs `job` on the script thread and returns its result.
pub fn run<R: Send + 'static>(job: impl FnOnce() -> R + Send + 'static) -> R {
    static WORKER: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (send, receive) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name("sandbolt-script".to_owned())
            .stack_size(stack())
            .spawn(move || {
                handle_overflow_on_this_thread();
                for job in receive {
                    job();
                }
            })
            .expect("the script thread starts");
        Mutex::new(send)
    });
    let (reply, result) = mpsc::sync_channel(1);
    let job: Job = Box::new(move || {
        let _ = reply.send(job());
    });
    worker
        .lock()
        .expect("no run panicked while sending")
        .send(job)
        .expect("the script thread is running");
    result.recv().expect("the script thread replies")
}

/// Gives this thread an alternate signal stack and has the process's
/// `SIGSEGV` and `SIGBUS` handlers run on it.
fn handle_overflow_on_this_thread() {
    static HANDLERS: Once = Once::new();
    HANDLERS.call_once(|| {
        for signal in [libc::SIGSEGV, libc::SIGBUS] {
            // SAFETY: `sigaction` reads and writes only the structs passed
            // to it, which live on this stack. The handler itself is kept.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, std::ptr::null(), &mut action) == 0
                    && action.sa_sigaction != libc::SIG_DFL
                    && action.sa_sigaction != libc::SIG_IGN
                {
                    action.sa_flags |= libc::SA_ONSTACK;
                    libc::sigaction(signal, &action, std::ptr::null_mut());
                }
            }
        }
    });
    // The thread lives as long as the process, so its signal stack does too.
    let stack: &'static mut [u8] = Box::leak(vec![0; SIGNAL_STACK].into_boxed_slice());
    let alternate = libc::stack_t {
        ss_sp: stack.as_mut_ptr().cast(),
        ss_flags: 0,
        ss_size: stack.len(),
    };
    // SAFETY: the stack is leaked, so it outlives the thread that uses it.
    unsafe {
        libc::sigaltstack(&alternate, std::ptr::null_mut());
    }
}
