//! Parallel downloads: one file in pieces, from several mirrors (or several
//! connections to one server) at once.
//!
//! The file is cut into pieces that wait in a queue. Every connection takes
//! the next piece, asks its mirror for that byte range, and writes it in
//! place. A fast mirror simply takes more pieces than a slow one. When the
//! queue is empty, a connection with nothing to do takes a copy of the piece
//! that is furthest behind and fetches the rest of it, so one slow mirror
//! cannot hold up the end; the first to finish wins. A mirror that fails
//! three times in a row is dropped, and its piece goes back in the queue
//! (from where it got to). Mirrors are only used when they have the file at
//! the same size; with a SHA-256 (Metalink or `Digest`) the file is checked
//! at the end.

use crate::http::{part_path, Transfer};
use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Smaller files are not worth splitting.
pub const MIN_SIZE: i64 = 4 << 20;
/// Connections to one server when it is the only one.
pub const SINGLE_SOURCE_CONNECTIONS: usize = 4;
/// Connections per mirror when there are several.
pub const PER_MIRROR: usize = 2;
pub const MAX_CONNECTIONS: usize = 12;
const MAX_FAILS: u32 = 3;

struct Piece {
    start: u64,
    len: u64,
    /// bytes from `start` that are written
    have: AtomicU64,
    done: AtomicBool,
    /// connections working on it
    copies: AtomicU32,
}

struct Shared {
    pieces: Vec<Piece>,
    queue: Mutex<VecDeque<usize>>,
    file: File,
    transfer: Arc<Transfer>,
    /// connections still working, per source
    alive: Vec<AtomicU32>,
    left: AtomicU64,
    /// the last thing that went wrong, for when every mirror gave up
    error: Mutex<Option<String>>,
}

/// How big the pieces are for `size` bytes over `connections`.
pub fn piece_size(size: u64, connections: usize) -> u64 {
    (size / (connections as u64 * 8)).clamp(1 << 20, 16 << 20)
}

/// How many connections each source gets.
pub fn connections(sources: usize) -> Vec<usize> {
    if sources <= 1 {
        return vec![SINGLE_SOURCE_CONNECTIONS];
    }
    let per = PER_MIRROR.min((MAX_CONNECTIONS / sources).max(1));
    vec![per; sources.min(MAX_CONNECTIONS)]
}

/// Fetch `size` bytes from `sources` (all checked) into `path`'s .part
/// file, then give it its name.
pub fn download(
    sources: &[String],
    size: u64,
    path: &Path,
    t: &Arc<Transfer>,
) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let part = part_path(path);
    let file = File::options()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&part)
        .map_err(|e| format!("Cannot write {}: {e}", part.display()))?;
    file.set_len(size)
        .map_err(|e| format!("Not enough room for {}: {e}", path.display()))?;
    let conns = connections(sources.len());
    let total_conns: usize = conns.iter().sum();
    let step = piece_size(size, total_conns);
    let pieces: Vec<Piece> = (0..size.div_ceil(step))
        .map(|i| Piece {
            start: i * step,
            len: step.min(size - i * step),
            have: AtomicU64::new(0),
            done: AtomicBool::new(false),
            copies: AtomicU32::new(0),
        })
        .collect();
    let shared = Arc::new(Shared {
        queue: Mutex::new((0..pieces.len()).collect()),
        left: AtomicU64::new(pieces.len() as u64),
        pieces,
        file,
        transfer: t.clone(),
        alive: conns.iter().map(|n| AtomicU32::new(*n as u32)).collect(),
        error: Mutex::new(None),
    });
    t.total.store(size as i64, Ordering::Relaxed);
    t.sources.store(sources.len(), Ordering::Relaxed);
    t.connections.store(total_conns, Ordering::Relaxed);

    let workers: Vec<_> = sources
        .iter()
        .zip(&conns)
        .enumerate()
        .flat_map(|(i, (src, n))| std::iter::repeat_n((i, src.clone()), *n))
        .map(|(i, src)| {
            let s = shared.clone();
            std::thread::spawn(move || worker(&s, i, &src))
        })
        .collect();
    for w in workers {
        let _ = w.join();
    }
    if t.cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }
    if shared.left.load(Ordering::Relaxed) > 0 {
        let e = shared
            .error
            .lock()
            .ok()
            .and_then(|e| e.clone())
            .unwrap_or_else(|| "No mirror could send the file".into());
        return Err(e);
    }
    shared.file.sync_all().map_err(|e| e.to_string())?;
    std::fs::rename(&part, path).map_err(|e| e.to_string())
}

