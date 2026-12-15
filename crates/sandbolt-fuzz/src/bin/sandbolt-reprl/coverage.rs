//! Edge coverage for Fuzzilli, and the one inherited descriptor that has to
//! stay shared with it.
//!
//! A build with `-Cpasses=sancov-module` and LLVM's trace-pc-guard option
//! calls `__sanitizer_cov_trace_pc_guard_init` once with the bounds of every
//! guard in the binary, and `__sanitizer_cov_trace_pc_guard` on each edge it
//! runs. Fuzzilli shares a 2 MiB region whose first four bytes hold the edge
//! count and the rest one bit per edge. Each guard holds its edge's bit
//! number until the edge first runs, then zero, so an edge costs one load
//! after that. Fuzzilli reads the bits after each execution, and the guards
//! are numbered again for the next one.
//!
//! The C symbols called by the instrumentation, the shared memory mapping,
//! and the guards require unsafe code. Keeping Fuzzilli's output descriptor
//! also requires unsafe code because the file offset must stay shared with
//! Fuzzilli. Reopening `/dev/fd/103` would create a separate file
//! description and Fuzzilli would read nothing.
//!
//! This crate isn't published. No published crate uses unsafe code.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU32, Ordering::Relaxed};

/// The size of Fuzzilli's shared region (`SHM_SIZE` in libcoverage).
const SHM_SIZE: usize = 0x20_0000;
/// The most edges the region has bits for, bit 0 included.
const MAX_EDGES: usize = (SHM_SIZE - 4) * 8;

const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_SHARED: i32 = 1;
/// x86-64's value. Other architectures differ, and the shim builds for
/// x86-64 Linux only.
const O_NOFOLLOW: i32 = 0o400_000;

unsafe extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64)
    -> *mut c_void;
}

static GUARDS_START: AtomicPtr<u32> = AtomicPtr::new(ptr::null_mut());
static GUARDS_STOP: AtomicPtr<u32> = AtomicPtr::new(ptr::null_mut());
/// The edge bits, four bytes into the shared region.
static EDGES: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());

/// Records the guard section bounds before `main`. Every module in this
/// statically linked binary supplies the same bounds. The instrumentation
/// skips guards set to zero, so they stay disabled until the region is
/// mapped.
#[unsafe(no_mangle)]
extern "C" fn __sanitizer_cov_trace_pc_guard_init(start: *mut u32, stop: *mut u32) {
    if start != stop && GUARDS_START.load(Relaxed).is_null() {
        GUARDS_STOP.store(stop, Relaxed);
        GUARDS_START.store(start, Relaxed);
    }
}

/// Runs on each instrumented edge. LLVM skips instrumentation for functions
/// named `__sanitizer_*`. This one clears the guard before calling anything
/// else so those calls can't trigger the same guard again.
#[unsafe(no_mangle)]
unsafe extern "C" fn __sanitizer_cov_trace_pc_guard(guard: *mut u32) {
    // SAFETY: `guard` points to an aligned slot in the guard section. The
    // section lives for the entire process. Other threads access the slot
    // only atomically.
    let guard = unsafe { AtomicU32::from_ptr(guard) };
    let index = guard.load(Relaxed);
    if index == 0 {
        return;
    }
    guard.store(0, Relaxed);
    let edges = EDGES.load(Relaxed);
    // SAFETY: Guards become nonzero only after the region is mapped and
    // `EDGES` is set. Guard numbers are below `MAX_EDGES`, so the byte lies
    // inside the mapping. The region stays mapped for the life of the
    // process.
    let byte = unsafe { AtomicU8::from_ptr(edges.wrapping_add(index as usize / 8)) };
    byte.fetch_or(1 << (index % 8), Relaxed);
}

/// Numbers the guards again so the next execution sets its own bits.
/// Fuzzilli's targets call it by this name, which also keeps the
/// instrumentation out of it.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn __sanitizer_cov_reset_edgeguards() {
    let start = GUARDS_START.load(Relaxed);
    if start.is_null() || EDGES.load(Relaxed).is_null() {
        return;
    }
    for index in 1..=guard_count() {
        // SAFETY: the guard lies inside the section, as `guard_count` says.
        let guard = unsafe { AtomicU32::from_ptr(start.wrapping_add(index - 1)) };
        guard.store(index as u32, Relaxed);
    }
}

/// The number of guards that get a bit, which is every guard unless the
/// binary has more edges than the region has bits.
fn guard_count() -> usize {
    let start = GUARDS_START.load(Relaxed) as usize;
    let stop = GUARDS_STOP.load(Relaxed) as usize;
    ((stop - start) / 4).min(MAX_EDGES - 1)
}

/// Maps Fuzzilli's region `/dev/shm/<id>`, writes the edge count to it, and
/// numbers the guards. Returns the edge count, which is zero for a build
/// without the instrumentation. Like `shm_open`, it takes a single name and
/// follows no symbolic link, so the id can't name a file elsewhere.
pub(crate) fn map_region(id: &str) -> io::Result<u32> {
    if id.is_empty() || id == "." || id == ".." || id.contains('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a shared memory name is one path component",
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(O_NOFOLLOW)
        .open(format!("/dev/shm/{id}"))?;
    if file.metadata()?.len() < SHM_SIZE as u64 {
        return Err(io::Error::other(format!(
            "/dev/shm/{id} is smaller than {SHM_SIZE} bytes"
        )));
    }
    // SAFETY: The open file has at least `SHM_SIZE` bytes. The new shared
    // mapping lasts for the entire process even after the file closes.
    let region = unsafe {
        mmap(
            ptr::null_mut(),
            SHM_SIZE,
            PROT_READ | PROT_WRITE,
            MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    if region as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    let region = region.cast::<u8>();
    let count = if GUARDS_START.load(Relaxed).is_null() {
        0
    } else {
        guard_count() as u32
    };
    // SAFETY: the region starts page-aligned with the four-byte edge count.
    unsafe { AtomicU32::from_ptr(region.cast::<u32>()) }.store(count, Relaxed);
    EDGES.store(region.wrapping_add(4), Relaxed);
    __sanitizer_cov_reset_edgeguards();
    Ok(count)
}

/// Takes the descriptor `fd`, inherited open from the parent, as a file
/// that shares its offset with the parent. `None` when it isn't open.
pub(crate) fn inherited(fd: RawFd) -> Option<File> {
    std::fs::symlink_metadata(format!("/proc/self/fd/{fd}")).ok()?;
    // SAFETY: the descriptor is open, and nothing else in this process uses
    // or closes it. The file owns it from here on.
    Some(unsafe { File::from_raw_fd(fd) })
}
