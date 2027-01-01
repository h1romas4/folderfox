//! Streaming decompression and compression codecs for tar and single-file archives
//! (`plain`, `gz`, `zst`, `xz`, `bz2`).

use std::io;
use std::path::Path;


/// Compression algorithm wrapping a tar or single-file stream.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Comp {
    Plain,
    Gz,
    Zst,
    Xz,
    Bz2,
}

/// The zstd level for the 0-9 scale the other formats use. zstd has no
/// "stored" level: its fastest negative one stands in for 0.
fn zstd_level(level: u32) -> i32 {
    match level {
        0 => -7,
        1 => 1,
        2..=6 => 3,
        7..=8 => 9,
        _ => 15,
    }
}

/// A decoder of every frame of `source`, skippable ones included. An empty
/// stream is not an empty archive but a broken one.
fn zstd_decoder<R: io::BufRead>(mut source: R) -> io::Result<zstd::stream::read::Decoder<'static, R>> {
    if source.fill_buf()?.is_empty() {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "empty zstd stream"));
    }
    zstd::stream::read::Decoder::with_buffer(source)
}

/// Opens a bounded-memory streaming decoder over `arc`.
pub fn open_stream(arc: &Path, comp: Comp) -> Result<Box<dyn io::Read>, String> {
    let file = io::BufReader::new(std::fs::File::open(arc).map_err(|e| e.to_string())?);
    Ok(match comp {
        Comp::Plain => Box::new(file),
        Comp::Gz => Box::new(flate2::read::MultiGzDecoder::new(file)),
        Comp::Zst => Box::new(zstd_decoder(file).map_err(|e| e.to_string())?),
        // 512 MiB at most for the LZMA dictionary.
        Comp::Xz => Box::new(lzma_rust2::XzReader::new_mem_limit(file, true, 512 * 1024)),
        Comp::Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(file)),
    })
}

/// Reads the uncompressed size stored in an `.xz` footer, if available.
pub fn xz_uncompressed_size(file: std::fs::File) -> u64 {
    lzma_rust2::xz_uncompressed_size(io::BufReader::new(file)).unwrap_or(0)
}

/// Compresses `plain` into `tmp` using `comp` and `level` (`0` = store, `1..=9`).
/// Returns the temp file actually created (it may carry a suffix when `tmp`
/// was already taken).
#[allow(dead_code)]
pub fn compress_file(plain: &Path, tmp: &Path, comp: Comp, level: u32) -> Result<std::path::PathBuf, String> {
    compress_file_observed(plain, tmp, comp, level, &crate::NoObserver)
}

/// Compresses `plain` into `tmp` while polling `obs` for cancellation/pause.
/// Byte counts are NOT added to `obs` (the caller already counted tar bytes).
pub fn compress_file_observed(
    plain: &Path,
    tmp: &Path,
    comp: Comp,
    level: u32,
    obs: &dyn crate::Observer,
) -> Result<std::path::PathBuf, String> {
    if obs.cancelled() {
        return Err(crate::CANCELLED.to_string());
    }
    let file_in = io::BufReader::new(std::fs::File::open(plain).map_err(|e| e.to_string())?);
    let mut input = crate::ObservedReader::new(file_in, obs, false);
    let (file, actual) = crate::create_new_unique(tmp).map_err(|e| e.to_string())?;
    let out = io::BufWriter::new(file);
    let built = (move || -> Result<(), String> {
        let mut out = match comp {
            Comp::Gz => gzip_parallel(&mut input, out, level)?,
            Comp::Bz2 => {
                // bzip2 has no "stored" level: 1 is the lightest.
                let mut enc =
                    bzip2::write::BzEncoder::new(out, bzip2::Compression::new(level.max(1)));
                io::copy(&mut input, &mut enc).map_err(|e| e.to_string())?;
                enc.finish().map_err(|e| e.to_string())?
            }
            Comp::Xz => {
                let opts = lzma_rust2::XzOptions::with_preset(level);
                let mut enc = lzma_rust2::XzWriter::new(out, opts).map_err(|e| e.to_string())?;
                io::copy(&mut input, &mut enc).map_err(|e| e.to_string())?;
                enc.finish().map_err(|e| e.to_string())?
            }
            Comp::Zst => {
                let mut enc = zstd::stream::write::Encoder::new(out, zstd_level(level)).map_err(|e| e.to_string())?;
                enc.include_checksum(true).map_err(|e| e.to_string())?;
                io::copy(&mut input, &mut enc).map_err(|e| e.to_string())?;
                enc.finish().map_err(|e| e.to_string())?
            }
            Comp::Plain => out,
        };
        io::Write::flush(&mut out).map_err(|e| e.to_string())?;
        out.get_ref().sync_all().map_err(|e| e.to_string())
    })();
    match built {
        Ok(()) => Ok(actual),
        Err(e) => {
            let _ = std::fs::remove_file(&actual);
            Err(e)
        }
    }
}