/// What a connection does next: a piece from the queue, else a copy of the
/// piece that is furthest behind, else nothing (it stops).
fn next_piece(s: &Shared) -> Option<usize> {
    if let Some(i) = s.queue.lock().ok()?.pop_front() {
        return Some(i);
    }
    s.pieces
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.done.load(Ordering::Relaxed) && p.copies.load(Ordering::Relaxed) < 2)
        .min_by_key(|(_, p)| p.have.load(Ordering::Relaxed) * 1000 / p.len.max(1))
        .map(|(i, _)| i)
}

fn worker(s: &Shared, index: usize, source: &str) {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(30))
        .user_agent(concat!("SplashOS-Downloads/", env!("CARGO_PKG_VERSION")))
        .build();
    let mut fails = 0;
    while let Some(i) = next_piece(s) {
        if s.transfer.cancel.load(Ordering::Relaxed) || s.left.load(Ordering::Relaxed) == 0 {
            return;
        }
        let p = &s.pieces[i];
        p.copies.fetch_add(1, Ordering::Relaxed);
        let r = fetch_piece(s, &agent, source, p);
        let copies = p.copies.fetch_sub(1, Ordering::Relaxed) - 1;
        match r {
            Ok(()) => fails = 0,
            Err(e) => {
                fails += 1;
                if let Ok(mut err) = s.error.lock() {
                    *err = Some(e);
                }
                // nobody else has it: back in the queue, from where it got to
                if !p.done.load(Ordering::Relaxed) && copies == 0 {
                    if let Ok(mut q) = s.queue.lock() {
                        q.push_front(i);
                    }
                }
                if fails >= MAX_FAILS {
                    // the last connection to this mirror: it is dropped
                    if s.alive[index].fetch_sub(1, Ordering::Relaxed) == 1 {
                        s.transfer.sources.fetch_sub(1, Ordering::Relaxed);
                    }
                    return;
                }
                std::thread::sleep(Duration::from_millis(500 * fails as u64));
            }
        }
    }
}

fn fetch_piece(s: &Shared, agent: &ureq::Agent, source: &str, p: &Piece) -> Result<(), String> {
    let from = p.have.load(Ordering::Relaxed);
    if from >= p.len {
        finish(s, p);
        return Ok(());
    }
    let (a, b) = (p.start + from, p.start + p.len - 1);
    let r = agent
        .get(source)
        .set("Range", &format!("bytes={a}-{b}"))
        .call()
        .map_err(|e| format!("{source}: {e}"))?;
    let ok = r.status() == 206
        && r.header("content-range")
            .is_some_and(|c| c.trim().starts_with(&format!("bytes {a}-")));
    if !ok {
        return Err(format!("{source} does not send pieces of the file"));
    }
    let mut body = r.into_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut pos = from;
    while pos < p.len {
        if p.done.load(Ordering::Relaxed) || s.transfer.cancel.load(Ordering::Relaxed) {
            // another copy finished it, or the user stopped
            return Ok(());
        }
        let want = buf.len().min((p.len - pos) as usize);
        let n = body
            .read(&mut buf[..want])
            .map_err(|e| format!("{source}: {e}"))?;
        if n == 0 {
            return Err(format!("{source} stopped sending"));
        }
        s.file
            .write_all_at(&buf[..n], p.start + pos)
            .map_err(|e| e.to_string())?;
        pos += n as u64;
        // count each byte of the file once, whichever copy wrote it
        let before = p.have.fetch_max(pos, Ordering::Relaxed);
        if pos > before {
            s.transfer
                .received
                .fetch_add((pos - before) as i64, Ordering::Relaxed);
        }
    }
    finish(s, p);
    Ok(())
}

