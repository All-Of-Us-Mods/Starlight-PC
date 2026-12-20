//! The optional Il2CppInteropGcFix BepInEx patcher
//! (<https://github.com/AU-Avengers/Il2CppInteropGcFix>). It curbs
//! Il2CppInterop's memory leaks, keeping the game under ~4 GB, but can be
//! unstable, so it's opt-in. The launch path puts it into the profile's
//! `BepInEx/patchers` when the setting is on and takes it out when it's off.
//! The release is pinned and hash-checked, then cached so later launches work
//! offline.

use crate::backend::directories;
use crate::backend::error::{AppError, AppResult};
use crate::backend::services::hex_digest;
use crate::backend::services::http_download::download_file;
use log::{info, warn};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

const FILE_NAME: &str = "Il2CppInteropGcFix.dll";
const URL: &str = "https://github.com/AU-Avengers/Il2CppInteropGcFix/releases/download/v1.0.0/Il2CppInteropGcFix.dll";
const SHA256: &str = "aa52e57acc30336b362f0d0f73d43ebb6f2b8de60a0751ef57b8cd1a94875593";

/// Serializes syncs: overlapping launches would otherwise share the cache's
/// `.part` download and race over the same profile's patcher file.
static SYNC_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Add or remove the patcher in `profile_dir` to match `enabled`.
pub fn sync(profile_dir: &Path, enabled: bool) -> AppResult<()> {
    let _guard = SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let target = profile_dir.join("BepInEx").join("patchers").join(FILE_NAME);
    if enabled {
        let cache = directories::app_data_dir()?.join("cache").join(FILE_NAME);
        install(&target, &cache, SHA256, |part| {
            download_file(URL, part, None, None, |_, _| {})
        })
    } else {
        remove(&target, SHA256);
        Ok(())
    }
}

fn install(
    target: &Path,
    cache: &Path,
    sha256: &str,
    download: impl FnOnce(&Path) -> AppResult<()>,
) -> AppResult<()> {
    if matches_hash(target, sha256) {
        return Ok(());
    }
    if !matches_hash(cache, sha256) {
        info!("downloading {FILE_NAME}");
        let part = cache.with_extension("dll.part");
        let result = download(&part).and_then(|()| {
            if !matches_hash(&part, sha256) {
                return Err(AppError::validation(format!(
                    "Downloaded {FILE_NAME} does not match the expected checksum."
                )));
            }
            Ok(fs::rename(&part, cache)?)
        });
        if result.is_err() {
            fs::remove_file(&part).ok();
        }
        result?;
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(cache, target)?;
    Ok(())
}

/// Only remove the exact file we install, so a copy a user or mod put there
/// themselves survives with the setting off. Best-effort: a running instance
/// can hold the file open on Windows, and that must not block the launch.
fn remove(target: &Path, sha256: &str) {
    if matches_hash(target, sha256)
        && let Err(e) = fs::remove_file(target)
    {
        warn!("failed to remove {}: {e}", target.display());
    }
}

fn matches_hash(path: &Path, sha256: &str) -> bool {
    fs::read(path).is_ok_and(|bytes| hex_digest(Sha256::digest(&bytes)) == sha256)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::test_support::TempDir;

    const DLL: &[u8] = b"fake patcher";

    fn sha() -> String {
        hex_digest(Sha256::digest(DLL))
    }

    #[test]
    fn install_downloads_once_and_remove_only_touches_our_file() {
        let dir = TempDir::new("gc-fix");
        let target = dir.0.join("BepInEx/patchers").join(FILE_NAME);
        let cache = dir.0.join("cache").join(FILE_NAME);
        fs::create_dir_all(cache.parent().unwrap()).unwrap();

        install(&target, &cache, &sha(), |part| Ok(fs::write(part, DLL)?)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), DLL);

        // Cached now: a second profile installs without downloading.
        let other = dir.0.join("other").join(FILE_NAME);
        install(&other, &cache, &sha(), |_| panic!("should use the cache")).unwrap();
        assert_eq!(fs::read(&other).unwrap(), DLL);

        remove(&target, &sha());
        assert!(!target.exists());

        fs::write(&target, b"someone else's build").unwrap();
        remove(&target, &sha());
        assert!(target.exists());
    }

    #[test]
    fn install_rejects_a_download_with_the_wrong_hash() {
        let dir = TempDir::new("gc-fix-bad");
        let target = dir.0.join(FILE_NAME);
        let cache = dir.0.join("cache.dll");

        let result = install(&target, &cache, &sha(), |part| {
            Ok(fs::write(part, b"evil")?)
        });
        assert!(result.is_err());
        assert!(!cache.exists() && !target.exists());
        assert!(!cache.with_extension("dll.part").exists());
    }
}
