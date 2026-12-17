//! The ConPTY Tern ships on Windows (Microsoft's `conpty.dll` and the
//! OpenConsole.exe it starts, from the Microsoft.Windows.Console.ConPTY
//! package, as herdr ships it): newer and less buggy than the conhost in
//! Windows. The installer puts it in `conpty\` beside tern.exe; the daemon
//! runs a copy of it from its own folder (an update can't replace an
//! OpenConsole.exe that runs), checked file by file before it is loaded.

use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The package version the files come from (also names the daemon's copy).
pub const VERSION: &str = "1.24.260710001";

/// Each file of the bundle, under its folder, and its SHA-256. Must match
/// `packaging/windows/conpty.json`.
const FILES: &[(&str, &str)] = &[
    ("conpty.dll", "39fba2713e2495117b1591ae8c32a3b904bea7aa66069cf7815e2844c76d75d8"),
    ("x64/OpenConsole.exe", "b7fd936c2668b87b9ecf7b3366dc6568afc1c6f981874cba3e955a1c35cf8160"),
    ("arm64/OpenConsole.exe", "ed7622fd0d3bedc9ab9f122f5e58edf0def9e7999224f52dd395ba9f54edbe09"),
];

/// The folder the installer puts it in, beside the executable.
const INSTALLED: &str = "conpty";

/// The daemon's copy in `dir`.
fn staged(dir: &Path) -> PathBuf {
    dir.join(format!("conpty-{VERSION}"))
}

/// Whether `dir` holds the bundle, every file as shipped (no links).
fn verify(dir: &Path) -> io::Result<()> {
    for (name, sha) in FILES {
        let path = dir.join(name);
        let meta = std::fs::symlink_metadata(&path)?;
        if !meta.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{} is not a file", path.display())));
        }
        let got = Sha256::digest(std::fs::read(&path)?);
        if hex(&got) != *sha {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{} is not the file Tern ships", path.display())));
        }
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Copy the bundle beside `exe` (an installed tern.exe) into `dir`, the
/// daemon's folder, unless a good copy is there. Older versions' copies
/// are removed (what an old daemon still runs stays). Nothing to copy (a
/// build run from `target`): `Ok(false)`.
pub fn stage(exe: &Path, dir: &Path) -> io::Result<bool> {
    let Some(from) = exe.parent().map(|p| p.join(INSTALLED)).filter(|p| p.is_dir()) else { return Ok(false) };
    let to = staged(dir);
    if verify(&to).is_err() {
        verify(&from)?;
        // Another UI may be copying too: copy beside it, then move.
        let tmp = dir.join(format!("conpty-{VERSION}.{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        for (name, _) in FILES {
            let dest = tmp.join(name);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(from.join(name), &dest)?;
        }
        let _ = std::fs::remove_dir_all(&to);
        if let Err(e) = std::fs::rename(&tmp, &to) {
            let _ = std::fs::remove_dir_all(&tmp);
            // Another UI put it there first.
            verify(&to).map_err(|_| e)?;
        }
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        let keep = to.file_name().map(ToOwned::to_owned);
        for e in entries.flatten() {
            let name = e.file_name();
            if name.to_string_lossy().starts_with("conpty-") && Some(&name) != keep.as_ref() && e.path().is_dir() {
                // A copy an old daemon runs keeps its files in use.
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    Ok(true)
}

/// In the daemon: start terminals with the bundle beside `exe` (the copy
/// [`stage`] made, or an installed one), once it checks out; else with
/// Windows' own ConPTY. The bundle used (`None`: there is none), or why the
/// one there was refused.
pub fn load(exe: &Path) -> io::Result<Option<PathBuf>> {
    let Some(dir) = exe.parent() else { return Ok(None) };
    let Some(bundle) = [staged(dir), dir.join(INSTALLED)].into_iter().find(|d| d.is_dir()) else { return Ok(None) };
    verify(&bundle)?;
    alacritty_terminal::tty::windows::use_conpty_dll(bundle.join("conpty.dll"));
    Ok(Some(bundle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bundle_with_a_changed_file_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        for (name, _) in FILES {
            let p = tmp.path().join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"not it").unwrap();
        }
        assert_eq!(verify(tmp.path()).unwrap_err().kind(), io::ErrorKind::InvalidData);
        std::fs::remove_file(tmp.path().join("conpty.dll")).unwrap();
        assert_eq!(verify(tmp.path()).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_build_without_a_bundle_stages_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!stage(&tmp.path().join("tern.exe"), tmp.path()).unwrap());
    }
}