/// The piece is complete. Two connections can find that out; it counts once.
fn finish(s: &Shared, p: &Piece) {
    if !p.done.swap(true, Ordering::Relaxed) {
        s.left.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The SHA-256 of a file, lowercase hex.
pub fn sha256_of(path: &Path) -> Result<String, String> {
    use sha2::Digest;
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::mirror;

    #[test]
    fn sizes() {
        assert_eq!(piece_size(4 << 20, 4), 1 << 20, "at least 1 MiB");
        assert_eq!(piece_size(10 << 30, 8), 16 << 20, "at most 16 MiB");
        assert_eq!(connections(1), [4]);
        assert_eq!(connections(3), [2, 2, 2]);
        assert_eq!(connections(20).len(), 12);
    }

    fn body(n: usize) -> Arc<Vec<u8>> {
        Arc::new(
            (0..n as u32)
                .map(|i| (i.wrapping_mul(2654435761) >> 24) as u8)
                .collect(),
        )
    }

    #[test]
    fn a_piece_that_is_all_there_counts() {
        // the last byte is written, but the connection that wrote it has not
        // said so yet, when another one takes a copy of the piece
        let dir = std::env::temp_dir().join(format!("splash-piece-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let s = Shared {
            pieces: vec![Piece {
                start: 0,
                len: 10,
                have: AtomicU64::new(10),
                done: AtomicBool::new(false),
                copies: AtomicU32::new(1),
            }],
            queue: Mutex::default(),
            file: File::create(dir.join("x")).unwrap(),
            transfer: Transfer::new(),
            alive: vec![AtomicU32::new(2)],
            left: AtomicU64::new(1),
            error: Mutex::new(None),
        };
        for _ in 0..2 {
            fetch_piece(&s, &ureq::Agent::new(), "", &s.pieces[0]).unwrap();
            assert_eq!(s.left.load(Ordering::Relaxed), 0, "counted once");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn from_several_mirrors() {
        let data = body(9 << 20);
        let fast = mirror(data.clone(), true, 0, None, vec![]);
        let slow = mirror(data.clone(), true, 40, None, vec![]);
        let flaky = mirror(data.clone(), true, 0, Some(1), vec![]);
        let sources = vec![fast.clone(), slow.clone(), flaky];
        let dir = std::env::temp_dir().join(format!("splash-parallel-{}", std::process::id()));
        let path = dir.join("disk.img");
        let t = Transfer::new();
        download(&sources, data.len() as u64, &path, &t).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), *data);
        assert_eq!(
            t.received.load(Ordering::Relaxed),
            data.len() as i64,
            "every byte counted once"
        );

        // a mirror that always fails is dropped; the slow one does it all
        let small = body(6 << 20);
        let slower = mirror(small.clone(), true, 60, None, vec![]);
        let broken = mirror(small.clone(), true, 0, Some(0), vec![]);
        let t = Transfer::new();
        download(
            &[broken, slower],
            small.len() as u64,
            &dir.join("small.img"),
            &t,
        )
        .unwrap();
        assert_eq!(std::fs::read(dir.join("small.img")).unwrap(), *small);
        assert_eq!(
            t.sources.load(Ordering::Relaxed),
            1,
            "the broken mirror was dropped"
        );
        // a checksum to compare with
        use sha2::Digest;
        let want: String = sha2::Sha256::digest(&*data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(sha256_of(&path).unwrap(), want);
        // mirrors the server names (Link: rel=duplicate) and the user's;
        // those without pieces, or with another file, are not used
        let other = mirror(body(1 << 20), true, 0, None, vec![]);
        let noranges = mirror(data.clone(), false, 0, None, vec![]);
        let main = mirror(
            data.clone(),
            true,
            0,
            None,
            vec![slow.clone(), other.clone()],
        );
        let found =
            crate::http::examine(&main, &[noranges.clone(), fast.clone(), slow.clone()]).unwrap();
        assert!(found.parallel() && found.head.size == data.len() as i64);
        let why: Vec<_> = found
            .mirrors
            .iter()
            .map(|(u, r)| (u.as_str(), r.clone().err()))
            .collect();
        assert_eq!(
            why,
            [
                (slow.as_str(), None),
                (other.as_str(), Some("Another file: 1.0 MB".to_string())),
                (
                    noranges.as_str(),
                    Some("Does not send the file in pieces".to_string())
                ),
                (fast.as_str(), None),
            ]
        );
        assert_eq!(found.usable(), [slow, fast]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
