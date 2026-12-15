//! Appends one line per failure to the file named by
//! `SANDBOLT_FUZZ_FAILURES`. In fork mode libFuzzer discards worker output,
//! so the log preserves the reason for each failure. Each line looks like
//! this:
//!
//! ```text
//! <target> <SHA-1 of the input> <length> <class> wall=<ms>ms <detail> <message>
//! ```
//!
//! A single `write` per line keeps workers from interleaving their output
//! in a shared file. libFuzzer uses the same SHA-1 to name the input
//! artifact.
//!
//! Wall time is the elapsed time since the input started running. It
//! includes delays on a busy machine, so a late return shows up as a slow
//! run.
//!
//! Depending on the failure class, the detail is the panic location
//! (`panic`), the time past the deadline (`late`), or the amount of host
//! memory held at failure (`memory`).
//!
//! Only the signal reports a native stack overflow because the handler on
//! the alternate stack can't safely log it. If an input hangs, libFuzzer
//! times out and marks the artifact as a timeout.

use std::fmt::{self, Write as _};
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

static FILE: OnceLock<Option<File>> = OnceLock::new();
static TARGET: OnceLock<&'static str> = OnceLock::new();
static EPOCH: OnceLock<Instant> = OnceLock::new();
static DIGEST: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];
static LENGTH: AtomicU64 = AtomicU64::new(0);
/// When the current input began, in nanoseconds past `EPOCH`.
static STARTED: AtomicU64 = AtomicU64::new(0);
/// Whether the current input already has its line.
static RECORDED: AtomicBool = AtomicBool::new(false);

/// Notes the input a target is about to run. The first call opens the file
/// and adds a panic hook in front of libFuzzer's.
pub fn begin(target: &'static str, data: &[u8]) {
    let file = FILE.get_or_init(|| {
        let path = std::env::var_os("SANDBOLT_FUZZ_FAILURES")?;
        let file = OpenOptions::new().create(true).append(true).open(&path);
        let file = file.unwrap_or_else(|error| {
            panic!("can't open {}: {error}", std::path::Path::new(&path).display())
        });
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let message = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                .unwrap_or("a panic without a message");
            match info.location() {
                Some(location) => record("panic", format_args!("{location}"), format_args!("{message}")),
                None => record("panic", format_args!("-"), format_args!("{message}")),
            }
            previous(info);
        }));
        Some(file)
    });
    if file.is_none() {
        return;
    }
    let _ = TARGET.set(target);
    let epoch = *EPOCH.get_or_init(Instant::now);
    for (word, value) in DIGEST.iter().zip(sha1(data)) {
        word.store(value, Relaxed);
    }
    LENGTH.store(data.len() as u64, Relaxed);
    STARTED.store(epoch.elapsed().as_nanos() as u64, Relaxed);
    RECORDED.store(false, Relaxed);
}

/// Records a return `by` past the deadline beyond the grace.
pub fn late(by: Duration) {
    record(
        "late",
        format_args!("late={}ms", by.as_millis()),
        format_args!("returned past the grace after the deadline"),
    );
}

/// Records host memory past the limit. It allocates nothing, since the
/// allocator calls it.
pub fn memory(held: usize, largest: usize, limit: usize) {
    record(
        "memory",
        format_args!("held={}MiB", held >> 20),
        format_args!(
            "host memory past the limit of {} MiB, largest allocation {} MiB",
            limit >> 20,
            largest >> 20
        ),
    );
}

/// Appends the current input's line, once per input. It allocates nothing.
fn record(class: &str, detail: fmt::Arguments<'_>, message: fmt::Arguments<'_>) {
    let Some(Some(file)) = FILE.get() else {
        return;
    };
    if RECORDED.swap(true, Relaxed) {
        return;
    }
    let mut line = Line::default();
    let target = TARGET.get().copied().unwrap_or("?");
    let _ = write!(line, "{target} ");
    for word in &DIGEST {
        let _ = write!(line, "{:08x}", word.load(Relaxed));
    }
    let wall = EPOCH.get().map_or(0, |epoch| {
        let now = epoch.elapsed().as_nanos() as u64;
        now.saturating_sub(STARTED.load(Relaxed)) / 1_000_000
    });
    let _ = write!(line, " {} {class} wall={wall}ms {detail} {message}", LENGTH.load(Relaxed));
    let _ = (&*file).write(line.finish());
}

/// A line built on the stack, with line breaks in it turned to spaces and
/// anything past its capacity dropped.
struct Line {
    bytes: [u8; 1024],
    len: usize,
}

impl Default for Line {
    fn default() -> Self {
        Self { bytes: [0; 1024], len: 0 }
    }
}

impl Line {
    fn finish(&mut self) -> &[u8] {
        let end = self.len.min(self.bytes.len() - 1);
        self.bytes[end] = b'\n';
        &self.bytes[..=end]
    }
}

impl fmt::Write for Line {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for &byte in text.as_bytes() {
            if self.len + 1 >= self.bytes.len() {
                break;
            }
            self.bytes[self.len] = if byte == b'\n' || byte == b'\r' { b' ' } else { byte };
            self.len += 1;
        }
        Ok(())
    }
}

/// SHA-1, which libFuzzer names artifacts by.
fn sha1(data: &[u8]) -> [u32; 5] {
    let mut state: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let bits = (data.len() as u64).wrapping_mul(8);
    let mut tail = [0u8; 128];
    let full = data.len() / 64 * 64;
    let rest = &data[full..];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let tail_len = if rest.len() < 56 { 64 } else { 128 };
    tail[tail_len - 8..tail_len].copy_from_slice(&bits.to_be_bytes());
    for block in data[..full].chunks_exact(64).chain(tail[..tail_len].chunks_exact(64)) {
        let mut w = [0u32; 80];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let next = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::sha1;

    fn hex(data: &[u8]) -> String {
        sha1(data).iter().map(|word| format!("{word:08x}")).collect()
    }

    #[test]
    fn sha1_matches_known_digests() {
        assert_eq!(hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        assert_eq!(hex(&[b'a'; 1000]), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
        // Lengths where the padding spills into a second block, or doesn't.
        assert_eq!(hex(&[b'a'; 55]), "c1c8bbdc22796e28c0e15163d20899b65621d65a");
        assert_eq!(hex(&[b'a'; 56]), "c2db330f6083854c99d4b5bfb6e8f29f201be699");
        assert_eq!(hex(&[b'a'; 64]), "0098ba824b5c16427bd7a1122a5a442a25ec644d");
        assert_eq!(hex(&[b'a'; 119]), "ee971065aaa017e0632a8ca6c77bb3bf8b1dfc56");
    }
}
