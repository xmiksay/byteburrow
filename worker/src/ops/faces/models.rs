//! The face model files: YuNet and SFace are downloaded on first start into
//! the model cache from pinned revisions of the OpenCV Zoo repositories on
//! Hugging Face and checked against pinned SHA-256 digests; a mismatch
//! refuses the `faces` op (the worker runs its other ops). An override path
//! (`FACE_DETECT_MODEL`, `FACE_EMBED_MODEL`, `FACEONNX_MODEL`) is used as is.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};

/// A model file with a pinned source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelFile {
    /// File name in the cache directory.
    pub name: &'static str,
    pub url: &'static str,
    /// Lowercase hex SHA-256 of the file.
    pub sha256: &'static str,
}

/// YuNet 2023mar (MIT), `opencv/face_detection_yunet` at a fixed commit.
pub const YUNET: ModelFile = ModelFile {
    name: "face_detection_yunet_2023mar.onnx",
    url: "https://huggingface.co/opencv/face_detection_yunet/resolve/\
          3cc26e7f1014a5ee5d74a42acee58bafc9d0a310/face_detection_yunet_2023mar.onnx",
    sha256: "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4",
};

/// SFace 2021dec (Apache-2.0), `opencv/face_recognition_sface` at a fixed
/// commit.
pub const SFACE: ModelFile = ModelFile {
    name: "face_recognition_sface_2021dec.onnx",
    url: "https://huggingface.co/opencv/face_recognition_sface/resolve/\
          3d7082438a6e4551e840c9b2bb60b71e8da4b524/face_recognition_sface_2021dec.onnx",
    sha256: "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79",
};

/// Largest model file downloaded.
const MAX_BYTES: u64 = 256 * 1024 * 1024;
/// A whole download, connect to last byte: a stalled one fails instead of
/// holding the `faces` op back forever.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// Where a model comes from: the pinned download, or a local override.
pub fn resolve(
    file: &ModelFile,
    dir: &Path,
    override_path: Option<&Path>,
    fetch: &dyn Fn(&str) -> anyhow::Result<Vec<u8>>,
) -> anyhow::Result<PathBuf> {
    if let Some(path) = override_path {
        anyhow::ensure!(
            path.is_file(),
            "model file {} does not exist",
            path.display()
        );
        return Ok(path.to_path_buf());
    }
    let path = dir.join(file.name);
    if path.is_file() {
        let data = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        verify(file, &data).with_context(|| {
            format!(
                "cached {} does not match its pinned digest; delete it to download again",
                path.display()
            )
        })?;
        return Ok(path);
    }
    tracing::info!(
        model = file.name,
        url = file.url,
        "Downloading a face model"
    );
    let data = fetch(file.url).with_context(|| format!("downloading {}", file.url))?;
    verify(file, &data)?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    // Temp + rename: a crash never leaves a partial file under the name.
    let tmp = dir.join(format!(".{}.{}.part", file.name, std::process::id()));
    std::fs::write(&tmp, &data).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("placing {}", path.display()))?;
    Ok(path)
}

/// Refuse `data` unless its SHA-256 is `file`'s pinned digest.
pub fn verify(file: &ModelFile, data: &[u8]) -> anyhow::Result<()> {
    let actual = hex(&Sha256::digest(data));
    if actual != file.sha256 {
        bail!(
            "{} has SHA-256 {actual}, expected {}",
            file.name,
            file.sha256
        );
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Download `url` with a plain HTTPS GET (following redirects), within
/// [`DOWNLOAD_TIMEOUT`].
pub fn download(url: &str) -> anyhow::Result<Vec<u8>> {
    let agent = ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .timeout_global(Some(DOWNLOAD_TIMEOUT))
            .build(),
    );
    let response = agent.get(url).call()?;
    let mut data = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut data)?;
    anyhow::ensure!(
        data.len() as u64 <= MAX_BYTES,
        "larger than {MAX_BYTES} bytes"
    );
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::current_exe()
            .expect("exe")
            .with_file_name(format!("model-cache-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn tiny(data: &[u8]) -> ModelFile {
        let digest: &'static str = Box::leak(hex(&Sha256::digest(data)).into_boxed_str());
        ModelFile {
            name: "tiny.onnx",
            url: "https://example.invalid/tiny.onnx",
            sha256: digest,
        }
    }

    #[test]
    fn a_pinned_file_is_downloaded_once_verified_and_cached() {
        let dir = scratch("ok");
        let file = tiny(b"model bytes");
        let calls = Cell::new(0);
        let fetch = |_: &str| {
            calls.set(calls.get() + 1);
            Ok(b"model bytes".to_vec())
        };
        let path = resolve(&file, &dir, None, &fetch).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"model bytes");
        assert_eq!(resolve(&file, &dir, None, &fetch).unwrap(), path);
        assert_eq!(calls.get(), 1, "the second start uses the cache");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, ["tiny.onnx"], "no temp file left");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_digest_mismatch_is_refused_and_nothing_is_cached() {
        let dir = scratch("bad");
        let file = tiny(b"expected");
        let err = resolve(&file, &dir, None, &|_| Ok(b"tampered".to_vec())).unwrap_err();
        assert!(format!("{err:#}").contains("SHA-256"), "{err:#}");
        assert!(!dir.join(file.name).exists());

        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file.name), b"corrupt").unwrap();
        let err = resolve(&file, &dir, None, &|_| unreachable!("cached")).unwrap_err();
        assert!(format!("{err:#}").contains("delete it"), "{err:#}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_override_is_used_as_is_without_a_digest() {
        let dir = scratch("override");
        std::fs::create_dir_all(&dir).unwrap();
        let own = dir.join("mine.onnx");
        std::fs::write(&own, b"anything").unwrap();
        let file = tiny(b"pinned");
        let path = resolve(&file, &dir, Some(&own), &|_| unreachable!("no download")).unwrap();
        assert_eq!(path, own);
        assert!(resolve(&file, &dir, Some(&dir.join("missing")), &|_| unreachable!()).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_pinned_sources_are_fixed_revisions() {
        for file in [YUNET, SFACE] {
            assert!(file.url.starts_with("https://huggingface.co/opencv/"));
            assert!(
                !file.url.contains("/main/"),
                "pinned to a commit: {}",
                file.url
            );
            assert!(file.url.ends_with(file.name));
            assert_eq!(file.sha256.len(), 64);
        }
    }
}
