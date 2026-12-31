//! `Read + Seek` over ranged fetches (the worker's content requests, an S3
//! storage in core's fallback): the parsers seek over the media data, so
//! only the blocks they read are fetched.

use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

/// Bytes fetched per request.
pub const BLOCK: u64 = 256 * 1024;
/// Blocks kept (a parser that jumps between the head and the tail of a
/// file does not refetch either).
const CACHED: usize = 4;
/// Most bytes one reader fetches: a file whose tags would need more is
/// given up on (no data), so a crafted file cannot make a probe read a
/// whole video.
pub const BUDGET: u64 = 128 * 1024 * 1024;

/// A reader over `size` bytes that `fetch` returns range by range.
pub struct RangeReader<F> {
    fetch: F,
    size: u64,
    pos: u64,
    fetched: u64,
    /// `(block start, bytes)`, most recently used last.
    cache: Vec<(u64, Vec<u8>)>,
}

impl<F: FnMut(Range<u64>) -> io::Result<Vec<u8>>> RangeReader<F> {
    pub fn new(size: u64, fetch: F) -> Self {
        Self {
            fetch,
            size,
            pos: 0,
            fetched: 0,
            cache: Vec::with_capacity(CACHED),
        }
    }

    /// The block starting at `start`, fetched unless cached.
    fn block(&mut self, start: u64) -> io::Result<&[u8]> {
        if let Some(i) = self.cache.iter().position(|(s, _)| *s == start) {
            let hit = self.cache.remove(i);
            self.cache.push(hit);
        } else {
            let end = (start + BLOCK).min(self.size);
            self.fetched += end - start;
            if self.fetched > BUDGET {
                return Err(io::Error::other("media probe read budget exceeded"));
            }
            let data = (self.fetch)(start..end)?;
            if data.len() as u64 != end - start {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "short ranged read",
                ));
            }
            if self.cache.len() == CACHED {
                self.cache.remove(0);
            }
            self.cache.push((start, data));
        }
        Ok(&self.cache.last().expect("just pushed").1)
    }
}

impl<F: FnMut(Range<u64>) -> io::Result<Vec<u8>>> Read for RangeReader<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let start = self.pos / BLOCK * BLOCK;
        let offset = (self.pos - start) as usize;
        let block = self.block(start)?;
        let n = buf.len().min(block.len() - offset);
        buf[..n].copy_from_slice(&block[offset..offset + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl<F> Seek for RangeReader<F> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.size.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = target
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_seeks_across_blocks_fetching_each_once() {
        let data: Vec<u8> = (0..(BLOCK * 3 + 10)).map(|i| (i % 251) as u8).collect();
        let mut calls = Vec::new();
        let mut r = RangeReader::new(data.len() as u64, |range: Range<u64>| {
            calls.push(range.clone());
            Ok(data[range.start as usize..range.end as usize].to_vec())
        });
        let mut buf = vec![0u8; 20];
        r.seek(SeekFrom::Start(BLOCK - 10)).unwrap();
        r.read_exact(&mut buf).unwrap();
        assert_eq!(buf, data[(BLOCK - 10) as usize..(BLOCK + 10) as usize]);
        r.seek(SeekFrom::End(-4)).unwrap();
        let mut tail = Vec::new();
        r.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, data[data.len() - 4..]);
        r.seek(SeekFrom::Start(0)).unwrap();
        r.read_exact(&mut buf).unwrap();
        assert_eq!(buf, data[..20]);
        drop(r);
        assert_eq!(
            calls,
            [0..BLOCK, BLOCK..2 * BLOCK, 3 * BLOCK..3 * BLOCK + 10],
            "every block once"
        );
    }

    #[test]
    fn fetch_errors_and_short_reads_surface() {
        let mut r = RangeReader::new(10, |_| Err(io::Error::other("gone")));
        assert!(r.read(&mut [0u8; 4]).is_err());
        let mut r = RangeReader::new(10, |_| Ok(vec![1, 2]));
        assert_eq!(
            r.read(&mut [0u8; 4]).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let mut r = RangeReader::new(10, |_| Ok(vec![]));
        assert!(r.seek(SeekFrom::Current(-1)).is_err());
    }
}