/// Writes `input` as one gzip member, deflating blocks on all cores (as pigz does).
fn gzip_parallel<W: io::Write + Send + 'static>(input: &mut impl io::Read, out: W, level: u32) -> Result<W, String> {
    use gzp::{ZWriter, deflate::Gzip, par::compress::ParCompressBuilder};
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut enc = ParCompressBuilder::<Gzip>::new()
        .num_threads(threads)
        .map_err(|e| e.to_string())?
        .compression_level(flate2::Compression::new(level))
        .from_writer(out);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match input.read(&mut buf) {
            Ok(0) => break,
            // A failed write has already shut the encoder down.
            Ok(n) => io::Write::write_all(&mut enc, &buf[..n]).map_err(|e| e.to_string())?,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                // Finish by hand: dropping an unfinished encoder unwraps the result.
                let _ = enc.finish();
                return Err(e.to_string());
            }
        }
    }
    enc.finish().map_err(|e| e.to_string())
}

/// Decompresses gzip bytes with an explicit output byte cap.
/// Returns `Err("LIMIT_EXCEEDED")` if uncompressed data exceeds `limit`.
pub fn gunzip_limited(data: &[u8], limit: u64) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(data)
        .take(limit.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() as u64 > limit {
        return Err("LIMIT_EXCEEDED".into());
    }
    Ok(out)
}

/// Compresses an in-memory buffer with `comp` and `level` (`0..=9`).
pub fn compress_bytes(mut data: &[u8], comp: Comp, level: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    match comp {
        Comp::Plain => out.extend_from_slice(data),
        Comp::Gz => {
            let mut enc = flate2::write::GzEncoder::new(&mut out, flate2::Compression::new(level));
            io::copy(&mut data, &mut enc).map_err(|e| e.to_string())?;
            enc.finish().map_err(|e| e.to_string())?;
        }
        Comp::Bz2 => {
            let mut enc =
                bzip2::write::BzEncoder::new(&mut out, bzip2::Compression::new(level.max(1)));
            io::copy(&mut data, &mut enc).map_err(|e| e.to_string())?;
            enc.finish().map_err(|e| e.to_string())?;
        }
        Comp::Xz => {
            let opts = lzma_rust2::XzOptions::with_preset(level);
            let mut enc = lzma_rust2::XzWriter::new(&mut out, opts).map_err(|e| e.to_string())?;
            io::copy(&mut data, &mut enc).map_err(|e| e.to_string())?;
            enc.finish().map_err(|e| e.to_string())?;
        }
        Comp::Zst => {
            let mut enc = zstd::stream::write::Encoder::new(&mut out, zstd_level(level)).map_err(|e| e.to_string())?;
            enc.include_checksum(true).map_err(|e| e.to_string())?;
            io::copy(&mut data, &mut enc).map_err(|e| e.to_string())?;
            enc.finish().map_err(|e| e.to_string())?;
        }
    }
    Ok(out)
}
